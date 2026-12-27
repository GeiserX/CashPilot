//! When the heartbeats hand over the earnings from before the join, and under which ID.

use cashpilot_desktop_app::{BoxFuture, FakeKeychain};
use cashpilot_desktop_fleet::{
    ConfirmedLink, DesktopUpstreamManager, FakeUpstreamTransport, HeartbeatPayload,
    HeartbeatResponse, HttpUpstreamTransport, PairingStore, TransportError, UpstreamTransport,
};
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_runtime::config::PairingCredential;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const SERVER: &str = "http://192.168.1.10:8080";
const PATH: &str = "/api/workers/earnings-import";

/// Answers the heartbeats, and keeps what arrives of the history: address, key, what was sent.
#[derive(Default)]
struct Hub {
    beats: FakeUpstreamTransport,
    history: Mutex<Vec<(String, String, Value)>>,
}

impl UpstreamTransport for Hub {
    fn send_heartbeat<'a>(
        &'a self,
        server: &'a str,
        token: &'a str,
        payload: &'a HeartbeatPayload,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        self.beats.send_heartbeat(server, token, payload, cancel)
    }

    fn send_history<'a>(
        &'a self,
        server: &'a str,
        token: &'a str,
        payload: &'a Value,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Value, TransportError>> {
        let got = (server.to_owned(), token.to_owned(), payload.clone());
        self.history.lock().unwrap().push(got);
        Box::pin(async { Ok(json!({"status": "ok"})) })
    }
}

struct Joined {
    dir: TempDir,
    keychain: Arc<FakeKeychain>,
    hub: Arc<Hub>,
    mgr: Arc<DesktopUpstreamManager>,
}

/// A computer that is joined with `own` as its own key. Each hand-over sends the ID and whether
/// the server keeps the accounts apart, and `takes` is what it says about the server.
fn joined(own: &str, takes: bool) -> Joined {
    let dir = TempDir::new().unwrap();
    let keychain = Arc::new(FakeKeychain::new(true));
    let key = PairingCredential {
        revision: String::new(),
        worker: own.to_owned(),
        enrolment: "enr".to_owned(),
    };
    PairingStore::new(dir.path(), keychain.as_ref())
        .publish_pairing("", SERVER, false, key)
        .unwrap();
    let hub = Arc::new(Hub::default());
    let mgr =
        DesktopUpstreamManager::new(dir.path(), "my-pc", keychain.clone(), Arc::clone(&hub) as _)
            .with_history_fn(Arc::new(move |link: ConfirmedLink| {
                Box::pin(async move {
                    assert!(link.still_current());
                    let sent = json!({"client_id": link.client_id, "accounts": link.accounts});
                    link.send(&sent).await.unwrap();
                    takes
                })
            }));
    Joined {
        dir,
        keychain,
        hub,
        mgr: Arc::new(mgr),
    }
}

impl Joined {
    /// One heartbeat that the server answers with this, and the hand-overs after it.
    async fn beat(&self, more: Value) -> Vec<(String, String, Value)> {
        let mut answer = json!({"status": "ok", "worker_id": 1});
        for (k, v) in more.as_object().unwrap() {
            answer[k] = v.clone();
        }
        let answer = serde_json::from_value(answer).unwrap();
        self.hub.beats.set_default(Ok(answer));
        self.mgr.send_once(SERVER, CancellationToken::new()).await;
        std::mem::take(&mut *self.hub.history.lock().unwrap())
    }

    fn beats(&self) -> usize {
        self.hub.beats.sent_payloads().len()
    }
}

fn ids(sent: &[(String, String, Value)]) -> Vec<&str> {
    sent.iter()
        .map(|(_, _, v)| v["client_id"].as_str().unwrap())
        .collect()
}

/// The folder of an app that reported under the name of the computer before.
fn upgraded(dir: &Path) -> String {
    let id = ClientIdentity::load_or_init(dir, Some("old-name")).unwrap();
    id.heartbeat_identity().new_client_id.unwrap()
}

/// Only a heartbeat with the own key of this computer, that the server took without a new key,
/// says that the server knows it.
#[tokio::test]
async fn nothing_goes_out_before_the_server_confirmed_this_computer() {
    let on = joined("", true);
    assert!(on.beat(json!({})).await.is_empty(), "it has no own key");
    let on = joined("wk", true);
    let again = on.beat(json!({"worker_key": "another"})).await;
    assert!(again.is_empty(), "the server gave out a new key");
    on.hub.beats.push_reply(Err(TransportError::NotCashPilot));
    assert!(on.beat(json!({})).await.is_empty(), "no answer");
    let sent = on.beat(json!({"earnings_account_ids": true})).await;
    assert_eq!(sent.len(), 1);
    let (server, key, what) = &sent[0];
    assert_eq!((server.as_str(), key.as_str()), (SERVER, "wk"));
    assert_eq!(what["accounts"], true);
    assert_eq!(on.beat(json!({})).await[0].2["accounts"], false);
}

/// The earnings go to the ID that the server has. It keeps the old one until it says that it
/// moved this computer, and some servers never do.
#[tokio::test]
async fn the_history_goes_out_under_the_id_that_the_server_has() {
    let on = joined("wk", true);
    let new = upgraded(on.dir.path());
    for _ in 0..2 {
        assert_eq!(ids(&on.beat(json!({})).await), ["old-name"]);
    }
    let moved = on.beat(json!({"client_id_merged": true})).await;
    assert_eq!(ids(&moved), [&new], "in the answer that says it");
    assert_eq!(ids(&on.beat(json!({})).await), [&new], "after it");
}

/// Without its ID a computer reports under its name. The same days would count again under the
/// ID later, so none goes out.
#[tokio::test]
async fn nothing_goes_out_under_the_name_of_the_computer() {
    let on = joined("wk", true);
    let file = ClientIdentity::file_path(on.dir.path());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "broken").unwrap();
    assert!(on.beat(json!({})).await.is_empty());
    let beats = on.hub.beats.sent_payloads();
    assert_eq!(beats[0].1.client_id, "my-pc", "control: it reports");
    std::fs::remove_file(&file).unwrap();
    assert_eq!(on.beat(json!({})).await.len(), 1);
}

/// A server that is too old is asked again only when the heartbeats start again.
#[tokio::test]
async fn a_server_that_is_too_old_is_asked_once_per_start() {
    for (takes, more) in [(false, 0), (true, 1)] {
        let on = joined("wk", takes);
        assert_eq!(on.beat(json!({})).await.len(), 1);
        assert_eq!(on.beat(json!({})).await.len(), more, "{takes}");
        let before = on.beats();
        on.mgr.start_upstream(Some(Duration::from_secs(3600))).await;
        let sent = async {
            while on.hub.history.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let sent = tokio::time::timeout(Duration::from_secs(20), sent).await;
        assert!(sent.is_ok(), "not asked after a start");
        assert!(on.beats() > before);
        on.mgr.stop_upstream().await;
    }
}

/// Another join, and the end of the app, reach a transfer that runs.
#[tokio::test]
async fn another_join_or_the_end_of_the_app_ends_the_link() {
    for join in [true, false] {
        let mut on = joined("wk", true);
        let cancel = CancellationToken::new();
        let (dir, keychain) = (on.dir.path().to_owned(), Arc::clone(&on.keychain));
        let ends = Arc::new(Mutex::new(Vec::new()));
        let (seen, app) = (Arc::clone(&ends), cancel.clone());
        let mgr = DesktopUpstreamManager::new(
            on.dir.path(),
            "my-pc",
            on.keychain.clone(),
            Arc::clone(&on.hub) as _,
        );
        on.mgr = Arc::new(mgr.with_history_fn(Arc::new(move |link: ConfirmedLink| {
            let before = link.still_current();
            if join {
                let store = PairingStore::new(&dir, keychain.as_ref());
                let key = PairingCredential {
                    revision: String::new(),
                    worker: "another".to_owned(),
                    enrolment: "enr".to_owned(),
                };
                store
                    .publish_pairing(link.revision(), SERVER, false, key)
                    .unwrap();
            } else {
                app.cancel();
            }
            seen.lock().unwrap().push((before, link.still_current()));
            Box::pin(async { true })
        })));
        let answer = HeartbeatResponse {
            status: "ok".to_owned(),
            ..HeartbeatResponse::default()
        };
        on.hub.beats.set_default(Ok(answer));
        on.mgr.send_once(SERVER, cancel).await;
        assert_eq!(*ends.lock().unwrap(), [(true, false)], "join: {join}");
    }
}

/// The request itself: the route, the own key, and the answer of a server that has no such route.
#[tokio::test]
async fn the_history_is_posted_with_the_own_key() {
    for (status, body) in [("200 OK", r#"{"status":"ok"}"#), ("404 Not Found", "{}")] {
        let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", port.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = port.accept().await.unwrap();
            let (mut got, mut part) = (String::new(), [0; 1024]);
            // The body ends with the last bracket of the payload.
            while !got.ends_with("]}") {
                let n = stream.read(&mut part).await.unwrap();
                assert!(n > 0, "the request ended early: {got}");
                got += std::str::from_utf8(&part[..n]).unwrap();
            }
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
            got
        });
        let sent = json!({"client_id": "desk", "readings": [1]});
        let transport = HttpUpstreamTransport::new();
        let answer = transport.send_history(&at, "own", &sent, CancellationToken::new());
        let answer = answer.await;
        let got = server.await.unwrap();
        let (head, said) = got.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with(&format!("POST {PATH} HTTP/1.1")), "{head}");
        let head = head.to_ascii_lowercase();
        assert!(head.contains("authorization: bearer own"), "{head}");
        assert_eq!(serde_json::from_str::<Value>(said).unwrap(), sent);
        if status.starts_with("200") {
            assert_eq!(answer.unwrap()["status"], "ok");
        } else {
            let refused = answer.unwrap_err();
            assert!(
                matches!(refused, TransportError::Status { code: 404, .. }),
                "{refused:?}"
            );
        }
    }
}
