//! Who judges this computer's copies for traffic stalls: a joined server or this computer.

use cashpilot_desktop_app::FakeKeychain;
use cashpilot_desktop_fleet::{
    DesktopUpstreamManager, FakeUpstreamTransport, HeartbeatResponse, PairingStore,
};
use cashpilot_desktop_runtime::config::{CONFIG_FILE, PairingCredential};
use chrono::Utc;
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const SERVER: &str = "http://192.168.1.10:8080";

/// A computer that joined `server`, after one heartbeat that got `fleet_exits` back.
struct Joined {
    dir: TempDir,
    upstream: DesktopUpstreamManager,
}

impl Joined {
    async fn new(server: &str, fleet_exits: Option<Value>) -> Self {
        let dir = TempDir::new().unwrap();
        let keychain = Arc::new(FakeKeychain::new(true));
        let credential = PairingCredential {
            revision: String::new(),
            worker: "wk-1".to_owned(),
            enrolment: "enr-1".to_owned(),
        };
        PairingStore::new(dir.path(), keychain.as_ref())
            .publish_pairing("", server, false, credential)
            .unwrap();
        let transport = Arc::new(FakeUpstreamTransport::default());
        transport.push_reply(Ok(HeartbeatResponse {
            status: "ok".to_owned(),
            worker_id: 7,
            fleet_exits,
            ..HeartbeatResponse::default()
        }));
        let upstream = DesktopUpstreamManager::new(dir.path(), "my-pc", keychain, transport);
        let turn = upstream.send_turn(server, CancellationToken::new());
        turn.await.unwrap();
        assert!(!upstream.snapshot().health.last_heartbeat.is_empty());
        Self { dir, upstream }
    }

    fn set(&self, key: &str, value: Value) {
        let path = self.dir.path().join(CONFIG_FILE);
        let raw = std::fs::read_to_string(&path).unwrap();
        let mut config: Value = serde_json::from_str(&raw).unwrap();
        config[key] = value;
        std::fs::write(path, config.to_string()).unwrap();
    }

    /// The server that judges, `later` seconds after the heartbeat.
    fn judge(&self, later: i64) -> String {
        self.upstream.stall_server(Utc::now().timestamp() + later)
    }
}

#[tokio::test]
async fn a_server_that_answers_judges_until_it_was_silent_for_15_minutes() {
    let joined = Joined::new(SERVER, Some(json!([]))).await;
    assert_eq!(joined.judge(0), SERVER);
    assert_eq!(joined.judge(10 * 60), SERVER);
    assert_eq!(joined.judge(16 * 60), "");
}

/// After the clock was set back, the last answer looks new for as long as the clock went
/// back. Nobody would tell a stall in that time.
#[tokio::test]
async fn an_answer_from_the_future_does_not_count() {
    let joined = Joined::new(SERVER, Some(json!([]))).await;
    assert_eq!(joined.judge(-16 * 60), "");
    assert_eq!(joined.judge(-60), "");
}

#[tokio::test]
async fn an_older_server_does_not_judge() {
    let joined = Joined::new(SERVER, None).await;
    assert_eq!(joined.judge(0), "");
}

/// Three minutes of silence mark a computer offline on the server, and it judges none of an
/// offline computer's copies.
#[tokio::test]
async fn slow_heartbeats_leave_the_check_here() {
    let joined = Joined::new(SERVER, Some(json!([]))).await;
    for (minutes, server) in [(0, SERVER), (2, SERVER), (3, ""), (60, "")] {
        joined.set("upstreamIntervalMinutes", json!(minutes));
        assert_eq!(joined.judge(0), server, "{minutes} minutes");
    }
}

#[tokio::test]
async fn a_computer_that_left_or_changed_its_server_judges_its_own_copies() {
    let joined = Joined::new(SERVER, Some(json!([]))).await;
    joined.set("mode", json!("lead"));
    assert_eq!(joined.judge(0), "");
    joined.set("mode", json!("follower"));
    assert_eq!(joined.judge(0), SERVER);
    joined.set("upstreamUrl", json!("http://192.168.1.11:8080"));
    assert_eq!(joined.judge(0), "");
    joined.set("upstreamUrl", json!(""));
    assert_eq!(joined.judge(0), "");
}

/// The window shows the address, so a login in it stays out, and so does the last slash.
#[tokio::test]
async fn the_address_is_shown_without_a_login() {
    let address = format!("http://{}:{}@192.168.1.10:8080/", "someone", "word");
    let joined = Joined::new(&address, Some(json!([]))).await;
    assert_eq!(joined.judge(0), SERVER);
}
