use cashpilot_desktop_app::{
    BoxFuture, ContainerInfo, FakeFirewall, FakeKeychain, JoinRequest, PairingEnroller,
    SaveSettingsOutcome, UpstreamProvider, validate_server_url,
};
use cashpilot_desktop_fleet::{
    COMMAND_FEATURE, DEVICE_LINK_CALL_TIMEOUT, DEVICE_LINK_FIRST_RETRY, DEVICE_LINK_GIVE_UP,
    DEVICE_LINK_MAX_RETRY, DEVICE_LINK_TICK, DesktopPairingEnroller, DesktopUpstreamManager,
    DeviceLinkPassFn, DeviceLinkRegistrar, DeviceLinkRetry, DeviceLinkSpec, FakeUpstreamTransport,
    FleetStateInputs, HeartbeatPayload, HeartbeatResponse, HttpUpstreamTransport, LiveReading,
    MAX_HEARTBEAT_FOLLOW_UPS, MODE_FOLLOWER, MODE_LEAD, MinerDevice, MinerProbe, MinerReader,
    MinerSnapshot, MinerTarget, MinerTargetErrorKind, PairingStore, PairingStoreError,
    ProxiedCopyInfo, RegisterOutcome, TransportError, UpstreamHealthSnapshot,
    acquire_heartbeat_turn, apply_live_units, gave_up_notifications, get_fleet_state,
    get_mode_state, go_arch, go_os, join_cashpilot, list_pending_device_links,
    new_pending_device_link, next_retry_wait, pairing_status, parse_join, parse_target_list,
    retry_device_links_once, server_host, short_container_id, start_as_lead, switch_to_lead,
    upsert_pending_device_link,
};
use cashpilot_desktop_runtime::config::{CONFIG_FILE, DesktopConfig, PairingCredential};
use cashpilot_store_desktop::Store;
use chrono::Utc;
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn open_test_db() -> (TempDir, Connection) {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    drop(store);
    let conn = Connection::open(dir.path().join(cashpilot_store_desktop::DATABASE_NAME)).unwrap();
    (dir, conn)
}

/// K07: Pairing credentials alternate slots, mark config.json first, roll back config.json
/// if pairing.json write fails, and return Superseded when config.json loses the marker.
#[test]
fn k07_pairing_revisions_alternate_slots_rollback_and_superseded() {
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);

    // 1. First publish writes slot A (alternate = true) and marks config.json.
    let p1 = store
        .publish_pairing(
            "",
            "https://hub1.example",
            false,
            PairingCredential {
                revision: String::new(),
                worker: "wk-1".to_owned(),
                enrolment: "enr-1".to_owned(),
            },
        )
        .unwrap();
    assert!(p1.alternate);
    let (read_p1, read_c1) = store.read_pairing_credential(false).unwrap();
    assert_eq!(read_p1.revision, p1.revision);
    assert_eq!(read_c1.worker, "wk-1");

    // 2. Inject failure on pairing.json write -> config.json marker rolls back to p1.revision!
    store.set_fail_pairing_writes(Some("disk full".to_owned()));
    assert!(
        store
            .publish_pairing(
                &p1.revision,
                "https://hub2.example",
                false,
                PairingCredential {
                    revision: String::new(),
                    worker: "wk-2".to_owned(),
                    enrolment: "enr-2".to_owned(),
                },
            )
            .is_err()
    );
    store.set_fail_pairing_writes(None);
    let (still_p1, still_c1) = store.read_pairing_credential(false).unwrap();
    assert_eq!(still_p1.revision, p1.revision);
    assert_eq!(still_c1.worker, "wk-1");

    // 3. Simulate external config.json overwrite dropping pairingRevision -> Superseded!
    let mut cfg: DesktopConfig =
        serde_json::from_str(&fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap()).unwrap();
    cfg.pairing_revision.clear();
    fs::write(
        dir.path().join(CONFIG_FILE),
        serde_json::to_vec(&cfg).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        store.read_pairing_credential(false),
        Err(PairingStoreError::Superseded(_))
    ));

    // 4. keep_pairing restores the marker.
    store.keep_pairing(&p1.revision).unwrap();
    let (kept_p1, _) = store.read_pairing_credential(false).unwrap();
    assert_eq!(kept_p1.revision, p1.revision);

    // 5. Stale revision update is rejected with Changed.
    assert_eq!(
        store.update_pairing("wrong-rev", |_| Ok(())),
        Err(PairingStoreError::Changed)
    );
}

/// F04, F05, F06, F07: StartAsLead, JoinCashPilot (turns hub off, lists hub devices),
/// GetModeState, SwitchToLead, and B19a PairingEnroller seam.
#[tokio::test]
async fn f04_f05_f06_f07_mode_lifecycle_and_pairing_enroller() {
    let (dir, conn) = open_test_db();
    let kc = Arc::new(FakeKeychain::new(true));
    let fw = FakeFirewall::new(false);
    let transport = Arc::new(FakeUpstreamTransport::default());
    let cancel = CancellationToken::new();

    // F05: StartAsLead sets mode = lead during first run.
    start_as_lead(
        dir.path(),
        kc.as_ref(),
        &fw,
        "/app/cp",
        "my-pc",
        cancel.clone(),
    )
    .await
    .unwrap();
    let st = get_mode_state(
        dir.path(),
        &conn,
        kc.as_ref(),
        &fw,
        "/app/cp",
        "my-pc",
        &UpstreamHealthSnapshot::default(),
        cancel.clone(),
    )
    .await
    .unwrap();
    assert_eq!(st.mode, MODE_LEAD);
    assert!(st.pairing.is_none());

    // Turn hub on + add a remote device so JoinCashPilot reports hub_was_on + hub_devices.
    let mut cfg: DesktopConfig =
        serde_json::from_str(&fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap()).unwrap();
    cfg.fleet_server_enabled = true;
    fs::write(
        dir.path().join(CONFIG_FILE),
        serde_json::to_vec(&cfg).unwrap(),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO fleet_devices(name,kind,created_at,updated_at) VALUES('pi-1','worker',datetime('now'),datetime('now'))",
        [],
    )
    .unwrap();

    // F06: JoinCashPilot via pasted "Add a box" block.
    let block =
        "export CASHPILOT_UI_URL='http://192.168.1.10:8080'\nCASHPILOT_API_KEY=enrol-secret-1\n";
    let req = JoinRequest::from_block(block);
    let res = join_cashpilot(
        dir.path(),
        Some(&conn),
        kc.as_ref(),
        transport.as_ref(),
        &req,
        "my-pc",
        "cid-1",
        "",
        cancel.clone(),
    )
    .await
    .unwrap();
    assert!(res.ok);
    assert!(res.hub_was_on);
    assert_eq!(res.hub_devices, vec!["pi-1"]);
    assert_eq!(res.worker_id, 1);

    // Already joined -> second JoinCashPilot is refused.
    assert!(
        join_cashpilot(
            dir.path(),
            Some(&conn),
            kc.as_ref(),
            transport.as_ref(),
            &req,
            "my-pc",
            "cid-1",
            "",
            cancel.clone(),
        )
        .await
        .is_err()
    );

    // F04: GetModeState now shows follower + pairing status.
    let st2 = get_mode_state(
        dir.path(),
        &conn,
        kc.as_ref(),
        &fw,
        "/app/cp",
        "my-pc",
        &UpstreamHealthSnapshot {
            status_url: "http://192.168.1.10:8080".to_owned(),
            last_heartbeat: "2026-12-16T12:00:00Z".to_owned(),
            last_attempt: "2026-12-16T12:00:00Z".to_owned(),
            ..UpstreamHealthSnapshot::default()
        },
        cancel.clone(),
    )
    .await
    .unwrap();
    assert_eq!(st2.mode, MODE_FOLLOWER);
    assert!(!st2.hub_on);
    let shown = st2.pairing.unwrap();
    assert_eq!(shown.last_heartbeat, "2026-12-16T12:00:00Z");
    // The window tells this join from the one before by its number. A pause keeps it.
    let store = PairingStore::new(dir.path(), kc.as_ref());
    let stored = store.read_pairing().unwrap().unwrap().revision;
    assert!(!stored.is_empty() && shown.revision == stored);
    let paused = store.update_pairing(&stored, |p| {
        p.suspended = true;
        Ok(())
    });
    paused.unwrap();
    let raw = fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap();
    let cfg: DesktopConfig = serde_json::from_str(&raw).unwrap();
    let health = UpstreamHealthSnapshot::default();
    let shown = pairing_status(&cfg, dir.path(), kc.as_ref(), &health).unwrap();
    assert_eq!(
        (shown.revision, shown.error_code.as_str()),
        (stored, "unauthorized")
    );

    // F07: SwitchToLead returns to lead mode.
    let leave = switch_to_lead(
        dir.path(),
        kc.as_ref(),
        &fw,
        "/app/cp",
        "my-pc",
        cancel.clone(),
    )
    .await
    .unwrap();
    assert_eq!(leave.server_url, "http://192.168.1.10:8080");
    assert!(leave.firewall_error.is_empty());

    // B19a PairingEnroller trait implementation works directly.
    let enroller =
        DesktopPairingEnroller::new(dir.path(), kc.clone(), transport.clone(), "my-pc", "cid-1");
    let current = PairingStore::new(dir.path(), kc.as_ref())
        .read_pairing()
        .unwrap();
    let enrolled = enroller
        .enrol(&req, current.as_ref(), None, cancel)
        .await
        .unwrap();
    assert!(enrolled.ok);
}

#[test]
fn parse_join_handles_blocks_hidden_keys_and_redacts_debug() {
    let t = parse_join(
        "- CASHPILOT_UI_URL: \"192.168.1.5:8080/\"\nexport CASHPILOT_API_KEY='secret-abc'",
        "",
        "",
    )
    .unwrap();
    assert_eq!(t.url, "http://192.168.1.5:8080");
    assert_eq!(t.key, "secret-abc");
    assert!(!format!("{t:?}").contains("secret-abc"));

    // Hidden placeholder key refused.
    assert!(parse_join("", "http://192.168.1.5:8080", "••••••••").is_err());
    // Spaces in key refused.
    assert!(parse_join("", "http://192.168.1.5:8080", "bad key").is_err());

    // The field name ends at the first `=` or `:`, so the value may hold the other.
    let t = parse_join(
        "CASHPILOT_UI_URL: http://192.168.1.5:8080\nCASHPILOT_API_KEY: \"abc=def\"",
        "",
        "",
    )
    .unwrap();
    assert_eq!(t.url, "http://192.168.1.5:8080");
    assert_eq!(t.key, "abc=def");
    let t = parse_join(
        "CASHPILOT_UI_URL=http://192.168.1.5:8080\nCASHPILOT_API_KEY=a:b",
        "",
        "",
    )
    .unwrap();
    assert_eq!(t.key, "a:b");
}

/// F24 & F25: Upstream heartbeat loop (follow-up bound, 401 suspension, stop-before-clear)
/// and cross-process config sync + B19a UpstreamProvider.
#[tokio::test]
async fn f24_f25_upstream_loop_suspension_and_config_sync() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let transport = Arc::new(FakeUpstreamTransport::default());

    let ps = PairingStore::new(dir.path(), kc.as_ref());
    let p = ps
        .publish_pairing(
            "",
            "http://192.168.1.10:8080",
            false,
            PairingCredential {
                revision: String::new(),
                worker: "wk-live".to_owned(),
                enrolment: "enr-live".to_owned(),
            },
        )
        .unwrap();

    // Flip desktop_commands on every reply to exercise MAX_HEARTBEAT_FOLLOW_UPS + withdrawal send.
    for i in 0..5 {
        let features = if i % 2 == 0 {
            vec![COMMAND_FEATURE.to_owned()]
        } else {
            vec![]
        };
        transport.push_reply(Ok(HeartbeatResponse {
            status: "ok".to_owned(),
            worker_id: 7,
            features,
            fleet_exits: Some(serde_json::json!(["1.1.1.1", "10.0.0.1"])),
            earnings: Some(serde_json::json!({"total": 12.5})),
            ..HeartbeatResponse::default()
        }));
    }

    let mgr = Arc::new(
        DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport.clone())
            .with_command_url_fn(Arc::new(|_| "http://192.168.1.20:8086".to_owned())),
    );
    mgr.send_turn("http://192.168.1.10:8080", CancellationToken::new())
        .await
        .unwrap();
    // Initial + MAX_HEARTBEAT_FOLLOW_UPS + 1 withdrawal send = 5 sends.
    assert_eq!(
        transport.sent_payloads().len(),
        MAX_HEARTBEAT_FOLLOW_UPS + 2
    );
    let snap = mgr.snapshot();
    assert_eq!(snap.fleet_exits, vec!["1.1.1.1"]);
    assert!(snap.stalls_judged);

    // 401 suspends ONLY the revision that sent it.
    transport.set_default(Err(TransportError::Status {
        code: 401,
        body: "unauthorized".to_owned(),
        is_json: true,
    }));
    let _ = mgr
        .send_once("http://192.168.1.10:8080", CancellationToken::new())
        .await;
    let reloaded = ps.read_pairing().unwrap().unwrap();
    assert_eq!(reloaded.revision, p.revision);
    assert!(reloaded.suspended);

    // F25: sync_config_once detects upstreamUrl change in config.json.
    assert!(mgr.sync_config_once(Some(Duration::from_secs(60))).await);
    assert!(!mgr.sync_config_once(Some(Duration::from_secs(60))).await);

    // B19a UpstreamProvider::on_settings_saved stops upstream and clears cached earnings.
    mgr.on_settings_saved(
        &SaveSettingsOutcome {
            pairing_left: true,
            ..SaveSettingsOutcome::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(mgr.snapshot().fleet_earnings.is_none());
    assert!(mgr.snapshot().link_url.is_empty());
}

/// An older version stored an address with a user name and password. Its heartbeats go on,
/// with the pairing key as the only credential, and no answer, error or status shows that
/// part of the address.
#[tokio::test]
async fn an_old_address_with_a_password_still_sends_its_heartbeat() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let login = "attic:example";
    let old = format!("http://{login}@127.0.0.1:{port}/base/u%40home");
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let (mut seen, mut buf) = (Vec::new(), [0u8; 4096]);
        // The whole request, also its body: Windows resets a connection that closes with
        // unread bytes, and then the answer is lost.
        let whole = |seen: &[u8]| {
            let text = String::from_utf8_lossy(seen).to_ascii_lowercase();
            let (head, _) = text.split_once("\r\n\r\n")?;
            let body: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .expect("a heartbeat says its length")
                .trim()
                .parse()
                .unwrap();
            Some(head.len() + 4 + body)
        };
        while whole(&seen).is_none_or(|len| seen.len() < len) {
            let n = sock.read(&mut buf).await.unwrap();
            assert!(n > 0, "closed before the end of the request");
            seen.extend_from_slice(&buf[..n]);
        }
        let body = r#"{"status":"ok","worker_id":7}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(reply.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&seen).into_owned()
        // The listener closes here, so the next heartbeat cannot connect.
    });

    let (dir, conn) = open_test_db();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing(
            "",
            &old,
            false,
            PairingCredential {
                revision: String::new(),
                worker: "wk-live".to_owned(),
                enrolment: "enr-live".to_owned(),
            },
        )
        .unwrap();
    let transport = Arc::new(HttpUpstreamTransport::new());
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport);
    let mode = async || {
        let health = mgr.snapshot().health;
        get_mode_state(
            dir.path(),
            &conn,
            kc.as_ref(),
            &FakeFirewall::default(),
            "/opt/app",
            "my-pc",
            &health,
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .pairing
        .unwrap()
    };

    let sent = mgr.send_turn(&old, CancellationToken::new()).await;
    assert!(sent.is_ok(), "{sent:?}");
    let request = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("no request reached the server")
        .unwrap();
    assert!(
        request.starts_with("POST /base/u%40home/api/workers/heartbeat "),
        "{request}"
    );
    let keys: Vec<&str> = request
        .lines()
        .filter(|l| l.to_ascii_lowercase().starts_with("authorization:"))
        .collect();
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert!(keys[0].ends_with("Bearer wk-live"), "{keys:?}");
    let good = mode().await;
    assert!(!good.last_heartbeat.is_empty(), "{good:?}");

    let failed = mgr.send_turn(&old, CancellationToken::new()).await;
    let after = mode().await;
    assert_eq!(after.error_code, "unreachable");
    // The coded `@` could be the end of a password, so the window gets the server only.
    assert_eq!(after.server_url, "http://127.0.0.1");
    for text in [
        request,
        format!("{failed:?}"),
        format!("{good:?}{after:?}"),
        format!("{:?}", validate_server_url("http://attic:example@8.8.8.8")),
        server_host("attic:example@hub.example.test"),
    ] {
        assert!(
            !text.contains("attic") && !text.contains("example@"),
            "{text}"
        );
    }
}

struct SlowMinerProbe;

impl MinerProbe for SlowMinerProbe {
    fn read_all<'a>(
        &'a self,
        targets: &'a [MinerTarget],
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, MinerSnapshot> {
        Box::pin(async move {
            MinerSnapshot {
                read_at: Some(Utc::now().to_rfc3339()),
                devices: targets
                    .iter()
                    .map(|t| MinerDevice {
                        target: t.url.clone(),
                        protocol: t.protocol.clone(),
                        model: Some("Bitaxe".to_owned()),
                        ok: true,
                        hashrate_ghs: Some(500.0),
                        ..MinerDevice::default()
                    })
                    .collect(),
                errors: Vec::new(),
            }
        })
    }
}

/// F27: LAN miner parser refuses public IPs and AWS IPv6 metadata, omits malformed raw
/// entries (which may hold passwords), and MinerReader reads and tracks revisions.
#[tokio::test]
async fn f27_miners_parser_security_and_reader() {
    let (targets, errs) = parse_target_list(
        "axeos://192.168.1.50, cgminer://10.0.0.12, axeos://8.8.8.8, axeos://[fd00:ec2::254], axeos://user:supersecret@192.168.1.9",
    );
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].port, 80);
    assert_eq!(targets[1].port, 4028);
    assert_eq!(errs.len(), 3);
    assert_eq!(errs[0].kind, MinerTargetErrorKind::NotAllowed);
    assert_eq!(errs[1].kind, MinerTargetErrorKind::NotAllowed);
    assert_eq!(errs[2].kind, MinerTargetErrorKind::Malformed);
    // Bug-shaped: malformed entry error must NOT contain the password.
    assert!(!errs[2].to_string().contains("supersecret"));

    let reader = Arc::new(MinerReader::new(Arc::new(SlowMinerProbe)));
    let snap = reader
        .read_once("axeos://192.168.1.50", Utc::now(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(snap.devices.len(), 1);
    assert_eq!(snap.devices[0].hashrate_ghs, Some(500.0));
}

/// Saved credentials that do not change during the pass.
fn saved(
    creds: &BTreeMap<String, BTreeMap<String, String>>,
) -> impl Fn(&Connection, &str) -> Option<BTreeMap<String, String>> + Send + Sync + use<> {
    let creds = creds.clone();
    move |_, slug| creds.get(slug).cloned()
}

struct FakeRegistrar {
    outcome: std::sync::Mutex<RegisterOutcome>,
}

impl DeviceLinkRegistrar for FakeRegistrar {
    fn register_device<'a>(
        &'a self,
        _slug: &'a str,
        _creds: &'a BTreeMap<String, String>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, RegisterOutcome> {
        Box::pin(async move { *self.outcome.lock().unwrap() })
    }
    fn unlinked_devices(&self, _slug: &str) -> Vec<String> {
        vec!["dev-1".to_owned()]
    }
}

/// F28: Device-link retry backoff (6 min -> 12 min -> ... -> 4 h cap -> 24 h give-up)
/// and gave-up notification.
#[tokio::test]
async fn f28_device_link_retry_backoff_and_give_up() {
    assert_eq!(next_retry_wait(0), DEVICE_LINK_FIRST_RETRY);
    assert_eq!(next_retry_wait(1), Duration::from_secs(12 * 60));
    assert_eq!(next_retry_wait(10), DEVICE_LINK_MAX_RETRY);

    let (_dir, conn) = open_test_db();
    conn.execute(
        "INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at) \
         VALUES('earnapp','c1','ea','img','running','docker',datetime('now'),datetime('now'))",
        [],
    )
    .unwrap();

    let t0 = 1_700_000_000i64;
    upsert_pending_device_link(&conn, &new_pending_device_link("earnapp", "dev-1", t0)).unwrap();

    let mut specs = BTreeMap::new();
    specs.insert(
        "earnapp".to_owned(),
        DeviceLinkSpec {
            slug: "earnapp".to_owned(),
            service_name: "EarnApp".to_owned(),
            id_env: "EARNAPP_UUID".to_owned(),
            url_template: "https://earnapp.com/r/${EARNAPP_UUID}".to_owned(),
            steps: "Open link".to_owned(),
        },
    );
    let mut creds = BTreeMap::new();
    creds.insert(
        "earnapp".to_owned(),
        BTreeMap::from([("EARNAPP_UUID".to_owned(), "dev-1".to_owned())]),
    );

    let conn = std::sync::Mutex::new(conn);
    let reg = FakeRegistrar {
        outcome: std::sync::Mutex::new(RegisterOutcome::RetryLater),
    };

    // At t0 + 6m -> retries and advances attempts to 1.
    let linked = retry_device_links_once(
        &conn,
        &specs,
        &saved(&creds),
        &reg,
        t0 + DEVICE_LINK_FIRST_RETRY.as_secs() as i64,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(linked.is_empty());

    // Failed also covers connection failures, rate limits and provider outages.
    *reg.outcome.lock().unwrap() = RegisterOutcome::Failed;
    let now = t0 + 18 * 60;
    let linked = retry_device_links_once(
        &conn,
        &specs,
        &saved(&creds),
        &reg,
        now,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(linked.is_empty());
    let rows = list_pending_device_links(&conn.lock().unwrap()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].attempts, rows[0].next_at), (2, now + 24 * 60));

    // At t0 + 24h -> gives up and emits notification.
    let _ = retry_device_links_once(
        &conn,
        &specs,
        &saved(&creds),
        &reg,
        t0 + DEVICE_LINK_GIVE_UP.as_secs() as i64,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let notes = gave_up_notifications(&conn.lock().unwrap(), &specs, &creds, &reg).unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].message.contains("https://earnapp.com/r/dev-1"));
}

/// F29: Heartbeat traffic counters per copy, short container IDs, and heartbeat.lock serialization.
#[test]
fn f29_heartbeat_traffic_counters_and_lock() {
    let full_hex = "a".repeat(64);
    assert_eq!(short_container_id(&full_hex), "aaaaaaaaaaaa");
    assert_eq!(short_container_id("native-pid-42"), "native-pid-42");

    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join("heartbeat.lock");
    let mut payload = HeartbeatPayload::default();

    let turn = apply_live_units(
        &lock_path,
        Duration::from_secs(1),
        &mut payload,
        || {
            Ok(vec![ContainerInfo {
                slug: "honeygain".to_owned(),
                name: "cp-hg".to_owned(),
                status: "running".to_owned(),
                container_id: full_hex.clone(),
                instance: 1,
                cpu_known: true,
                cpu_percent: 1.5,
                memory_known: true,
                memory_mb: 42.0,
                net_rx_bytes: Some(1000),
                net_tx_bytes: Some(2000),
                ..ContainerInfo::default()
            }])
        },
        || {
            Ok(vec![ProxiedCopyInfo {
                slug: "earnapp".to_owned(),
                name: "cp-ea-p1".to_owned(),
                status: "running".to_owned(),
                container_id: full_hex.clone(),
                tunnel_status: "running".to_owned(),
                tunnel_container_id: "b".repeat(64),
                net_rx_bytes: Some(300),
                net_tx_bytes: Some(400),
                ..ProxiedCopyInfo::default()
            }])
        },
    );
    assert!(turn.acquired());
    assert_eq!(payload.system_info.containers_listed, Some(true));
    assert_eq!(payload.containers[0].container_id, "aaaaaaaaaaaa");
    assert_eq!(payload.containers[0].net_rx_bytes, Some(1000));
    let proxied = payload.system_info.proxied.as_ref().unwrap();
    assert_eq!(proxied[0].tunnel_container_id, "bbbbbbbbbbbb");

    // While `turn` is held, another process cannot acquire the lock within 50ms.
    let second = acquire_heartbeat_turn(&lock_path, Duration::from_millis(50));
    assert!(!second.acquired());
    drop(turn);
    let third = acquire_heartbeat_turn(&lock_path, Duration::from_millis(50));
    assert!(third.acquired());

    // The same payload again, with the turn held elsewhere: nothing is read, and the
    // readings of the turn before are not passed off as this turn's.
    let again = apply_live_units(
        &lock_path,
        Duration::from_millis(50),
        &mut payload,
        || Ok(Vec::new()),
        || Ok(Vec::new()),
    );
    assert!(!again.acquired());
    assert_eq!(payload.system_info.containers_listed, Some(false));
    assert!(
        payload.system_info.proxied.is_none(),
        "old proxied readings kept for a turn that read nothing"
    );
}

/// With a container reader and no proxied reader, the proxied copies are unknown: the
/// heartbeat carries `proxied: null`, not an empty list the server would read as "no
/// proxied copies".
#[tokio::test]
async fn no_proxied_reader_sends_no_proxied_list() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let transport = Arc::new(FakeUpstreamTransport::default());
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing(
            "",
            "http://192.168.1.10:8080",
            false,
            PairingCredential {
                revision: String::new(),
                worker: "wk".to_owned(),
                enrolment: "enr".to_owned(),
            },
        )
        .unwrap();
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc, transport.clone())
        .with_extras_fn(Arc::new(|| cashpilot_desktop_fleet::HeartbeatExtras {
            live_containers: Some(LiveReading::new(|| Ok(Vec::new()))),
            live_proxied: None,
            ..Default::default()
        }));
    let _ = mgr
        .send_once("http://192.168.1.10:8080", CancellationToken::new())
        .await;
    let sent = transport.sent_payloads();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.system_info.containers_listed, Some(true));
    assert!(sent[0].1.system_info.proxied.is_none());
}

/// M7: Outbound heartbeat payload carries Go's full fields (apps, live containers with traffic
/// counters via apply_live_units, egress_ip, version, gpu_grants, earner_secrets, miner_read
/// feature and miners snapshot).
#[tokio::test]
async fn m7_heartbeat_payload_carries_live_containers_and_go_fields() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let transport = Arc::new(FakeUpstreamTransport::default());
    let ps = PairingStore::new(dir.path(), kc.as_ref());
    ps.publish_pairing(
        "",
        "http://192.168.1.10:8080",
        false,
        PairingCredential {
            revision: String::new(),
            worker: "wk-m7".to_owned(),
            enrolment: "enr-m7".to_owned(),
        },
    )
    .unwrap();

    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc, transport.clone())
        .with_extras_fn(Arc::new(|| cashpilot_desktop_fleet::HeartbeatExtras {
            stored_containers: Vec::new(),
            live_containers: Some(LiveReading::new(|| {
                Ok(vec![ContainerInfo {
                    slug: "honeygain".to_owned(),
                    name: "cp-hg".to_owned(),
                    status: "running".to_owned(),
                    container_id: "a".repeat(64),
                    instance: 1,
                    net_rx_bytes: Some(4200),
                    net_tx_bytes: Some(8400),
                    ..ContainerInfo::default()
                }])
            })),
            live_proxied: Some(LiveReading::new(|| Ok(Vec::new()))),
            egress_ip: "1.1.1.1".to_owned(),
            version: "2.3.0".to_owned(),
            gpu_grants: Some(
                serde_json::json!({"salad": {"vendor": "nvidia", "count": 1, "rocm": false}}),
            ),
            earner_secrets: Some(serde_json::json!({"mode": "env"})),
            miners: Some(MinerSnapshot {
                read_at: Some("2026-12-16T12:00:00Z".to_owned()),
                devices: vec![MinerDevice {
                    target: "axeos://192.168.1.50".to_owned(),
                    protocol: "axeos".to_owned(),
                    ok: true,
                    ..MinerDevice::default()
                }],
                errors: Vec::new(),
            }),
        }));

    let _ = mgr
        .send_once("http://192.168.1.10:8080", CancellationToken::new())
        .await;
    let sent = transport.sent_payloads();
    assert_eq!(sent.len(), 1);
    let p = &sent[0].1;
    assert!(p.apps.is_empty());
    assert_eq!(p.containers.len(), 1);
    assert_eq!(p.containers[0].slug, "honeygain");
    assert_eq!(p.containers[0].container_id, "aaaaaaaaaaaa");
    assert_eq!(p.containers[0].net_rx_bytes, Some(4200));
    assert_eq!(p.system_info.containers_listed, Some(true));
    assert_eq!(p.system_info.egress_ip, "1.1.1.1");
    assert_eq!(p.system_info.version, "2.3.0");
    assert!(p.system_info.gpu_grants.is_some());
    assert!(p.system_info.earner_secrets.is_some());
    assert_eq!(p.system_info.features, vec!["miner_read".to_owned()]);
    assert!(p.system_info.miners.is_some());
}

/// M8: NetworkMinerProbe enforces the resolve-time SSRF guard on DNS names (rejecting public
/// IPs and fd00:ec2::254 even if a DNS name was accepted by the syntax parser).
#[tokio::test]
async fn m8_network_miner_probe_enforces_resolved_dns_ssrf_guard() {
    let probe_public = cashpilot_desktop_fleet::NetworkMinerProbe::new()
        .unwrap()
        .with_resolver(Arc::new(|_host, _port| {
            Box::pin(async { Ok(vec!["1.1.1.1".parse().unwrap()]) })
        }));
    assert_eq!(
        probe_public
            .resolve_checked("evil.example", 80)
            .await
            .unwrap_err(),
        "address not allowed"
    );

    let probe_metadata = cashpilot_desktop_fleet::NetworkMinerProbe::new()
        .unwrap()
        .with_resolver(Arc::new(|_host, _port| {
            Box::pin(async { Ok(vec!["fd00:ec2::254".parse().unwrap()]) })
        }));
    assert_eq!(
        probe_metadata
            .resolve_checked("meta.local", 80)
            .await
            .unwrap_err(),
        "address not allowed"
    );

    let probe_lan = cashpilot_desktop_fleet::NetworkMinerProbe::new()
        .unwrap()
        .with_resolver(Arc::new(|_host, _port| {
            Box::pin(async { Ok(vec!["192.168.1.50".parse().unwrap()]) })
        }));
    assert_eq!(
        probe_lan.resolve_checked("bitaxe.local", 80).await.unwrap(),
        vec!["192.168.1.50".parse::<std::net::IpAddr>().unwrap()]
    );
}

/// M-F, m-f: the firewall's removal revision goes through `PairingStore`, Go's one
/// publication path (`worker_api_firewall.go:267,328` -> `PublishPairing("", "", true, {})`,
/// `internal/config/pairing.go:72-133`). A failed pairing write puts back only
/// `pairingRevision`, `upstreamUrl` and `mode`, and keeps the shared pre-revision
/// accounts. A publication retires this folder's own pre-revision files and, as Go does
/// (`pairing.go:118-123`), the shared pre-revision accounts. The untagged pairing slots
/// carry no proof of which data folder wrote them, so they stay.
#[tokio::test]
async fn mf_firewall_removal_publish_goes_through_pairing_store() {
    use cashpilot_desktop_app::{Firewall, Keychain};
    use cashpilot_desktop_firewall::{ServerCommandsFirewall, server_commands_rule_spec};
    use cashpilot_desktop_runtime::keychain::{
        ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER, ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT,
        KEYRING_SERVICE, Secret,
    };
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join(CONFIG_FILE),
        br#"{"mode":"lead","hostnamePrefix":"keep-me","pairingRevision":"old-marker","upstreamUrl":""}"#,
    )
    .unwrap();
    let kc = FakeKeychain::new(true);
    for account in [
        ACCOUNT_PAIRING,
        ACCOUNT_PAIRING_ALT,
        ACCOUNT_LEGACY_ENROL,
        ACCOUNT_LEGACY_WORKER,
    ] {
        kc.set(KEYRING_SERVICE, account, &Secret::new("stale".to_owned()))
            .unwrap();
    }
    fs::write(dir.path().join(".upstream_worker_key"), "stale").unwrap();
    let store = PairingStore::new(dir.path(), &kc);
    let fake = FakeFirewall::new(true);
    let cancel = CancellationToken::new();
    fake.ensure_rule(
        &server_commands_rule_spec("C:\\cp.exe"),
        None,
        cancel.clone(),
    )
    .await
    .unwrap();
    let fw = ServerCommandsFirewall::new(dir.path(), &fake, "C:\\cp.exe").with_publisher(&store);

    // A failed pairing.json write: the three marker fields are as they were.
    store.set_fail_pairing_writes(Some("disk full".to_owned()));
    assert!(fw.recover_at_start(true, cancel.clone()).await.is_err());
    let cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap()).unwrap();
    assert_eq!(cfg["pairingRevision"], "old-marker");
    assert_eq!(cfg["mode"], "lead");
    // Go `AppConfig.UpstreamURL` is `omitempty` (`config.go:91`): empty stays absent.
    assert!(cfg.get("upstreamUrl").is_none());
    assert_eq!(cfg["hostnamePrefix"], "keep-me");
    assert!(store.read_pairing().unwrap().is_none());
    for account in [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER] {
        assert_eq!(
            kc.get(KEYRING_SERVICE, account).unwrap().expose(),
            "stale",
            "{account} must survive a publication that did not land"
        );
    }

    // The publication itself.
    store.set_fail_pairing_writes(None);
    fw.recover_at_start(true, cancel).await.unwrap();
    let p = store.read_pairing().unwrap().unwrap();
    assert!(
        p.alternate,
        "Go: Alternate = !current.Alternate, and there was none"
    );
    assert!(p.remove_firewall);
    assert!(p.server_url.is_empty());
    let cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap()).unwrap();
    assert_eq!(cfg["pairingRevision"], p.revision.as_str());
    assert_eq!(cfg["hostnamePrefix"], "keep-me");
    for account in [ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT] {
        assert_eq!(
            kc.get(KEYRING_SERVICE, account).unwrap().expose(),
            "stale",
            "{account} may be another data folder's and must be kept"
        );
    }
    for account in [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER] {
        assert!(
            kc.get(KEYRING_SERVICE, account).is_err(),
            "{account} is deleted on every publication, as Go does"
        );
    }
    assert!(!dir.path().join(".upstream_worker_key").exists());
}

/// A pass that records the paused clock's offset from `t0` each time it runs.
fn recording_pass(
    t0: tokio::time::Instant,
    runs: Arc<std::sync::Mutex<Vec<Duration>>>,
    first_run_takes: Duration,
) -> Arc<DeviceLinkPassFn> {
    Arc::new(move |_now, _cancel| {
        let runs = Arc::clone(&runs);
        Box::pin(async move {
            let first = {
                let mut runs = runs.lock().unwrap();
                runs.push(t0.elapsed());
                runs.len() == 1
            };
            if first {
                tokio::time::sleep(first_run_takes).await;
            }
        })
    })
}

/// F28: the retry loop runs a pass at once and then every 3 minutes (Go
/// `startDeviceLinkRetry`, app_device_links.go:149-170, `deviceLinkTick`), and nothing
/// runs after `stop`.
#[tokio::test(start_paused = true)]
async fn f28_retry_loop_runs_at_once_then_on_every_tick() {
    assert_eq!(DEVICE_LINK_TICK, Duration::from_secs(3 * 60));
    let t0 = tokio::time::Instant::now();
    let runs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let parent = CancellationToken::new();
    let retry = DeviceLinkRetry::start(
        &parent,
        DEVICE_LINK_TICK,
        recording_pass(t0, Arc::clone(&runs), Duration::ZERO),
    );
    tokio::time::sleep(DEVICE_LINK_TICK * 3 + Duration::from_secs(1)).await;
    let minute = Duration::from_secs(60);
    assert_eq!(
        *runs.lock().unwrap(),
        vec![Duration::ZERO, minute * 3, minute * 6, minute * 9]
    );
    retry.stop().await;
    tokio::time::sleep(DEVICE_LINK_TICK * 5).await;
    assert_eq!(runs.lock().unwrap().len(), 4, "a pass ran after stop");
}

/// F28: a pass longer than a tick is followed by one pass at once, then the loop keeps
/// its 3-minute beat; the missed ticks are dropped, as Go's `time.Ticker` drops them.
#[tokio::test(start_paused = true)]
async fn f28_a_long_pass_drops_the_missed_ticks() {
    let t0 = tokio::time::Instant::now();
    let runs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let minute = Duration::from_secs(60);
    let retry = DeviceLinkRetry::start(
        &CancellationToken::new(),
        DEVICE_LINK_TICK,
        recording_pass(t0, Arc::clone(&runs), minute * 7),
    );
    tokio::time::sleep(minute * 10).await;
    assert_eq!(
        *runs.lock().unwrap(),
        vec![Duration::ZERO, minute * 7, minute * 9]
    );
    retry.stop().await;
}

/// F28: `stop` cancels the pass in flight and returns only once it has finished (Go
/// `stopDeviceLinkRetry`: Shutdown never closes the store under a retry being written),
/// and the app's own end stops the loop too.
#[tokio::test(start_paused = true)]
async fn f28_stop_waits_for_the_pass_in_flight() {
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = Arc::clone(&finished);
    let pass: Arc<DeviceLinkPassFn> = Arc::new(move |_now, cancel| {
        let done = Arc::clone(&done);
        Box::pin(async move {
            cancel.cancelled().await;
            // The write that was under way when the stop came.
            tokio::time::sleep(Duration::from_secs(1)).await;
            done.store(true, std::sync::atomic::Ordering::SeqCst);
        })
    });
    let retry = DeviceLinkRetry::start(&CancellationToken::new(), DEVICE_LINK_TICK, pass);
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(!finished.load(std::sync::atomic::Ordering::SeqCst));
    retry.stop().await;
    assert!(finished.load(std::sync::atomic::Ordering::SeqCst));

    // The parent's end stops the loop as well.
    let t0 = tokio::time::Instant::now();
    let runs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let parent = CancellationToken::new();
    let retry = DeviceLinkRetry::start(
        &parent,
        DEVICE_LINK_TICK,
        recording_pass(t0, Arc::clone(&runs), Duration::ZERO),
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    parent.cancel();
    tokio::time::sleep(DEVICE_LINK_TICK * 3).await;
    assert_eq!(runs.lock().unwrap().len(), 1);
    retry.stop().await;
}

struct CountingRegistrar {
    asked: std::sync::Mutex<Vec<String>>,
}

impl DeviceLinkRegistrar for CountingRegistrar {
    fn register_device<'a>(
        &'a self,
        slug: &'a str,
        _creds: &'a BTreeMap<String, String>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, RegisterOutcome> {
        Box::pin(async move {
            self.asked.lock().unwrap().push(slug.to_owned());
            RegisterOutcome::Added
        })
    }
    fn unlinked_devices(&self, _slug: &str) -> Vec<String> {
        Vec::new()
    }
}

/// F28 end to end over the store, ported from Go `TestTheRetryRunsOnItsOwnLoop`
/// (device_link_retry_test.go:244-256): a registration due ten minutes ago is added by
/// the loop's first pass.
#[tokio::test(flavor = "multi_thread")]
async fn f28_the_retry_runs_on_its_own_loop() {
    let (dir, conn) = open_test_db();
    conn.execute(
        "INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at) \
         VALUES('earnapp','c1','ea','img','running','docker',datetime('now'),datetime('now'))",
        [],
    )
    .unwrap();
    let due = Utc::now().timestamp() - 10 * 60;
    let mut row = new_pending_device_link("earnapp", "dev-1", due);
    row.next_at = due;
    upsert_pending_device_link(&conn, &row).unwrap();

    let specs = Arc::new(BTreeMap::from([(
        "earnapp".to_owned(),
        DeviceLinkSpec {
            slug: "earnapp".to_owned(),
            service_name: "EarnApp".to_owned(),
            id_env: "EARNAPP_UUID".to_owned(),
            url_template: "https://earnapp.com/r/${EARNAPP_UUID}".to_owned(),
            steps: "Open link".to_owned(),
        },
    )]));
    let creds = Arc::new(BTreeMap::from([(
        "earnapp".to_owned(),
        BTreeMap::from([("EARNAPP_UUID".to_owned(), "dev-1".to_owned())]),
    )]));
    let registrar = Arc::new(CountingRegistrar {
        asked: std::sync::Mutex::new(Vec::new()),
    });
    let db = dir.path().join(cashpilot_store_desktop::DATABASE_NAME);
    let reg = Arc::clone(&registrar);
    let pass: Arc<DeviceLinkPassFn> = Arc::new(move |now, cancel| {
        let (db, specs, creds, reg) = (
            db.clone(),
            Arc::clone(&specs),
            Arc::clone(&creds),
            Arc::clone(&reg),
        );
        Box::pin(async move {
            let conn = std::sync::Mutex::new(Connection::open(db).unwrap());
            let _ =
                retry_device_links_once(&conn, &specs, &saved(&creds), reg.as_ref(), now, cancel)
                    .await;
        })
    });
    let retry = DeviceLinkRetry::start(&CancellationToken::new(), DEVICE_LINK_TICK, pass);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !list_pending_device_links(&conn).unwrap().is_empty()
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    retry.stop().await;
    assert_eq!(*registrar.asked.lock().unwrap(), vec!["earnapp".to_owned()]);
    assert!(list_pending_device_links(&conn).unwrap().is_empty());
}

/// A provider that never answers.
struct SilentRegistrar;

impl DeviceLinkRegistrar for SilentRegistrar {
    fn register_device<'a>(
        &'a self,
        _slug: &'a str,
        _creds: &'a BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, RegisterOutcome> {
        Box::pin(async move {
            cancel.cancelled().await;
            RegisterOutcome::Added
        })
    }
    fn unlinked_devices(&self, _slug: &str) -> Vec<String> {
        Vec::new()
    }
}

/// F28: each provider call of a pass gets 20 s (Go `context.WithTimeout(ctx,
/// 20*time.Second)`, app_device_links.go:120); a call that runs out is a refusal, so
/// the row backs off and the pass, and the loop's stop, are not held up.
#[tokio::test(start_paused = true)]
async fn f28_a_silent_provider_call_runs_out_after_20s() {
    assert_eq!(DEVICE_LINK_CALL_TIMEOUT, Duration::from_secs(20));
    let (_dir, conn) = open_test_db();
    conn.execute(
        "INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at) \
         VALUES('earnapp','c1','ea','img','running','docker',datetime('now'),datetime('now'))",
        [],
    )
    .unwrap();
    let t0 = 1_700_000_000i64;
    upsert_pending_device_link(&conn, &new_pending_device_link("earnapp", "dev-1", t0)).unwrap();
    let specs = BTreeMap::from([(
        "earnapp".to_owned(),
        DeviceLinkSpec {
            slug: "earnapp".to_owned(),
            service_name: "EarnApp".to_owned(),
            id_env: "EARNAPP_UUID".to_owned(),
            url_template: String::new(),
            steps: String::new(),
        },
    )]);
    let creds = BTreeMap::from([(
        "earnapp".to_owned(),
        BTreeMap::from([("EARNAPP_UUID".to_owned(), "dev-1".to_owned())]),
    )]);
    let conn = std::sync::Mutex::new(conn);
    let started = tokio::time::Instant::now();
    let now = t0 + DEVICE_LINK_FIRST_RETRY.as_secs() as i64;
    let linked = retry_device_links_once(
        &conn,
        &specs,
        &saved(&creds),
        &SilentRegistrar,
        now,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(linked.is_empty());
    assert_eq!(started.elapsed(), Duration::from_secs(20));
    let rows = list_pending_device_links(&conn.lock().unwrap()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].attempts, 1);
    assert_eq!(rows[0].next_at, now + 12 * 60);
}

/// Engines for a `DesktopApp` whose pairing engine is B19e's real enroller, on the
/// same keychain the app verifies the committed pairing through.
fn app_with_enroller(
    dir: &std::path::Path,
    wrap: impl FnOnce(DesktopPairingEnroller) -> Arc<dyn PairingEnroller>,
) -> cashpilot_desktop_app::DesktopApp {
    app_on_keychain(dir, Arc::new(FakeKeychain::default()), wrap)
}

/// [`app_with_enroller`] on a keychain the test keeps, so it can seed shared entries.
fn app_on_keychain(
    dir: &std::path::Path,
    kc: Arc<FakeKeychain>,
    wrap: impl FnOnce(DesktopPairingEnroller) -> Arc<dyn PairingEnroller>,
) -> cashpilot_desktop_app::DesktopApp {
    use cashpilot_desktop_app::traits::{
        FakeCatalogProvider, FakeContainerRuntime, FakeLanFence, FakeSchedulerProvider,
        FakeServiceRegistrar, FakeUpstreamProvider, Keychain,
    };
    let transport = Arc::new(FakeUpstreamTransport::default());
    let enroller = DesktopPairingEnroller::new(
        dir,
        Arc::clone(&kc) as Arc<dyn Keychain>,
        transport,
        "my-pc",
        "cid-1",
    );
    let engines = cashpilot_desktop_app::Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: kc,
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: wrap(enroller),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let app = cashpilot_desktop_app::DesktopApp::new(
        engines,
        Arc::new(cashpilot_desktop_app::NoopEventSink),
    );
    app.startup(cashpilot_desktop_app::StartupOptions::new(dir))
        .unwrap();
    app
}

fn join_values() -> BTreeMap<String, String> {
    let mut vals = BTreeMap::new();
    vals.insert(
        "upstreamUrl".to_owned(),
        "http://192.168.1.10:8080".to_owned(),
    );
    vals.insert("upstreamKey".to_owned(), "enrol-secret-1".to_owned());
    vals
}

/// A Settings save with an address and key enrols through B19e's enroller. The app
/// accepts it because the enroller reports the revision it published, which is the
/// revision pairing.json and config.json carry.
#[tokio::test]
async fn f06_settings_enrolment_through_the_desktop_enroller_is_accepted() {
    let dir = TempDir::new().unwrap();
    let app = app_with_enroller(dir.path(), |e| Arc::new(e));
    app.save_settings(&join_values())
        .await
        .expect("the enrolment the enroller committed is accepted");

    let pairing: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("pairing.json")).unwrap())
            .unwrap();
    let cfg: DesktopConfig =
        serde_json::from_str(&fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap()).unwrap();
    let revision = pairing["revision"].as_str().unwrap();
    assert!(!revision.is_empty());
    assert_eq!(cfg.pairing_revision, revision);
    assert_eq!(cfg.upstream_url, "http://192.168.1.10:8080");
}

/// The window hides the user name and password of an old address, so the user cannot take
/// them out. A new key for that address goes on; an address with them that the user enters
/// is refused.
#[tokio::test]
async fn a_new_key_for_an_old_address_with_a_password_is_accepted() {
    const OLD: &str = "https://attic:example@hub.example.test/base";
    const SHOWN: &str = "https://hub.example.test/base";
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let store = PairingStore::new(dir.path(), kc.as_ref());
    store
        .publish_pairing(
            "",
            OLD,
            false,
            PairingCredential {
                revision: String::new(),
                worker: "wk-old".to_owned(),
                enrolment: "enr-old".to_owned(),
            },
        )
        .unwrap();
    // With an identity this version opens the folder.
    cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir.path(), None).unwrap();
    let app = app_on_keychain(dir.path(), Arc::clone(&kc), |e| Arc::new(e));
    // The window shows the address without the password and sends it back like that.
    let mut values = join_values();
    values.insert("upstreamUrl".to_owned(), SHOWN.to_owned());
    app.save_settings(&values).await.unwrap();
    let (pairing, cred) = store.read_pairing_credential(false).unwrap();
    assert_eq!(
        (pairing.server_url.as_str(), pairing.suspended),
        (OLD, false)
    );
    assert_eq!(cred.enrolment, "enrol-secret-1");

    // An address with a password that the user enters is refused, and no answer repeats it.
    const NEW: &str = "https://me:typed-word@new.example.test";
    values.insert("upstreamUrl".to_owned(), NEW.to_owned());
    let refused = app.save_settings(&values).await.unwrap_err();
    assert!(refused.contains("user name or password"), "{refused}");
    let transport = Arc::new(FakeUpstreamTransport::default());
    let join = async |block: &str, url: &str| {
        let enroller = DesktopPairingEnroller::new(
            dir.path(),
            Arc::clone(&kc) as Arc<dyn cashpilot_desktop_app::Keychain>,
            Arc::clone(&transport) as _,
            "my-pc",
            "cid-1",
        );
        let mut req = JoinRequest::new(url, "enrol-secret-2");
        req.block = block.to_owned();
        enroller
            .enrol(&req, Some(&pairing), None, CancellationToken::new())
            .await
            .unwrap()
    };
    let block = |url: &str| format!("CASHPILOT_UI_URL={url}\nCASHPILOT_API_KEY=enrol-secret-2");
    for result in [
        join("", NEW).await,
        join(&block(NEW), "").await,
        join(&block(OLD), OLD).await,
    ] {
        assert_eq!((result.ok, result.code.as_str()), (false, "input"));
        let text = format!("{refused}{result:?}");
        assert!(
            !text.contains("typed-word") && !text.contains("example@"),
            "{text}"
        );
    }
    assert!(transport.sent_payloads().is_empty());
    assert_eq!(store.read_pairing().unwrap().unwrap().server_url, OLD);

    // The answer to the join and the one to a Leave show the address without them too.
    let joined = join("", OLD).await;
    assert_eq!((joined.ok, joined.server_url.as_str()), (true, SHOWN));
    let left = switch_to_lead(
        dir.path(),
        kc.as_ref(),
        &FakeFirewall::default(),
        "/opt/app",
        "my-pc",
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(left.server_url, SHOWN);
}

/// The enroller's receipt must name the revision it committed. A receipt for any
/// other revision is refused, even though a matching pairing for the server is on disk.
#[tokio::test]
async fn f06_settings_enrolment_with_a_mismatched_revision_is_refused() {
    struct WrongReceipt(DesktopPairingEnroller);
    impl PairingEnroller for WrongReceipt {
        fn enrol<'a>(
            &'a self,
            req: &'a JoinRequest,
            current: Option<&'a cashpilot_desktop_runtime::config::Pairing>,
            worker: Option<&'a str>,
            cancel: CancellationToken,
        ) -> BoxFuture<
            'a,
            Result<cashpilot_desktop_app::JoinResult, cashpilot_desktop_app::PairingError>,
        > {
            Box::pin(async move {
                let mut res = self.0.enrol(req, current, worker, cancel).await?;
                assert!(res.ok && !res.revision.is_empty());
                res.revision.push_str("-other");
                Ok(res)
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let app = app_with_enroller(dir.path(), |e| Arc::new(WrongReceipt(e)));
    let err = app
        .save_settings(&join_values())
        .await
        .expect_err("a receipt for another revision is not this enrolment's");
    assert!(err.contains("no matching pairing was published"), "{err}");
}

/// The desktop app's own credential reads (the Settings page here) must not use a
/// same-revision shared keychain entry that another data folder tagged as its own.
/// They read through the owner-checked reader, like `PairingStore` does.
#[tokio::test]
async fn the_app_never_uses_another_folders_pairing_key() {
    use cashpilot_desktop_app::Keychain;
    use cashpilot_desktop_runtime::keychain::{
        ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT, KEYRING_SERVICE, Secret,
    };
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::default());
    let app = app_on_keychain(dir.path(), Arc::clone(&kc), |e| Arc::new(e));
    app.save_settings(&join_values()).await.unwrap();
    let used_key = || {
        cashpilot_desktop_app::read_pairing_owned(dir.path(), kc.as_ref())
            .unwrap()
            .and_then(|(_, cred)| cred)
            .map(|cred| cred.enrolment)
    };
    // The Settings page says whether a key is saved, never which.
    let row = || {
        app.get_settings_state()
            .unwrap()
            .environment
            .into_iter()
            .find(|e| e.key == "upstreamKey")
            .map(|e| (e.value, e.saved))
            .unwrap()
    };
    assert_eq!(used_key().as_deref(), Some("enrol-secret-1"));
    assert_eq!(row(), (String::new(), Some(true)));

    let pairing: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("pairing.json")).unwrap())
            .unwrap();
    let account = if pairing["alternate"].as_bool().unwrap_or(false) {
        ACCOUNT_PAIRING_ALT
    } else {
        ACCOUNT_PAIRING
    };
    let foreign = serde_json::json!({
        "revision": pairing["revision"],
        "worker": "wk-foreign",
        "enrolment": "enr-foreign",
        "owner": "00000000-0000-4000-8000-000000000001@/some/other/folder",
    });
    kc.set(KEYRING_SERVICE, account, &Secret::new(foreign.to_string()))
        .unwrap();
    assert_eq!(
        used_key().as_deref(),
        Some("enrol-secret-1"),
        "the app read another data folder's pairing key"
    );
    assert_eq!(row(), (String::new(), Some(true)));
}

/// Go's untagged shared entry stays exactly as Go wrote it through every writer: the
/// fleet's one-time copy into this folder's file, the app's owner-checked reads, and a
/// Leave from Settings (the app routes its publication and cleanup away from an
/// untagged entry).
#[tokio::test]
async fn the_go_entry_is_untouched_by_the_fleet_copy_and_the_app() {
    use cashpilot_desktop_app::Keychain;
    use cashpilot_desktop_runtime::keychain::{
        ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING, FALLBACK_PAIRING_ALT,
        KEYRING_SERVICE, Secret,
    };
    let dir = TempDir::new().unwrap();
    // The upgrade from Go creates the client identity before anything else runs
    // (`upgrade.rs`), so this folder's owner tag is known to both readers.
    cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir.path(), Some("old-pc"))
        .unwrap();
    let kc = Arc::new(FakeKeychain::default());
    let app = app_on_keychain(dir.path(), Arc::clone(&kc), |e| Arc::new(e));
    app.save_settings(&join_values()).await.unwrap();
    let pairing: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("pairing.json")).unwrap())
            .unwrap();
    let (account, fallback) = if pairing["alternate"].as_bool().unwrap_or(false) {
        (ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING_ALT)
    } else {
        (ACCOUNT_PAIRING, FALLBACK_PAIRING)
    };
    // An upgrade from Go: the credential is only in the untagged shared entry.
    fs::remove_file(dir.path().join(fallback)).unwrap();
    let go_entry = serde_json::json!({
        "revision": pairing["revision"],
        "worker": "wk-go",
        "enrolment": "enrol-secret-1",
    })
    .to_string();
    kc.set(KEYRING_SERVICE, account, &Secret::new(go_entry.clone()))
        .unwrap();
    let entry = || {
        kc.get(KEYRING_SERVICE, account)
            .map(|s| s.expose().to_owned())
            .unwrap_or_default()
    };

    let (_, cred) = PairingStore::new(dir.path(), kc.as_ref())
        .read_pairing_credential(false)
        .unwrap();
    assert_eq!(cred.worker, "wk-go");
    assert!(
        dir.path().join(fallback).exists(),
        "the fleet did not copy it"
    );
    assert_eq!(entry(), go_entry, "the fleet's copy changed the Go entry");

    app.get_settings_state().unwrap();
    assert_eq!(entry(), go_entry, "the app's read changed the Go entry");

    let mut leave = BTreeMap::new();
    leave.insert("upstreamUrl".to_owned(), String::new());
    leave.insert("upstreamKey".to_owned(), String::new());
    app.save_settings(&leave).await.unwrap();
    let cfg: DesktopConfig =
        serde_json::from_str(&fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap()).unwrap();
    assert_eq!(cfg.upstream_url, "", "the Leave did not happen");
    assert_eq!(entry(), go_entry, "the app's Leave changed the Go entry");
}

/// Join heartbeats and the local device row in GetFleetState send Go `runtime.GOOS` /
/// `runtime.GOARCH` labels (`darwin`, `amd64`/`arm64`), never raw Rust `std::env::consts`
/// names (`macos`, `x86_64`/`aarch64`).
#[tokio::test]
async fn join_payload_and_fleet_view_use_go_os_and_arch() {
    assert_eq!(go_os("macos"), "darwin");
    assert_eq!(go_arch("x86_64"), "amd64");
    assert_eq!(go_arch("aarch64"), "arm64");

    let (dir, conn) = open_test_db();
    let kc = Arc::new(FakeKeychain::new(true));
    let transport = Arc::new(FakeUpstreamTransport::default());
    let req = JoinRequest::new("http://192.168.1.10:8080", "enrol-secret-go-os");
    let res = join_cashpilot(
        dir.path(),
        Some(&conn),
        kc.as_ref(),
        transport.as_ref(),
        &req,
        "my-pc",
        "cid-go-os",
        "",
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(res.ok);

    let sent = transport.sent_payloads();
    assert_eq!(sent.len(), 1);
    let expected_os = go_os(std::env::consts::OS);
    let expected_arch = go_arch(std::env::consts::ARCH);
    assert_eq!(sent[0].1.system_info.os, expected_os);
    assert_eq!(sent[0].1.system_info.arch, expected_arch);
    assert_ne!(sent[0].1.system_info.os, "macos");
    assert_ne!(sent[0].1.system_info.arch, "x86_64");
    assert_ne!(sent[0].1.system_info.arch, "aarch64");

    let state = get_fleet_state(&FleetStateInputs {
        conn: &conn,
        master_key: &[7u8; 32],
        hostname: "my-pc",
        hostname_prefix: "",
        fleet_bind_address: "127.0.0.1",
        fleet_port: 8087,
        fleet_server_enabled: false,
        joined: true,
        listen_addr: "127.0.0.1:8087",
        lan_address: "192.168.1.50",
        fleet_key: "fleet-key-go-os",
        visible_services_count: 0,
        local_miners: None,
        now: Utc::now(),
    })
    .unwrap();
    let local = state
        .devices
        .iter()
        .find(|d| d.id == 0)
        .expect("local desktop row");
    assert_eq!(local.os, expected_os);
    assert_eq!(local.arch, expected_arch);
    assert_ne!(local.os, "macos");
    assert_ne!(local.arch, "x86_64");
    assert_ne!(local.arch, "aarch64");
}

fn hold_lock(path: &std::path::Path) -> fs::File {
    let held = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .unwrap();
    held.lock().unwrap();
    held
}

/// A join whose pairing is committed keeps its receipt even when config.json cannot be
/// read afterwards: Go reads the switch from memory there (`mode.go:287`) and returns
/// the join. The account lock holds the publication just after its commit, while the
/// test breaks config.json.
#[tokio::test]
async fn join_keeps_its_receipt_when_config_breaks_after_the_commit() {
    let (dir, conn) = open_test_db();
    let account = TempDir::new().unwrap();
    let lock_path = account.path().join("keychain.lock");
    let kc = Arc::new(FakeKeychain::new(true));
    kc.set_account_lock_path(Some(lock_path.clone()));
    let held = hold_lock(&lock_path);
    let transport = Arc::new(FakeUpstreamTransport::default());
    let key = format!("enrol-{}", "receipt");
    let req = JoinRequest::new("http://192.168.1.10:8080", &key);
    let app_dir = dir.path().to_path_buf();
    let breaker = async {
        let pairing = app_dir.join("pairing.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !pairing.exists() {
            assert!(std::time::Instant::now() < deadline, "no publication");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        fs::write(app_dir.join(CONFIG_FILE), "{not json").unwrap();
        drop(held);
    };
    let (res, ()) = tokio::join!(
        join_cashpilot(
            dir.path(),
            Some(&conn),
            kc.as_ref(),
            transport.as_ref(),
            &req,
            "my-pc",
            "cid-receipt",
            "",
            CancellationToken::new(),
        ),
        breaker
    );
    let res = res.expect("a committed join must not be reported as failed");
    assert!(res.ok);
    let p: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("pairing.json")).unwrap())
            .unwrap();
    assert!(!res.revision.is_empty());
    assert_eq!(p["revision"], res.revision.as_str());
}

/// The async publication waits for the legacy prompt record's lock on the async timer:
/// a holder on the same single-threaded executor can still run, and `cancel` ends the
/// wait at once instead of after Go's 10 s lock wait.
#[tokio::test]
async fn first_async_publication_waits_for_the_prompt_lock_cancellably() {
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    fs::write(dir.path().join("server-commands-firewall.json"), "{}").unwrap();
    let held = hold_lock(&dir.path().join("server-commands-firewall.json.lock"));
    let store = PairingStore::new(dir.path(), &kc);
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.cancel();
        }
    };
    let started = std::time::Instant::now();
    let (res, ()) = tokio::join!(
        store.publish_pairing_async(
            "",
            "https://hub1.example",
            false,
            PairingCredential {
                revision: String::new(),
                worker: String::new(),
                enrolment: format!("enr-{}", 1),
            },
            &cancel,
        ),
        canceller
    );
    assert!(res.is_err(), "a cancelled wait publishes nothing");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "cancel must end the prompt-lock wait, took {:?}",
        started.elapsed()
    );
    assert!(store.read_pairing().unwrap().is_none());
    drop(held);

    // Free lock: the publication goes through and retires the record.
    let p = store
        .publish_pairing_async(
            "",
            "https://hub1.example",
            false,
            PairingCredential {
                revision: String::new(),
                worker: String::new(),
                enrolment: format!("enr-{}", 2),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(p.remove_firewall);
    assert!(!dir.path().join("server-commands-firewall.json").exists());
}

/// Resets the row to a new attempt while the provider call runs, as a redeploy does,
/// then answers `outcome`.
struct ResettingRegistrar<'c> {
    conn: &'c std::sync::Mutex<Connection>,
    reset_at: i64,
    outcome: RegisterOutcome,
}

impl DeviceLinkRegistrar for ResettingRegistrar<'_> {
    fn register_device<'a>(
        &'a self,
        slug: &'a str,
        _creds: &'a BTreeMap<String, String>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, RegisterOutcome> {
        Box::pin(async move {
            let c = self.conn.lock().unwrap();
            upsert_pending_device_link(&c, &new_pending_device_link(slug, "dev-1", self.reset_at))
                .unwrap();
            self.outcome
        })
    }
    fn unlinked_devices(&self, _slug: &str) -> Vec<String> {
        Vec::new()
    }
}

/// A provider result applies only to the attempt that started the call. A redeploy that
/// reset the same row during the call keeps its row and its own retry schedule.
#[tokio::test]
async fn f28_a_provider_result_never_lands_on_a_reset_attempt() {
    for outcome in [RegisterOutcome::Added, RegisterOutcome::RetryLater] {
        let (_dir, conn) = open_test_db();
        conn.execute(
            "INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at) \
             VALUES('earnapp','c1','ea','img','running','docker',datetime('now'),datetime('now'))",
            [],
        )
        .unwrap();
        let t0 = 1_700_000_000i64;
        upsert_pending_device_link(&conn, &new_pending_device_link("earnapp", "dev-1", t0))
            .unwrap();
        let specs = BTreeMap::from([(
            "earnapp".to_owned(),
            DeviceLinkSpec {
                slug: "earnapp".to_owned(),
                service_name: "EarnApp".to_owned(),
                id_env: "EARNAPP_UUID".to_owned(),
                url_template: "https://earnapp.com/r/${EARNAPP_UUID}".to_owned(),
                steps: "Open link".to_owned(),
            },
        )]);
        let creds = BTreeMap::from([(
            "earnapp".to_owned(),
            BTreeMap::from([("EARNAPP_UUID".to_owned(), "dev-1".to_owned())]),
        )]);
        let conn = std::sync::Mutex::new(conn);
        let now = t0 + DEVICE_LINK_FIRST_RETRY.as_secs() as i64;
        let reg = ResettingRegistrar {
            conn: &conn,
            reset_at: now,
            outcome,
        };
        let linked = retry_device_links_once(
            &conn,
            &specs,
            &saved(&creds),
            &reg,
            now,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(linked.is_empty(), "{outcome:?}: the old attempt was linked");
        let rows = list_pending_device_links(&conn.lock().unwrap()).unwrap();
        assert_eq!(
            rows,
            vec![new_pending_device_link("earnapp", "dev-1", now)],
            "{outcome:?}: the reset attempt was changed"
        );
        let events: i64 = conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM runtime_events WHERE event = 'device_linked'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(events, 0, "{outcome:?}");
    }
}

/// Saves a second API key while the provider call for the first one runs.
struct RekeyingRegistrar {
    key: Arc<std::sync::Mutex<Option<&'static str>>>,
    next: Option<&'static str>,
    outcome: RegisterOutcome,
    asked: std::sync::Mutex<Vec<String>>,
}

impl DeviceLinkRegistrar for RekeyingRegistrar {
    fn register_device<'a>(
        &'a self,
        _slug: &'a str,
        creds: &'a BTreeMap<String, String>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, RegisterOutcome> {
        Box::pin(async move {
            self.asked.lock().unwrap().push(creds["API_KEY"].clone());
            *self.key.lock().unwrap() = self.next;
            self.outcome
        })
    }
    fn unlinked_devices(&self, _slug: &str) -> Vec<String> {
        Vec::new()
    }
}

/// The device id stays when only the API key is replaced. An answer for the old key says
/// nothing about the new account: the entry waits, and the next pass asks with the new key.
#[tokio::test]
async fn f28_a_provider_result_for_a_replaced_key_changes_nothing() {
    for outcome in [RegisterOutcome::Added, RegisterOutcome::RetryLater] {
        for next in [Some("second"), None] {
            let (_dir, conn) = open_test_db();
            conn.execute(
                "INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at) \
                 VALUES('proxyrack','c1','pr','img','running','docker',datetime('now'),datetime('now'))",
                [],
            )
            .unwrap();
            let t0 = 1_700_000_000i64;
            let row = new_pending_device_link("proxyrack", "dev-1", t0);
            upsert_pending_device_link(&conn, &row).unwrap();
            let specs = BTreeMap::from([(
                "proxyrack".to_owned(),
                DeviceLinkSpec {
                    slug: "proxyrack".to_owned(),
                    service_name: "ProxyRack".to_owned(),
                    id_env: "UUID".to_owned(),
                    url_template: String::new(),
                    steps: String::new(),
                },
            )]);
            let key = Arc::new(std::sync::Mutex::new(Some("first")));
            let stored = Arc::clone(&key);
            let creds = move |_: &Connection, _: &str| {
                let key = (*stored.lock().unwrap())?;
                Some(BTreeMap::from([
                    ("UUID".to_owned(), "dev-1".to_owned()),
                    ("API_KEY".to_owned(), key.to_owned()),
                ]))
            };
            let conn = std::sync::Mutex::new(conn);
            let reg = RekeyingRegistrar {
                key,
                next,
                outcome,
                asked: std::sync::Mutex::new(Vec::new()),
            };
            // Long past the last retry too: the new key gets its own chance.
            let now = t0 + DEVICE_LINK_GIVE_UP.as_secs() as i64;
            let pass = || {
                retry_device_links_once(&conn, &specs, &creds, &reg, now, CancellationToken::new())
            };
            assert!(pass().await.unwrap().is_empty(), "{outcome:?} {next:?}");
            let rows = list_pending_device_links(&conn.lock().unwrap()).unwrap();
            assert_eq!(rows, vec![row], "{outcome:?} {next:?}");
            let events: i64 = conn
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM runtime_events", [], |r| r.get(0))
                .unwrap();
            assert_eq!(events, 0, "{outcome:?} {next:?}");

            pass().await.unwrap();
            let asked = reg.asked.lock().unwrap().clone();
            let expected: Vec<_> = Some("first").into_iter().chain(next).collect();
            assert_eq!(asked, expected);
            let rows = list_pending_device_links(&conn.lock().unwrap()).unwrap();
            let done = next.is_some() && outcome == RegisterOutcome::Added;
            assert_eq!(rows.is_empty(), done, "{outcome:?} {next:?}");
        }
    }
}

/// Go `saveWorkerCredentials` (`app_credentials.go:192-218`) counts as an explicit save
/// (`lock.explicitSaves++`, :214), so a local deploy that started earlier does not save
/// its form over it (Go `saveLocalDeployCredentials`, :161). The deploy side below is
/// the check `desktop-services` runs before its form save.
#[tokio::test]
async fn worker_deploy_save_wins_over_a_local_deploy_already_running() {
    let dir = TempDir::new().unwrap();
    let app = app_with_enroller(dir.path(), |e| Arc::new(e));
    let field = |k: &str, v: &str| (k.to_owned(), v.to_owned());
    let stored = BTreeMap::from([field("email", "old@example.com"), field("region", "eu")]);
    app.save_credentials("earnapp", &stored).unwrap();

    // A local deploy starts: Go `startDeploy` reads the explicit-save count.
    let start_saves = app
        .lock_explicit_credential_saves()
        .unwrap()
        .get("earnapp")
        .copied()
        .unwrap_or(0);

    // A worker deploy saves its typed, non-blank values meanwhile.
    let host = cashpilot_desktop_fleet::DesktopAppDeployHost {
        app: &app,
        app_dir: dir.path().to_path_buf(),
    };
    let typed = BTreeMap::from([field("email", "worker@example.com"), field("region", "  ")]);
    cashpilot_desktop_fleet::save_worker_credentials(&host, "earnapp", &typed).unwrap();
    let after_worker =
        BTreeMap::from([field("email", "worker@example.com"), field("region", "eu")]);
    assert_eq!(app.get_credentials("earnapp").unwrap(), after_worker);

    // The local deploy finishes and saves its form only if no explicit save came after.
    let form = BTreeMap::from([field("email", "form@example.com"), field("region", "us")]);
    {
        let saves = app.lock_explicit_credential_saves().unwrap();
        if saves.get("earnapp").copied().unwrap_or(0) == start_saves {
            app.save_credentials("earnapp", &form).unwrap();
        }
    }
    assert_eq!(app.get_credentials("earnapp").unwrap(), after_worker);
}

/// `LiveDeviceLinkRegistrar` maps ProxyRack registration outcomes
/// (`Added`, `RetryLater` on "try again", fallback to `/api/device/status` on already-added)
/// and forwards `unlinked_devices` / state updates through the shared callbacks.
#[tokio::test]
async fn live_device_link_registrar_proxyrack() {
    use axum::{Json, Router, http::StatusCode, routing::post};
    use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
    use cashpilot_desktop_fleet::LiveDeviceLinkRegistrar;
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    let mode = Arc::new(Mutex::new("added".to_owned()));
    let mode_add = Arc::clone(&mode);

    let router = Router::new()
        .route(
            "/api/device/add",
            post(move || {
                let m = mode_add.lock().unwrap().clone();
                async move {
                    match m.as_str() {
                        "added" => (StatusCode::OK, Json(json!({"status": "success"}))),
                        "permanent" => (StatusCode::FORBIDDEN, Json(json!({}))),
                        "try_again" => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"details": "Device not seen yet, please try again"})),
                        ),
                        _ => (
                            StatusCode::CONFLICT,
                            Json(json!({"details": "Device already added"})),
                        ),
                    }
                }
            }),
        )
        .route(
            "/api/device/status",
            post({
                let current = mode.clone();
                move || {
                    let failed = *current.lock().unwrap() == "permanent";
                    async move {
                        if failed {
                            return Json(json!({}));
                        }
                        Json(json!({
                            "status": "success",
                            "device": {"id": "pr-dev-01"}
                        }))
                    }
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base = format!("http://{addr}");

    let overrides = EndpointOverrides::new().with_base("proxyrack", &base);

    type DeviceStateLog = Arc<Mutex<Vec<(String, String, BTreeMap<String, String>, Option<bool>)>>>;
    let recorded_states: DeviceStateLog = Arc::new(Mutex::new(Vec::new()));
    let states_ref = Arc::clone(&recorded_states);

    let reg = LiveDeviceLinkRegistrar::new(HttpClient::default(), overrides)
        .with_unlinked_fn(Arc::new(|slug| {
            if slug == "proxyrack" {
                vec!["pr-dev-01".to_owned()]
            } else {
                Vec::new()
            }
        }))
        .with_state_update_fn(Arc::new(move |slug, id, login, linked| {
            states_ref.lock().unwrap().push((
                slug.to_owned(),
                id.to_owned(),
                login.clone(),
                linked,
            ));
        }));

    let creds = BTreeMap::from([
        (
            "PROXYRACK_API_KEY".to_owned(),
            "pr-marker-key-01".to_owned(),
        ),
        ("UUID".to_owned(), "pr-dev-01".to_owned()),
    ]);

    assert_eq!(reg.unlinked_devices("proxyrack"), vec!["pr-dev-01"]);

    // 1. Direct Added.
    *mode.lock().unwrap() = "added".to_owned();
    assert_eq!(
        reg.register_device("proxyrack", &creds, CancellationToken::new())
            .await,
        RegisterOutcome::Added
    );

    // 2. "try again" -> RetryLater.
    *mode.lock().unwrap() = "try_again".to_owned();
    assert_eq!(
        reg.register_device("proxyrack", &creds, CancellationToken::new())
            .await,
        RegisterOutcome::RetryLater
    );

    // 3. Already-added conflict -> falls back to `/api/device/status` and confirms Added.
    *mode.lock().unwrap() = "already_added".to_owned();
    assert_eq!(
        reg.register_device("proxyrack", &creds, CancellationToken::new())
            .await,
        RegisterOutcome::Added
    );

    *mode.lock().unwrap() = "permanent".into();
    let failed = reg
        .register_device("proxyrack", &creds, CancellationToken::new())
        .await;
    assert_ne!(failed, RegisterOutcome::RetryLater);
    assert_ne!(failed, RegisterOutcome::Added);

    assert!(
        recorded_states
            .lock()
            .unwrap()
            .iter()
            .any(|(s, id, login, linked)| s == "proxyrack"
                && id == "pr-dev-01"
                && *login == creds
                && *linked == Some(true))
    );
}

#[tokio::test]
async fn cancel_registration() {
    use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reg = cashpilot_desktop_fleet::LiveDeviceLinkRegistrar::new(
        HttpClient::default(),
        EndpointOverrides::new().with_base(
            "proxyrack",
            format!("http://{}", server.local_addr().unwrap()),
        ),
    );
    let creds = BTreeMap::from([
        ("API_KEY".into(), "mock-key".into()),
        ("UUID".into(), "mock-device".into()),
    ]);
    let stop = CancellationToken::new();
    let mut task = reg.register_device("proxyrack", &creds, stop.clone());
    let _socket = tokio::select! {v=server.accept()=>v.unwrap(),_=&mut task=>panic!()};
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap();
}
