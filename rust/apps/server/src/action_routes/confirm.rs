//! Redeploy target confirmation (`app/main.py:5757-5761`, `9270-9305`).
use super::*;
use serde_json::Map;

pub(crate) fn target_keys(route: Option<i64>, instances: i64) -> Vec<String> {
    if let Some(pid) = route {
        vec![format!("p{pid}")]
    } else {
        (1..=instances.max(1)).map(|n| n.to_string()).collect()
    }
}

pub(crate) fn parse_target_key(key: &str) -> Option<(i64, Option<i64>)> {
    if let Some(rest) = key.strip_prefix("p") {
        rest.parse::<i64>().ok().map(|pid| (1, Some(pid)))
    } else {
        key.parse::<i64>().ok().map(|n| (n, None))
    }
}

pub(crate) fn confirmation_detail(
    worker_name: Option<&str>,
    worker_id: i64,
    is_desktop: bool,
    slug: &str,
    targets: &[(String, String)],
    old: bool,
    locale: &str,
) -> Option<Value> {
    if !targets.iter().any(|(_, target)| target != "none") {
        return None;
    }
    let name = worker_name
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            tr(
                locale,
                "api.confirm_targets.worker",
                json!({"id": worker_id}),
            )
        });
    let copies: Vec<String> = targets
        .iter()
        .filter(|(_, target)| target != "none")
        .map(|(key, target)| {
            let short_id: String = target.chars().take(12).collect();
            if key.starts_with("p") {
                tr(
                    locale,
                    "api.confirm_targets.proxied",
                    json!({"key": key, "id": short_id}),
                )
            } else {
                tr(
                    locale,
                    "api.confirm_targets.instance",
                    json!({"key": key, "id": short_id}),
                )
            }
        })
        .collect();
    let mut message = format!(
        "{}\n\n{}",
        tr(
            locale,
            "api.confirm_targets.question",
            json!({"slug": slug, "name": name}),
        ),
        copies.join("\n")
    );
    if old {
        message.push_str("\n\n");
        message.push_str(&tr(locale, "api.confirm_targets.old", Value::Null));
        message.push_str("\n\n");
        let update_key = if is_desktop {
            "api.confirm_targets.update_desktop"
        } else {
            "api.confirm_targets.update_worker"
        };
        message.push_str(&tr(locale, update_key, Value::Null));
    }
    let mut expected_map = Map::new();
    for (k, v) in targets {
        expected_map.insert(k.clone(), Value::String(v.clone()));
    }
    Some(json!({
        "error": "confirm_deploy_targets",
        "message": message,
        "expected_containers": Value::Object(expected_map),
    }))
}

pub(super) fn ask_confirmation(
    store: &ServerStore,
    worker_id: i64,
    slug: &str,
    targets: &[(String, String)],
    old: bool,
    locale: &str,
) -> Result<(), ApiError> {
    let worker = load_worker(store, worker_id);
    let worker_name = worker.as_ref().map(|w| w.name.as_str());
    let is_desktop = worker.as_ref().is_some_and(WorkerRecord::is_desktop);
    if let Some(detail) = confirmation_detail(
        worker_name,
        worker_id,
        is_desktop,
        slug,
        targets,
        old,
        locale,
    ) {
        return Err(ApiError::new(StatusCode::CONFLICT, detail));
    }
    Ok(())
}

pub(super) async fn confirm_deploy_targets(
    state: &ActionState,
    worker_id: i64,
    slug: &str,
    keys: &[String],
    locale: &str,
) -> Result<(), ApiError> {
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    let mut old = false;
    for key in keys {
        if !seen.insert(key.clone()) {
            continue;
        }
        let Some((instance, proxy)) = parse_target_key(key) else {
            continue;
        };
        let (target, checked) =
            probe_target(state, worker_id, slug, instance, proxy, locale).await?;
        targets.push((key.clone(), target));
        old |= !checked;
    }
    ask_confirmation(&state.store, worker_id, slug, &targets, old, locale)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn matches_3x_confirm_fixture() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/deploy_parity/confirm.json");
        let raw = std::fs::read_to_string(&path).expect("confirm.json fixture");
        let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid json");
        assert!(!cases.is_empty());
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let lang = case["lang"].as_str().unwrap();
            let worker_id = case["worker_id"].as_i64().unwrap();
            let worker_name = case["worker_name"].as_str();
            let is_desktop = case["is_desktop"].as_bool().unwrap();
            let slug = case["slug"].as_str().unwrap();
            let keys: Vec<String> = case["keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect();
            let mut seen = HashSet::new();
            let mut targets = Vec::new();
            let mut old = false;
            for k in &keys {
                if !seen.insert(k.clone()) {
                    continue;
                }
                let p = &case["probes"][k];
                targets.push((k.clone(), p["target"].as_str().unwrap().to_owned()));
                old |= !p["checked"].as_bool().unwrap();
            }
            let got = confirmation_detail(
                worker_name,
                worker_id,
                is_desktop,
                slug,
                &targets,
                old,
                lang,
            );
            if case["expected"]["confirmed"] == true {
                assert!(got.is_none(), "case {name}: expected confirmed");
            } else {
                assert_eq!(
                    got.as_ref(),
                    Some(&case["expected"]["detail"]),
                    "case {name} detail mismatch"
                );
            }
        }
    }
}
