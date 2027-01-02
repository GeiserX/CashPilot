//! Which lines and proxies leave through one public address, and the rename mark of a copy that
//! was added while its service got a new device name.
use super::live_helpers::{call, count, honey};
use super::*;
use crate::common::record;
use axum::body::Bytes;

const EXIT: &str = "93.184.215.14";
const OTHER: &str = "93.184.215.99";

fn copy(slug: &str, proxy: i64, ip: Value, status: &str) -> Value {
    json!({"slug": slug, "proxy_id": proxy, "exit_ip": ip, "status": status})
}

/// Box `name` on its own public address, with what it runs there and its copies.
fn add_box(env: &TestEnv, name: &str, ip: Value, runs: &[&str], copies: Value) -> i64 {
    let containers: Vec<Value> = runs
        .iter()
        .map(|slug| json!({"slug": slug, "status": "running"}))
        .collect();
    let containers = json!(containers).to_string();
    let id = insert_worker(&env.store, name, name, "", "online", None, &containers);
    let info = json!({"egress_ip": ip, "features": ["proxy_tunnel"], "proxied": copies});
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET system_info=? WHERE id=?",
            rusqlite::params![info.to_string(), id],
        )
        .unwrap()
    });
    id
}

/// Proxy `id`, whose last check came out of `ip`.
fn add_proxy(env: &TestEnv, id: i64, ip: &str, rotating: bool) {
    let definition = json!({"name": format!("proxy {id}"), "kind": "http", "host": "example.org",
                            "port": 8080, "rotating": rotating});
    let definition = env
        .store
        .fernet()
        .encrypt_value(&definition.to_string())
        .unwrap();
    let state = json!({"last_exit_ip": ip, "last_test_exit_ip": ip}).to_string();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(id,definition_encrypted,state) VALUES(?,?,?)",
            rusqlite::params![id, definition, state],
        )
        .unwrap()
    });
}

async fn get(env: &TestEnv, path: &str) -> Value {
    let (status, body) = call(env, Method::GET, path, Value::Null).await;
    assert_eq!(status, 200, "{path}: {body}");
    body
}

fn names(list: &Value, key: &str) -> Vec<String> {
    let list = list.as_array().unwrap();
    let mut names: Vec<_> = list
        .iter()
        .map(|row| row[key].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn copies_group_by_the_exit_of_their_proxy_and_unknown_exits_never_match() {
    let env = setup_server();
    add_proxy(&env, 5, OTHER, true);
    add_box(
        &env,
        "w1",
        json!("203.0.113.200"),
        &[],
        json!([
            copy("honeygain", 2, json!(EXIT), "running"),
            // A private address is a failed detection.
            copy("earnfm", 3, json!("10.1.2.3"), "running"),
        ]),
    );
    add_box(
        &env,
        "w2",
        Value::Null,
        &[],
        json!([
            copy("honeygain", 2, json!(EXIT), "running"),
            copy("bitping", 4, Value::Null, "running"),
            copy("traffmonetizer", 5, json!(OTHER), "running"),
            copy("packetstream", 2, json!("1.1.1.1"), "exited"),
        ]),
    );
    let page = get(&env, "/api/proxies").await;
    let [known, rotating, unknown] = page["exits"].as_array().unwrap().as_slice() else {
        panic!("{}", page["exits"]);
    };
    assert_eq!(known["exit_ip"], EXIT);
    assert_eq!(known["shared"], true);
    assert_eq!(names(&known["members"], "worker_name"), ["w1", "w2"]);
    assert_eq!(rotating["rotating"], true);
    assert_eq!(names(&rotating["members"], "slug"), ["traffmonetizer"]);
    assert!(unknown["exit_ip"].is_null() && unknown["shared"] == false);
    assert_eq!(names(&unknown["members"], "slug"), ["bitping", "earnfm"]);
}

#[tokio::test]
async fn the_page_names_the_lines_behind_an_exit_and_a_service_that_leaves_it_twice() {
    let env = setup_server();
    add_proxy(&env, 2, EXIT, false);
    add_proxy(&env, 3, OTHER, false);
    add_proxy(&env, 5, EXIT, true);
    // Two boxes on one line, and the proxy comes out there too.
    let w1 = add_box(&env, "w1", json!(EXIT), &["honeygain"], json!([]));
    let copies = json!([
        copy("honeygain", 2, json!(EXIT), "running"),
        copy("earnfm", 2, json!(EXIT), "running"),
    ]);
    let w2 = add_box(&env, "w2", json!("93.184.215.1"), &[], copies);
    let w3 = add_box(&env, "w3", json!(EXIT), &[], json!([]));
    let w4 = add_box(&env, "w4", json!("192.168.1.5"), &[], json!([]));

    let page = get(&env, "/api/proxies").await;
    let [group] = page["exits"].as_array().unwrap().as_slice() else {
        panic!("{}", page["exits"]);
    };
    assert_eq!(names(&group["lines"], "worker_name"), ["w1", "w3"]);
    assert_eq!(
        group["clashes"],
        json!([{"slug": "honeygain", "sources": [
            {"worker_id": w1, "worker_name": "w1", "proxy_id": null},
            {"worker_id": w2, "worker_name": "w2", "proxy_id": 2}
        ]}])
    );
    let [fixed, elsewhere, rotating] = page["proxies"].as_array().unwrap().as_slice() else {
        panic!("{}", page["proxies"]);
    };
    assert_eq!(names(&fixed["same_as_lines"], "worker_name"), ["w1", "w3"]);
    assert_eq!(elsewhere["same_as_lines"], json!([]));
    assert_eq!(rotating["same_as_lines"], json!([]), "its exit changes");
    assert_eq!(
        page["box_ips"],
        json!({w1.to_string(): EXIT, w2.to_string(): "93.184.215.1",
               w3.to_string(): EXIT, w4.to_string(): null})
    );
}

#[tokio::test]
async fn adding_a_copy_warns_where_the_service_already_leaves_by_that_exit() {
    let env = setup_server();
    add_proxy(&env, 1, EXIT, false);
    add_proxy(&env, 2, EXIT, true);
    add_proxy(&env, 3, "192.168.1.5", false);
    let w1 = add_box(&env, "w1", json!(EXIT), &["honeygain"], json!([]));
    let copies = json!([
        copy("honeygain", 1, json!(EXIT), "running"),
        copy("honeygain", 3, json!("192.168.1.5"), "running"),
        copy("honeygain", 4, json!(EXIT), "exited"),
    ]);
    let w2 = add_box(&env, "w2", json!("93.184.215.1"), &[], copies);
    add_box(&env, "w3", Value::Null, &["honeygain"], json!([]));

    let needs = |proxy: i64, slug: &str, worker: i64| {
        format!("/api/proxies/{proxy}/copies/needs?slug={slug}&worker_id={worker}")
    };
    let line = json!({"worker_id": w1, "worker_name": "w1", "proxy_id": null});
    let through = json!({"worker_id": w2, "worker_name": "w2", "proxy_id": 1});
    for (proxy, slug, worker, expected) in [
        (1, "honeygain", w1, json!([line, through])),
        // The copy that is deployed again is not its own neighbour.
        (1, "honeygain", w2, json!([line])),
        (1, "earnfm", w1, json!([])),
        (2, "honeygain", w1, json!([])),
        (3, "honeygain", w1, json!([])),
    ] {
        let answer = get(&env, &needs(proxy, slug, worker)).await;
        assert_eq!(
            answer["same_exit"], expected,
            "{slug} through {proxy} on {worker}"
        );
    }
}

/// A rename that lands while the worker starts the copy finds no finished copy to rename. The
/// copy runs under the old name, so it must stay marked.
#[tokio::test]
async fn a_copy_added_from_an_outdated_record_is_marked_for_the_rename() {
    for renamed in [false, true] {
        let env = Arc::new(setup_server());
        let spec = |name: &str| {
            let mut vars = honey()["env"].clone();
            vars["HONEYGAIN_DEVICE_NAME"] = json!(name);
            json!({"image": "honeygain/honeygain", "env": vars})
        };
        let meanwhile = env.clone();
        let newer = spec("new-name");
        let app = Router::new().fallback(move |method: Method, _: Bytes| {
            let (env, newer) = (meanwhile.clone(), newer.clone());
            async move {
                if method == Method::POST && renamed {
                    record(&env, 1, "honeygain", newer);
                }
                Json(json!({"expected_container": "none", "container_id": "c1", "exit": {}}))
            }
        });
        let listener = TcpListener::bind((live_helpers::local_ip(), 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let key = runtime_secret("wk", 88);
        let id = insert_worker(&env.store, "box", "box", &url, "online", Some(&key), "[]");
        env.store.with_connection(|c| {
            c.execute(
                "UPDATE workers SET system_info=? WHERE id=?",
                rusqlite::params![r#"{"features":["proxy_tunnel","proxied_isolation"]}"#, id],
            )
            .unwrap()
        });
        add_proxy(&env, 1, EXIT, false);
        record(&env, id, "honeygain", spec("old-name"));

        let body = json!({"worker_id": id, "slug": "honeygain", "acknowledged": ["account_risk"]});
        let (status, answer) = call(&env, Method::POST, "/api/proxies/1/copies", body).await;
        assert_eq!(status, 200, "{answer}");
        let marked = count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE rename_pending=1",
        );
        assert_eq!(marked, i64::from(renamed), "renamed: {renamed}");
    }
}
