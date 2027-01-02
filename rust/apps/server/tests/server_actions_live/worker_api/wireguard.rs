//! One WireGuard file is one tunnel: the VPN server keeps one peer for a key, so a second
//! tunnel with the same file takes the line from the first.

use super::*;

/// A WireGuard file with the private key `n`.
fn file(endpoint: &str, n: u8) -> String {
    let key = |n: u8| STANDARD.encode([n; 32]);
    format!(
        "[Interface]\nPrivateKey={}\nAddress=10.0.0.9/32\n[Peer]\nPublicKey={}\nEndpoint={endpoint}\nAllowedIPs=0.0.0.0/0",
        key(n),
        key(200)
    )
}

/// A WireGuard proxy `id`, and a worker that takes copies. `TestTunnel` is kept per proxy for the
/// whole process, so every test here has its own `id`.
fn vpn(env: &TestEnv, id: i64) {
    let config = file("example.org:51820", 1);
    let definition = json!({"name": "Home VPN", "kind": "wireguard", "host": "example.org",
        "port": 51820, "wg_config": config});
    let definition = env.store.fernet().encrypt_value(&definition.to_string());
    env.store.with_connection(|c| {
        c.execute("DELETE FROM proxied_copies", []).unwrap();
        c.execute(
            "INSERT OR REPLACE INTO proxies(id,definition_encrypted,state) VALUES(?,?,'{}')",
            rusqlite::params![id, definition.unwrap()],
        )
        .unwrap();
    });
    features(env, &["proxy_wireguard"]);
}

fn features(env: &TestEnv, extra: &[&str]) {
    let mut all = vec!["proxy_tunnel", "proxied_isolation", "route_at_deploy"];
    all.extend(extra);
    let info = json!({"docker_available": true, "features": all}).to_string();
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET system_info=?", [info])
            .unwrap()
    });
}

/// The only other copies behind the proxy: `(worker, service, runs alone)`.
fn copies(env: &TestEnv, id: i64, rows: &[(i64, &str, bool)]) {
    env.store.with_connection(|c| {
        c.execute("DELETE FROM proxied_copies", []).unwrap();
        for (worker, slug, alone) in rows {
            c.execute(
                "INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone) VALUES(?,?,?,?)",
                rusqlite::params![id, worker, slug, alone],
            )
            .unwrap();
        }
    });
}

/// How the service was deployed on the worker; a capability gives its copy a tunnel of its own.
fn deployed(env: &TestEnv, caps: &[&str]) {
    let mut spec = honey();
    spec["image"] = json!("demo:latest");
    spec["env"]["HONEYGAIN_DEVICE_NAME"] = json!("new-box");
    spec["cap_add"] = json!(caps);
    let spec = env.store.fernet().encrypt_value(&spec.to_string()).unwrap();
    env.store.with_connection(|c| {
        c.execute("UPDATE deployment_specs SET spec_encrypted=?", [spec])
            .unwrap()
    });
}

fn add() -> Value {
    json!({"slug": "honeygain", "worker_id": 1, "acknowledged": ["account_risk"]})
}

const SECOND: &str = "Honeygain cannot run through Home VPN: one WireGuard file is one tunnel";
const OLD: &str = "This worker is too old for a WireGuard VPN.";
const IN_USE: &str = "This VPN has copies, so a test would start a second tunnel";
const RUNNING: &str = "A test of this VPN is running.";

async fn refused_with(env: &TestEnv, path: &str, body: Value, says: &str) {
    let (status, answer) = call(env, Method::POST, path, body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    let text = answer["detail"].as_str().unwrap();
    assert!(text.starts_with(says), "expected {says:?}: {text}");
}

#[tokio::test]
async fn a_copy_that_needs_a_second_tunnel_is_refused() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    vpn(&env, 53);
    insert_worker(&env.store, "b2", "Other", "", "online", None, "[]");
    let none: &[&str] = &[];
    let raw: &[&str] = &["NET_RAW"];
    for (rows, caps, fits) in [
        (vec![], none, true),
        (vec![], raw, true),
        (vec![(1, "grass", false)], none, true),
        // Its own row is the copy that is replaced.
        (vec![(1, "honeygain", true)], raw, true),
        (vec![(2, "grass", false)], none, false),
        (vec![(2, "honeygain", false)], none, false),
        (vec![(1, "grass", false)], raw, false),
        (vec![(1, "grass", true)], none, false),
    ] {
        copies(&env, 53, &rows);
        deployed(&env, caps);
        seen.0.lock().unwrap().clear();
        if fits {
            let (status, answer) = call(&env, Method::POST, "/api/proxies/53/copies", add()).await;
            assert_eq!(status, StatusCode::OK, "{rows:?} {caps:?}: {answer}");
        } else {
            refused_with(&env, "/api/proxies/53/copies", add(), SECOND).await;
            seen.empty();
        }
    }
}

#[tokio::test]
async fn a_service_routed_through_the_vpn_needs_it_for_itself() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    vpn(&env, 54);
    let mut body = honey();
    body["route"] = json!(54);
    body["route_acknowledged"] = json!(["account_risk"]);
    copies(&env, 54, &[(1, "grass", false)]);
    refused_with(&env, "/api/deploy/honeygain?worker_id=1", body, SECOND).await;
    seen.empty();
}

#[tokio::test]
async fn a_worker_too_old_for_wireguard_is_not_asked() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    vpn(&env, 55);
    features(&env, &[]);
    let mut routed = honey();
    routed["route"] = json!(55);
    routed["route_acknowledged"] = json!(["account_risk"]);
    for (path, body) in [
        ("/api/proxies/55/test?worker_id=1", json!({})),
        ("/api/proxies/55/copies", add()),
        ("/api/deploy/honeygain?worker_id=1", routed),
    ] {
        refused_with(&env, path, body, OLD).await;
    }
    seen.empty();
}

#[tokio::test]
async fn a_test_never_runs_beside_a_copy_or_another_test() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    vpn(&env, 51);
    let test = "/api/proxies/51/test?worker_id=1";
    copies(&env, 51, &[(1, "grass", false)]);
    refused_with(&env, test, json!({}), IN_USE).await;
    seen.empty();
    copies(&env, 51, &[]);

    // The worker answers the first one after a second.
    set_worker_mode(&seen, WorkerMode::Timeout);
    let meanwhile = async {
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while seen.0.lock().unwrap().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        refused_with(&env, test, json!({}), RUNNING).await;
        refused_with(&env, "/api/proxies/51/copies", add(), RUNNING).await;
    };
    let (first, ()) = tokio::join!(call(&env, Method::POST, test, json!({})), meanwhile);
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(seen.0.lock().unwrap().len(), 1);

    // The worker answered, so its tunnel is gone: also when the answer is a refusal.
    for (mode, status) in [
        (WorkerMode::Busy, StatusCode::CONFLICT),
        (WorkerMode::Normal, StatusCode::OK),
    ] {
        set_worker_mode(&seen, mode);
        let (got, answer) = call(&env, Method::POST, test, json!({})).await;
        assert_eq!(got, status, "{answer}");
        assert!(!answer.to_string().contains(RUNNING), "{answer}");
    }
}

/// With no answer, the worker may still run the test's tunnel.
#[tokio::test]
async fn a_test_without_an_answer_holds_the_file_for_half_a_minute() {
    let (env, seen) = setup().await;
    vpn(&env, 52);
    let test = "/api/proxies/52/test?worker_id=1";
    set_worker_mode(&seen, WorkerMode::Worker5xx);
    let (status, _) = call(&env, Method::POST, test, json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    set_worker_mode(&seen, WorkerMode::Normal);
    let pass = async |seconds: u64| {
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(seconds)).await;
        tokio::time::resume();
    };
    refused_with(&env, test, json!({}), RUNNING).await;
    pass(25).await;
    refused_with(&env, test, json!({}), RUNNING).await;
    pass(6).await;
    // A task of its own lets the file go.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let (status, answer) = call(&env, Method::POST, test, json!({})).await;
            if status == StatusCode::OK {
                return;
            }
            assert!(answer.to_string().contains(RUNNING), "{answer}");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the file is still held");
}

/// The definition of a proxy as it is stored, with its secrets.
fn stored(env: &TestEnv, id: i64) -> Value {
    let text: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT definition_encrypted FROM proxies WHERE id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    });
    serde_json::from_str(&env.store.fernet().decrypt_value(&text).unwrap()).unwrap()
}

/// The page never gets the file back, so an edit that does not send one keeps the stored one.
#[tokio::test]
async fn an_edit_keeps_replaces_or_drops_the_wireguard_file() {
    let (env, seen) = setup().await;
    vpn(&env, 56);
    copies(&env, 56, &[(1, "grass", false)]);
    let path = "/api/proxies/56";
    let edit = async |body: Value| call(&env, Method::PATCH, path, body).await;
    let first = file("example.org:51820", 1);

    for body in [
        json!({"name": "VPN one"}),
        json!({"name": "VPN two", "kind": "wireguard", "wg_config": ""}),
        json!({"name": "VPN three", "host": "other.example.net", "port": 1}),
    ] {
        let (status, view) = edit(body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let now = stored(&env, 56);
        assert_eq!(now["name"], body["name"]);
        assert_eq!(now["wg_config"], json!(first), "{body}");
        assert_eq!(
            (&now["host"], &now["port"]),
            (&json!("example.org"), &json!(51820))
        );
    }

    // Without a file there is no VPN, and the refused edit changes nothing.
    copies(&env, 56, &[]);
    let before = stored(&env, 56);
    let (status, answer) = edit(json!({"clear_wg_config": true})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(stored(&env, 56), before);

    let second = file("203.0.113.9:443", 3);
    let (status, view) = edit(json!({"wg_config": second})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let now = stored(&env, 56);
    assert_eq!(now["wg_config"], json!(second));
    assert_eq!(
        (&now["host"], &now["port"]),
        (&json!("203.0.113.9"), &json!(443))
    );
    assert_eq!(view["wg"]["endpoint"], "203.0.113.9:443");

    let other = json!({"kind": "socks5", "host": "pr.example.net", "port": 1080});
    let (status, view) = edit(other).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["secrets"]["wg_config"], false);
    assert_eq!(view["wg"], Value::Null);
    let now = stored(&env, 56);
    assert_eq!(now["wg_config"], "");
    assert!(now["wg"].is_null(), "the old VPN is still described");
    seen.empty();
}

/// A SOCKS5 proxy has no use for a file it is sent, so the keys in it are not kept.
#[tokio::test]
async fn another_kind_of_proxy_does_not_keep_a_wireguard_file() {
    let (env, _) = setup().await;
    let body = json!({"name": "P", "kind": "socks5", "host": "pr.example.net", "port": 1080,
        "wg_config": file("example.org:51820", 1)});
    let (status, view) = call(&env, Method::POST, "/api/proxies", body).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(stored(&env, view["id"].as_i64().unwrap())["wg_config"], "");
}

/// MystNodes carries its traffic over UDP: a VPN passes it, a SOCKS5 proxy does not.
#[tokio::test]
async fn a_service_on_udp_runs_through_a_vpn_and_asks_for_the_no_inbound_tick() {
    let (env, _) = setup().await;
    vpn(&env, 57);
    let needs = "/api/proxies/57/copies/needs?slug=mysterium";
    let (status, answer) = call(&env, Method::GET, needs, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["refusal"], Value::Null, "{answer}");
    let asked = answer["needs"].to_string();
    assert!(asked.contains("no_inbound"), "{answer}");

    let plain = json!({"kind": "socks5", "host": "pr.example.net", "port": 1080});
    let (status, view) = call(&env, Method::PATCH, "/api/proxies/57", plain).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (_, answer) = call(&env, Method::GET, needs, Value::Null).await;
    let refusal = answer["refusal"].as_str().unwrap();
    assert!(refusal.contains("UDP"), "{refusal}");
}
