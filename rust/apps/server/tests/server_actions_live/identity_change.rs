//! Changing a device id from the list: which rows can be changed, what reaches the worker,
//! and what becomes of the service's copies through a proxy.

use super::live_helpers::{approval, call};
use super::scripted_box::{CONTAINER, Row, ScriptedBox, row, scripted_box};
use super::*;
use cashpilot_server_jobs::identity_proof::derive_copy_env;
use std::collections::BTreeMap;

const NAME: &str = "HONEYGAIN_DEVICE_NAME";
const RACK_SEND: &str = "/api/containers/proxyrack/deploy-checked";

fn uuid(c: char) -> String {
    c.to_string().repeat(64)
}

async fn change(bx: &ScriptedBox, id: i64, body: Value) -> (u16, Value) {
    bx.post(&format!("/api/identities/{id}/change"), body).await
}

fn saved_env(bx: &ScriptedBox, slug: &str) -> Value {
    let blob: String = bx.env.store.with_connection(|c| {
        let sql = "SELECT spec_encrypted FROM deployment_specs WHERE slug=? AND worker_id=1";
        c.query_row(sql, [slug], |r| r.get(0)).unwrap()
    });
    let plain = bx.env.store.fernet().decrypt_value(&blob).unwrap();
    serde_json::from_str::<Value>(&plain).unwrap()["env"].clone()
}

/// ProxyRack runs on box one with this id. Returns the row of the id.
fn rack(bx: &ScriptedBox, id: &str, name: &str) -> i64 {
    let spec = json!({"image": "proxyrack/pop", "env": {"UUID": id, "DEVICE_NAME": name}});
    common::record(&bx.env, 1, "proxyrack", spec);
    bx.identity("proxyrack", 1, "1", "DEVICE_NAME", name);
    bx.identity("proxyrack", 1, "1", "UUID", id)
}

/// Honeygain runs on box one under this name, as a deploy with `command` left it.
fn honeygain(bx: &ScriptedBox, name: &str, command: &str) -> i64 {
    let env = json!({"HONEYGAIN_EMAIL": "a@b.invalid", "HONEYGAIN_PASSWORD": "pw", NAME: name});
    let spec = json!({"image": "honeygain/honeygain", "env": env, "command": command});
    common::record(&bx.env, 1, "honeygain", spec);
    bx.identity("honeygain", 1, "1", NAME, name)
}

fn honeygain_command(name: &str) -> String {
    format!("-tou-accept -email a@b.invalid -pass pw -device {name}")
}

#[tokio::test]
async fn only_the_id_a_deploy_set_for_the_first_copy_can_be_changed() {
    let bx = scripted_box().await;
    let first = rack(&bx, &uuid('a'), "rack");
    let add = |copy: &str, kind: &str, c: char, source: &str, status: &str| {
        bx.identity_as("proxyrack", 1, copy, kind, "UUID", &uuid(c), source, status)
    };
    let others = [
        ("retired", add("1", "env", 'c', "deploy", "retired")),
        (
            "copy through a proxy",
            add("p4", "env", 'd', "deploy", "active"),
        ),
        ("second copy", add("2", "env", 'e', "deploy", "active")),
        ("from the node", add("1", "node", 'f', "node", "active")),
        ("typed in", add("1", "manual", '1', "manual", "manual")),
    ];
    let (_, list) = call(&bx.env, Method::GET, "/api/identities", Value::Null).await;
    let offered: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["changeable"] == true && r["key"] == "UUID")
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(offered, [first]);
    let before = bx.ledger("proxyrack");
    for (which, id) in others {
        let (status, answer) = change(&bx, id, json!({"value": uuid('b')})).await;
        assert_eq!(status, 409, "{which}: {answer}");
        let why = answer["detail"].as_str().unwrap();
        assert!(why.starts_with("Only an id that a deploy set"), "{why}");
    }
    assert!(bx.taken().is_empty(), "the worker was asked");
    assert_eq!(bx.ledger("proxyrack"), before);
}

#[tokio::test]
async fn a_service_the_catalogue_no_longer_deploys_keeps_its_id() {
    for (slug, key, old, new) in [
        ("speedshare", "SPEEDSHARE_UUID", uuid('a'), uuid('b')),
        (
            "iproyal",
            "IPROYALPAWNS_DEVICE_NAME",
            "attic".into(),
            "cellar".into(),
        ),
    ] {
        let bx = scripted_box().await;
        let spec = json!({"image": "gone/image", "env": {key: old}});
        common::record(&bx.env, 1, slug, spec);
        let id = bx.identity(slug, 1, "1", key, &old);
        let (_, list) = call(&bx.env, Method::GET, "/api/identities", Value::Null).await;
        assert_eq!(list[0]["changeable"], false, "{slug}");
        let (status, answer) = change(&bx, id, json!({"value": new})).await;
        assert_eq!(status, 409, "{slug}: {answer}");
        assert!(bx.taken().is_empty(), "{slug}: the worker was asked");
        assert_eq!(bx.ledger(slug), [row("1", key, &old, "active", 1)]);
        assert_eq!(saved_env(&bx, slug)[key], old, "{slug}");
    }
}

/// A redeploy keeps the name every box shared before 2.x; never over a name the owner typed.
#[tokio::test]
async fn a_typed_device_name_wins_over_the_old_shared_one() {
    let bx = scripted_box().await;
    let shared = "cashpilot-cashpilot";
    let id = honeygain(&bx, shared, &honeygain_command(shared));
    let (status, answer) = change(&bx, id, json!({"value": "living-room"})).await;
    assert_eq!(status, 200, "{answer}");
    let calls = bx.taken();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].body["env"][NAME], "living-room");
    assert_eq!(
        calls[0].body["command"],
        honeygain_command("living-room").as_str()
    );
    assert_eq!(saved_env(&bx, "honeygain")[NAME], "living-room");
    let active: Vec<Row> = bx.ledger("honeygain");
    assert!(active.contains(&row("1", NAME, "living-room", "active", 1)));
    assert!(active.contains(&row("1", NAME, shared, "retired", 1)));
}

#[tokio::test]
async fn a_new_name_leaves_the_device_id_alone_even_when_both_were_the_same() {
    let bx = scripted_box().await;
    rack(&bx, &uuid('a'), &uuid('a'));
    let name: i64 = bx.env.store.with_connection(|c| {
        let sql = "SELECT id FROM device_identities WHERE name='DEVICE_NAME'";
        c.query_row(sql, [], |r| r.get(0)).unwrap()
    });
    let (status, answer) = change(&bx, name, json!({"value": "living-room"})).await;
    assert_eq!(status, 200, "{answer}");
    let calls = bx.taken();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].body["env"]["DEVICE_NAME"], "living-room");
    assert_eq!(calls[0].body["env"]["UUID"], uuid('a'));
    let kept = row("1", "UUID", &uuid('a'), "active", 1);
    assert!(bx.ledger("proxyrack").contains(&kept));
}

/// The id a copy through proxy `pid` gets from the box's own id.
fn derived(id: &str, pid: i64) -> String {
    let cat = cashpilot_catalog::Catalog::load_entries(
        cashpilot_bundled_assets::service_entries().map(|(p, b)| (std::path::PathBuf::from(p), b)),
        cashpilot_bundled_assets::ratings_yml(),
    )
    .unwrap();
    let docker = cat.get("proxyrack").unwrap().data()["docker"].clone();
    let env = BTreeMap::from([("UUID".to_owned(), id.to_owned())]);
    derive_copy_env(&env, &docker, &format!("p{pid}")).unwrap()["UUID"].clone()
}

/// A copy of ProxyRack through each proxy, with the state its box reports for it.
fn with_copies(bx: &ScriptedBox, id: &str, states: &[&str]) {
    let mut reported = Vec::new();
    for (pid, state) in (1i64..).zip(states) {
        let def = json!({"name": format!("Proxy {pid}"), "cap_gb": 1.0, "kind": "http",
            "host": "example.org", "port": 8080, "password": runtime_pw()});
        let def = bx.env.store.fernet().encrypt_value(&def.to_string());
        bx.env.store.with_connection(|c| {
            let sql = "INSERT INTO proxies(id,definition_encrypted,state) VALUES(?,?,'{}')";
            c.execute(sql, rusqlite::params![pid, def.unwrap()])
                .unwrap();
            let sql = "INSERT INTO proxied_copies(proxy_id,worker_id,slug,acknowledged) \
                 VALUES(?,1,'proxyrack','[\"account_risk\"]')";
            c.execute(sql, [pid]).unwrap();
        });
        bx.identity(
            "proxyrack",
            1,
            &format!("p{pid}"),
            "UUID",
            &derived(id, pid),
        );
        reported
            .push(json!({"slug": "proxyrack", "proxy_id": pid, "held": false, "status": state}));
    }
    let features = ["instances", "proxy_tunnel", "proxied_if_running"];
    let info = json!({"docker_available": true, "features": features, "proxied": reported});
    bx.env.store.with_connection(|c| {
        let sql = "UPDATE workers SET system_info=? WHERE id=1";
        c.execute(sql, [info.to_string()]).unwrap()
    });
}

fn pending(bx: &ScriptedBox) -> Vec<bool> {
    bx.env.store.with_connection(|c| {
        let sql = "SELECT COALESCE(rename_pending,0) FROM proxied_copies ORDER BY proxy_id";
        let mut stmt = c.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    })
}

fn notes(answer: &Value) -> Vec<String> {
    let notes = answer["kept_from_previous_deployment"].as_array();
    let notes = notes.into_iter().flatten();
    notes.map(|n| n.as_str().unwrap().to_owned()).collect()
}

#[tokio::test]
async fn a_running_copy_follows_the_new_id_and_a_stopped_one_is_marked() {
    let bx = scripted_box().await;
    let id = rack(&bx, &uuid('a'), "rack");
    with_copies(&bx, &uuid('a'), &["running", "exited"]);
    let body = json!({"value": uuid('b'), "expected_containers": {"p1": "a".repeat(64)}});
    let (status, answer) = change(&bx, id, body).await;
    assert_eq!(status, 200, "{answer}");

    let calls = bx.taken();
    let paths: Vec<_> = calls.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, [RACK_SEND, "/api/proxied/proxyrack/1/deploy"]);
    assert_eq!(calls[0].body["env"]["UUID"], uuid('b'));
    let fresh = derived(&uuid('b'), 1);
    assert_eq!(calls[1].body["earner"]["env"]["UUID"], fresh);
    let rows = bx.ledger("proxyrack");
    assert!(rows.contains(&row("1", "UUID", &uuid('b'), "active", 1)));
    assert!(rows.contains(&row("p1", "UUID", &fresh, "active", 1)));
    let old = derived(&uuid('a'), 2);
    assert!(rows.contains(&row("p2", "UUID", &old, "active", 1)));
    assert_eq!(pending(&bx), [false, true]);
    let notes = notes(&answer);
    assert!(!notes.iter().any(|n| n.contains("p1")), "{notes:?}");
    assert!(
        notes.contains(
            &"proxied copy p2: stopped, so it keeps its old device name or id; \
              add it again to change it"
                .to_owned()
        ),
        "{notes:?}"
    );
}

#[tokio::test]
async fn a_copy_whose_new_id_another_box_runs_keeps_its_old_one() {
    let bx = scripted_box().await;
    bx.second_box();
    let id = rack(&bx, &uuid('a'), "rack");
    with_copies(&bx, &uuid('a'), &["running"]);
    bx.identity("proxyrack", 2, "1", "UUID", &derived(&uuid('b'), 1));
    let body = json!({"value": uuid('b'), "expected_containers": {"p1": "a".repeat(64)}});
    let (status, answer) = change(&bx, id, body).await;
    assert_eq!(status, 200, "{answer}");
    let calls = bx.taken();
    assert_eq!(calls.len(), 1, "the copy was rebuilt");
    assert_eq!(calls[0].path, RACK_SEND);
    let old = row("p1", "UUID", &derived(&uuid('a'), 1), "active", 1);
    assert!(bx.ledger("proxyrack").contains(&old));
    assert_eq!(pending(&bx), [true]);
    let notes = notes(&answer);
    assert!(
        notes.contains(
            &"proxied copy p1: keeps its old device name or id \
              (its new device id already runs on Box two)"
                .to_owned()
        ),
        "{notes:?}"
    );
}

/// The new id already runs by then, so this is a note and never an error.
#[tokio::test]
async fn copies_that_cannot_be_looked_up_are_a_note_on_a_finished_change() {
    let bx = scripted_box().await;
    let id = rack(&bx, &uuid('a'), "rack");
    with_copies(&bx, &uuid('a'), &["running"]);
    bx.sql(
        "CREATE TRIGGER deny BEFORE UPDATE OF rename_pending ON proxied_copies \
         BEGIN SELECT RAISE(ABORT,'disk full');END;",
    );
    let (status, answer) = change(&bx, id, json!({"value": uuid('b')})).await;
    assert_eq!(status, 200, "{answer}");
    let now = row("1", "UUID", &uuid('b'), "active", 1);
    assert!(bx.ledger("proxyrack").contains(&now));
    let notes = notes(&answer);
    assert!(
        notes.contains(
            &"proxied copies on this box: could not be looked up, so some may keep \
              their old device name or id"
                .to_owned()
        ),
        "{notes:?}"
    );
}

fn route_locked() -> Value {
    json!({"detail": {"error": "route_locked", "message": "routed"}})
}

/// Box one reports ProxyRack routed through each of these proxies. The server has no record
/// of any of them.
fn reports_routes(bx: &ScriptedBox, proxies: &[i64]) {
    let copies: Vec<Value> = proxies
        .iter()
        .map(|pid| json!({"slug": "proxyrack", "proxy_id": pid, "routed": true}))
        .collect();
    let info = json!({"docker_available": true, "proxied": copies});
    bx.env.store.with_connection(|c| {
        let sql = "UPDATE workers SET system_info=? WHERE id=1";
        c.execute(sql, [info.to_string()]).unwrap()
    });
}

fn sent(calls: &[super::scripted_box::Call]) -> Vec<(&str, &str)> {
    calls
        .iter()
        .map(|c| (c.method.as_str(), c.path.as_str()))
        .collect()
}

/// The container and the time of ProxyRack's record, which a failed deploy leaves alone.
fn record_row(bx: &ScriptedBox) -> (String, String, String) {
    bx.env.store.with_connection(|c| {
        let sql = "SELECT container_id,deployed_at,spec_encrypted FROM deployments \
             WHERE slug='proxyrack'";
        c.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
    })
}

/// The server lost its record of the route, and the worker still holds the service to it.
#[tokio::test]
async fn a_route_only_the_worker_knows_asks_for_the_password_and_then_goes_through() {
    for (reported, removed) in [
        (&[][..], &[][..]),
        (&[7], &["/api/proxied/proxyrack/7"]),
        // Every copy runs the same device id, so all of them go first.
        (
            &[9, 7, 9],
            &["/api/proxied/proxyrack/7", "/api/proxied/proxyrack/9"],
        ),
    ] {
        let bx = scripted_box().await;
        let id = rack(&bx, &uuid('a'), "rack");
        reports_routes(&bx, reported);
        let before = bx.ledger("proxyrack");

        bx.answer(403, route_locked());
        let (status, answer) = change(&bx, id, json!({"value": uuid('b')})).await;
        assert_eq!(status, 403, "{answer}");
        assert_eq!(answer["detail"]["error"], "step_up_required", "{answer}");
        let message = answer["detail"]["message"].as_str().unwrap();
        assert!(
            message.contains("runs through a proxy on Box one"),
            "{message}"
        );
        assert_eq!(bx.taken().len(), 1, "nothing more before the password");
        assert_eq!(bx.ledger("proxyrack"), before);

        bx.answer(403, route_locked());
        let body = json!({"value": uuid('b'), "step_up_password": runtime_pw()});
        let (status, answer) = change(&bx, id, body).await;
        assert_eq!(status, 200, "{answer}");
        let calls = bx.taken();
        let mut want = vec![("POST", RACK_SEND)];
        want.extend(removed.iter().map(|path| ("DELETE", *path)));
        want.push(("POST", RACK_SEND));
        assert_eq!(sent(&calls), want);
        assert!(calls[0].body.get("route_approval").is_none());
        let last = &calls.last().unwrap().body;
        assert_eq!(last["env"]["UUID"], uuid('b'));
        let claims = approval(last["route_approval"].as_str().unwrap());
        assert_eq!(claims["a"], "leave-route");
        assert_eq!(claims["t"], "proxyrack");
        let now = row("1", "UUID", &uuid('b'), "active", 1);
        assert!(bx.ledger("proxyrack").contains(&now));
    }
}

/// The copies through the proxies are gone by then, so the answer says so.
#[tokio::test]
async fn a_deploy_refused_after_its_lost_routes_went_names_them_and_changes_no_record() {
    let bx = scripted_box().await;
    let id = rack(&bx, &uuid('a'), "rack");
    bx.sql("UPDATE deployments SET deployed_at='2026-01-02 03:04:05'");
    reports_routes(&bx, &[9, 7]);
    let (ledger, record) = (bx.ledger("proxyrack"), record_row(&bx));

    bx.answer(403, route_locked());
    bx.answer(200, json!({"status": "removed"}));
    bx.answer(200, json!({"status": "removed"}));
    bx.answer(
        409,
        json!({"detail": {"error": "deploy_target_changed", "message": "changed",
            "current_container": CONTAINER}}),
    );
    let body = json!({"value": uuid('b'), "step_up_password": runtime_pw()});
    let (status, answer) = change(&bx, id, body).await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(bx.taken().len(), 4);
    let detail = &answer["detail"];
    assert_eq!(detail["error"], "deploy_target_changed", "{answer}");
    assert_eq!(detail["route_left"], json!([7, 9]), "{answer}");
    let message = detail["message"].as_str().unwrap();
    assert!(message.contains("The container changed"), "{message}");
    assert!(
        message.contains("Its copy through proxy 7, proxy 9 had already been removed"),
        "{message}"
    );
    assert_eq!(bx.ledger("proxyrack"), ledger, "the new id is free again");
    assert_eq!(record_row(&bx), record);
}

/// The box takes the first copy away and refuses the second one.
#[tokio::test]
async fn a_second_lost_route_that_stays_still_names_the_first_one() {
    let bx = scripted_box().await;
    let id = rack(&bx, &uuid('a'), "rack");
    reports_routes(&bx, &[9, 7]);
    let ledger = bx.ledger("proxyrack");

    bx.answer(403, route_locked());
    bx.answer(200, json!({"status": "removed"}));
    bx.answer(409, json!({"detail": "busy"}));
    let body = json!({"value": uuid('b'), "step_up_password": runtime_pw()});
    let (status, answer) = change(&bx, id, body).await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(bx.taken().len(), 3, "nothing is deployed");
    let message = answer["detail"].as_str().unwrap();
    assert!(
        message.contains("Its copy through proxy 7 had already been removed"),
        "{message}"
    );
    assert_eq!(bx.ledger("proxyrack"), ledger);
}

/// The box took the last copy away too, and the server could not write that down.
#[tokio::test]
async fn a_removed_copy_the_server_could_not_write_down_is_named_too() {
    let bx = scripted_box().await;
    let id = rack(&bx, &uuid('a'), "rack");
    reports_routes(&bx, &[9, 7]);
    let ledger = bx.ledger("proxyrack");
    bx.sql(
        "CREATE TRIGGER deny BEFORE UPDATE OF system_info ON workers \
         WHEN NEW.system_info NOT LIKE '%\"proxy_id\":9%' \
         BEGIN SELECT RAISE(ABORT,'disk full');END;",
    );

    bx.answer(403, route_locked());
    bx.answer(200, json!({"status": "removed"}));
    bx.answer(200, json!({"status": "removed"}));
    let body = json!({"value": uuid('b'), "step_up_password": runtime_pw()});
    let (status, answer) = change(&bx, id, body).await;
    assert_eq!(status, 500, "{answer}");
    assert_eq!(bx.taken().len(), 3, "nothing is deployed");
    let message = answer["detail"].as_str().unwrap();
    assert!(
        message.contains("Its copy through proxy 7, proxy 9 had already been removed"),
        "{message}"
    );
    assert_eq!(bx.ledger("proxyrack"), ledger);
}

/// The copy is gone, and the service's record cannot be saved without its route.
#[tokio::test]
async fn a_record_that_cannot_lose_its_route_says_the_copy_is_gone() {
    let bx = scripted_box().await;
    let env = json!({"UUID": uuid('a'), "DEVICE_NAME": "rack"});
    let route = json!({"proxy_id": 7});
    let spec = json!({"image": "proxyrack/pop", "env": env, "route": route});
    common::record(&bx.env, 1, "proxyrack", spec);
    bx.sql(
        "CREATE TRIGGER deny BEFORE INSERT ON deployments \
         BEGIN SELECT RAISE(ABORT,'disk full');END;",
    );
    let body = json!({"env": env, "route": 0, "step_up_password": runtime_pw()});
    let (status, answer) = bx.post("/api/deploy/proxyrack?worker_id=1", body).await;
    assert_eq!(status, 500, "{answer}");
    assert_eq!(
        sent(&bx.taken()),
        [("DELETE", "/api/proxied/proxyrack/7")],
        "nothing is deployed"
    );
    let message = answer["detail"].as_str().unwrap();
    assert!(
        message.contains("Its copy through proxy 7 had already been removed"),
        "{message}"
    );
}

/// The server has the route on record, so the copy goes before the new id is written down.
#[tokio::test]
async fn an_id_that_cannot_be_saved_after_the_route_went_says_the_copy_is_gone() {
    let bx = scripted_box().await;
    let env = json!({"UUID": uuid('a'), "DEVICE_NAME": "rack"});
    let route = json!({"proxy_id": 7});
    let spec = json!({"image": "proxyrack/pop", "env": env, "route": route});
    common::record(&bx.env, 1, "proxyrack", spec);
    bx.sql(
        "CREATE TRIGGER deny BEFORE INSERT ON device_identities \
         BEGIN SELECT RAISE(ABORT,'disk full');END;",
    );
    let body = json!({"env": env, "route": 0, "step_up_password": runtime_pw()});
    let (status, answer) = bx.post("/api/deploy/proxyrack?worker_id=1", body).await;
    assert_eq!(status, 503, "{answer}");
    assert_eq!(
        sent(&bx.taken()),
        [("DELETE", "/api/proxied/proxyrack/7")],
        "nothing is deployed"
    );
    let message = answer["detail"].as_str().unwrap();
    assert!(message.contains("could not be recorded"), "{message}");
    assert!(
        message.contains("Its copy through proxy 7 had already been removed"),
        "{message}"
    );
}

/// Only a proxy that is not there counts as unknown. After any other error the server cannot
/// hide the proxy's login in the worker's answer, so it asks the worker for nothing.
#[tokio::test]
async fn a_lost_route_whose_proxy_cannot_be_read_stops_the_deploy() {
    let bx = scripted_box().await;
    let id = rack(&bx, &uuid('a'), "rack");
    reports_routes(&bx, &[7]);
    bx.sql("INSERT INTO proxies(id,definition_encrypted,state) VALUES(7,'x',x'00')");
    let ledger = bx.ledger("proxyrack");

    bx.answer(403, route_locked());
    let body = json!({"value": uuid('b'), "step_up_password": runtime_pw()});
    let (status, answer) = change(&bx, id, body).await;
    assert_eq!(status, 500, "{answer}");
    assert_eq!(sent(&bx.taken()), [("POST", RACK_SEND)]);
    assert_eq!(bx.ledger("proxyrack"), ledger);
}

/// Honeygain takes its name on the command line, so the command always differs afterwards.
#[tokio::test]
async fn only_a_command_the_catalogue_no_longer_writes_gets_the_command_note() {
    for (command, noted) in [
        (honeygain_command("attic"), false),
        ("-email a@b.invalid -pass pw -device attic".to_owned(), true),
    ] {
        let bx = scripted_box().await;
        let id = honeygain(&bx, "attic", &command);
        let (status, answer) = change(&bx, id, json!({"value": "cellar"})).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(
            bx.taken()[0].body["command"],
            honeygain_command("cellar").as_str()
        );
        let notes = notes(&answer);
        let about = notes.iter().filter(|n| n.starts_with("command:")).count();
        assert_eq!(about, usize::from(noted), "{notes:?}");
    }
}
