//! Runtime selection for a worker that accepts deploys. A proxy earner uses
//! Docker's default and must refuse an effective gVisor selection.
use super::*;

fn key(w: &WorkerRecord) -> String {
    let id = if w.client_id.is_empty() {
        w.id.to_string()
    } else {
        w.client_id.clone()
    };
    format!("worker_{id}_runtime_choice")
}
fn pinned(svc: &Value, slug: &str, info: &Value, network: &str, choice: &str) -> bool {
    let required = text(&svc["docker"]["runtime"]).trim();
    if !required.is_empty() && required.starts_with("runsc") != (choice == "gvisor") {
        return true;
    }
    let pins = &info["layers"]["pins"];
    matches!(network, "" | "bridge" | "default")
        && (pins["overrides"].get(slug).is_some() || !text(&pins["default"]).is_empty())
}

fn unavailable(w: &WorkerRecord, svc: &Value, lang: &str) -> Option<String> {
    let info = &w.system_info;
    let report = &info["layers"];
    let os = text(&info["os"]).to_lowercase();
    let unavailable = |k| Some(tr(lang, k, Value::Null));
    if os.contains("unraid") {
        return unavailable("layers.why.unraid");
    }
    if !os.is_empty() && !os.starts_with("linux") {
        return unavailable("layers.why.not_linux");
    }
    if !report.is_object() || !w.features().iter().any(|s| s == "runtime_choice") {
        return unavailable("layers.why.old_worker");
    }
    if report["runtimes"].is_null() {
        return unavailable("layers.why.no_docker");
    }
    let allowed = report["proxy_runtimes"].as_array();
    let ready = |raw: bool| {
        rows(&report["runtimes"]).iter().any(|r| {
            r["gvisor"] == true
                && r["hostnet"] == true
                && (!raw || r["net_raw"] == true)
                && allowed.is_none_or(|a| a.contains(&r["name"]))
        })
    };
    if !ready(false) {
        return unavailable("layers.why.install_first");
    }
    if caps_of(&svc["docker"]).iter().any(|s| s == "NET_RAW") && !ready(true) {
        return Some(tr(
            lang,
            "layers.why.net_raw_missing",
            json!({"service":svc["name"]}),
        ));
    }
    None
}
pub(super) fn choice(
    store: &ServerStore,
    w: &WorkerRecord,
    slug: &str,
    svc: &Value,
    routed: bool,
    network: &str,
    lang: &str,
) -> Result<Option<String>, ApiError> {
    if w.is_desktop() || w.is_android() {
        return Ok(None);
    }
    let config = store
        .get_config(&key(w))
        .map_err(internal)?
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or_default();
    let own = config["earners"]
        .get(slug)
        .filter(|v| v.is_null() || matches!(v.as_str(), Some("runc" | "gvisor")));
    let default = own.is_none();
    let choice = text(own.unwrap_or(&config["default"]));
    if !matches!(choice, "runc" | "gvisor") || pinned(svc, slug, &w.system_info, network, choice) {
        return Ok(None);
    }
    let worker = if w.name.is_empty() {
        format!("#{}", w.id)
    } else {
        w.name.clone()
    };
    if routed {
        if choice == "gvisor" && !default {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                tr(lang, "api.runtime_choice_routed", json!({"worker":worker})),
            ));
        }
        return Ok(None);
    }
    let why = unavailable(w, svc, lang);
    if default
        && choice == "runc"
        && why.is_some()
        && why != Some(tr(lang, "layers.why.install_first", Value::Null))
    {
        return Ok(None);
    }
    if !w.features().iter().any(|v| v == "runtime_choice") {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(
                lang,
                "api.runtime_choice_worker_too_old",
                json!({"runtime":choice,"worker":worker}),
            ),
        ));
    }
    if choice == "gvisor"
        && let Some(why) = why
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(
                lang,
                "api.runtime_choice_cannot",
                json!({"worker":worker,"why":why}),
            ),
        ));
    }
    Ok(Some(choice.to_owned()))
}
pub(super) fn remember(store: &ServerStore, w: &WorkerRecord, slug: &str, choice: Option<&str>) {
    if w.is_desktop() || w.is_android() {
        return;
    }
    let key = key(w);
    // The card's route reads and saves the whole record under this lock.
    let _guard = crate::activity_layers_routes::CHOICE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let result = store.with_connection_mut(|c| -> rusqlite::Result<()> {
        use rusqlite::OptionalExtension;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let raw = tx
            .query_row("SELECT value FROM config WHERE key=?", [&key], |r| {
                r.get::<_, String>(0)
            })
            .optional()?;
        let mut cfg = raw
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        if !cfg["earners"].is_object() {
            cfg["earners"] = json!({})
        }
        if cfg["earners"].get(slug).is_none() {
            cfg["earners"][slug] = json!(choice);
            let saved = json!({"default":cfg["default"],"earners":cfg["earners"]});
            store
                .set_config_with_scope_in(&tx, &key, &saved.to_string(), false)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
        }
        tx.commit()
    });
    if result.is_err() {
        eprintln!("Could not record runtime choice for {slug} on {}", w.id)
    }
}

pub(super) fn apply_for_spec(
    store: &ServerStore,
    worker: Option<&WorkerRecord>,
    slug: &str,
    svc: &Value,
    spec: &mut Value,
    locale: &str,
) -> Result<(bool, Option<String>), ApiError> {
    let Some(w) = worker else {
        return Ok((false, None));
    };
    if !text(&spec["runtime"]).trim().is_empty() {
        return Ok((false, None));
    }
    if let Some(existing) = spec.get("runtime_choice") {
        let val = existing
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        return Ok((true, val));
    }
    let chosen = choice(
        store,
        w,
        slug,
        svc,
        false,
        text(&spec["network_mode"]),
        locale,
    )?;
    if let Some(ref c) = chosen
        && let Some(obj) = spec.as_object_mut()
    {
        obj.insert("runtime_choice".into(), Value::String(c.clone()));
    }
    Ok((true, chosen))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn remember_preserves_a_choice_and_an_explicit_reset() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        store.with_connection(|c| c.execute(
            "INSERT INTO workers(id,name,url,client_id,status,system_info) VALUES(7,'box','','c7','online','{}')",[]
        )).unwrap();
        let worker = load_worker(&store, 7).unwrap();
        remember(&store, &worker, "honeygain", Some("runc"));
        remember(&store, &worker, "earnapp", None);
        for slug in ["honeygain", "earnapp"] {
            remember(&store, &worker, slug, Some("gvisor"));
        }
        let saved: Value =
            serde_json::from_str(&store.get_config(&key(&worker)).unwrap().unwrap()).unwrap();
        assert_eq!(saved["earners"], json!({"honeygain":"runc","earnapp":null}));
    }

    #[test]
    fn matches_3x_runtime_choice_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deploy_parity/runtime_choice.json");
        let raw = std::fs::read_to_string(&path).expect("runtime_choice.json fixture");
        let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid json");
        let cat = load_catalog();
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let (store, _) = ServerStore::open(
                dir.path().join("test.db"),
                cashpilot_store_server::OpenOptions {
                    allow_ephemeral_key: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let wv = &case["worker"];
            let wid = wv["id"].as_i64().unwrap();
            let info_raw = wv["system_info"].as_str().unwrap_or("{}");
            store.with_connection(|c| {
                c.execute(
                    "INSERT INTO workers(id,name,url,client_id,status,system_info) VALUES(?1,?2,'http://127.0.0.1:1',?3,'online',?4)",
                    rusqlite::params![
                        wid,
                        wv["name"].as_str().unwrap_or(""),
                        wv["client_id"].as_str().unwrap_or(""),
                        info_raw,
                    ],
                )
                .unwrap();
            });
            let w = load_worker(&store, wid).unwrap();
            if !case["config"].is_null() {
                store
                    .set_config(&key(&w), &case["config"].to_string())
                    .unwrap();
            }
            let slug = case["slug"].as_str().unwrap();
            let svc = cat
                .get(slug)
                .map(|s| s.data().clone())
                .unwrap_or_else(|| json!({}));
            let res = choice(
                &store,
                &w,
                slug,
                &svc,
                case["routed"].as_bool().unwrap(),
                case["network_mode"].as_str().unwrap(),
                "en",
            );
            if case["expected"]["ok"] == true {
                let expected_choice = case["expected"]["choice"].as_str().map(str::to_owned);
                assert_eq!(res.unwrap(), expected_choice, "case {name}");
            } else {
                let err = res.expect_err(&format!("case {name} expected error"));
                assert_eq!(
                    err.status.as_u16(),
                    case["expected"]["status"].as_u64().unwrap() as u16,
                    "case {name} status"
                );
                assert_eq!(err.detail, case["expected"]["detail"], "case {name} detail");
            }
        }
    }

    #[test]
    fn a_choice_made_on_the_card_meanwhile_keeps_the_one_a_deploy_records() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path().join("test.db"),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        store.with_connection(|c| {
            c.execute(
                "INSERT INTO workers(id,name,url,client_id,status,system_info) VALUES(1,'box','http://127.0.0.1:1','c1','online','{}')",
                [],
            )
            .unwrap();
        });
        let w = load_worker(&store, 1).unwrap();
        let (done, deployed) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            // The card has read the record and not saved it yet.
            let card = crate::activity_layers_routes::CHOICE_LOCK.lock().unwrap();
            s.spawn(|| {
                remember(&store, &w, "honeygain", Some("gvisor"));
                done.send(()).unwrap();
            });
            let wait = std::time::Duration::from_millis(300);
            assert!(deployed.recv_timeout(wait).is_err(), "the deploy must wait");
            let saved = json!({"default": null, "earners": {"earnapp": "runc"}});
            store.set_config(&key(&w), &saved.to_string()).unwrap();
            drop(card);
        });
        let kept: Value =
            serde_json::from_str(&store.get_config(&key(&w)).unwrap().unwrap()).unwrap();
        assert_eq!(
            kept["earners"],
            json!({"earnapp": "runc", "honeygain": "gvisor"})
        );

        // A later deploy never replaces a choice.
        remember(&store, &w, "honeygain", Some("runc"));
        let after: Value =
            serde_json::from_str(&store.get_config(&key(&w)).unwrap().unwrap()).unwrap();
        assert_eq!(after, kept);
    }
}
