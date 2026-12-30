//! Scale-down removal of extra service copies (`app/main.py:5769-5772`, `6214-6245`, `8768-8772`, `9139-9150`).
use super::*;
use std::collections::BTreeSet;

pub(crate) fn running_instances(containers_raw: &str, slug: &str) -> BTreeSet<i64> {
    let mut copies = BTreeSet::new();
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(containers_raw) else {
        return copies;
    };
    for entry in entries {
        if entry.is_object() && entry.get("slug").and_then(Value::as_str) == Some(slug) {
            let n = match entry.get("instance") {
                Some(Value::Number(num)) => num.as_i64().unwrap_or(1).max(1),
                Some(Value::String(s)) => s.parse::<i64>().unwrap_or(1).max(1),
                _ => 1,
            };
            copies.insert(n);
        }
    }
    copies
}

pub(crate) fn copies_to_remove(running: &BTreeSet<i64>, target_instances: i64) -> Vec<i64> {
    let keep = target_instances.max(1);
    running.iter().copied().filter(|&n| n > keep).collect()
}

pub(crate) fn is_copy_not_found(status: StatusCode, detail: &Value) -> bool {
    status == StatusCode::NOT_FOUND
        && detail.get("error").and_then(Value::as_str) == Some("copy_not_found")
}

pub(super) fn worker_running_copies(
    store: &ServerStore,
    worker: Option<&WorkerRecord>,
    worker_id: i64,
    slug: &str,
    copies_involved: bool,
) -> BTreeSet<i64> {
    if !copies_involved || worker.is_some_and(WorkerRecord::is_desktop) {
        return BTreeSet::new();
    }
    let raw: String = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COALESCE(containers, '[]') FROM workers WHERE id = ?",
                [worker_id],
                |r| r.get(0),
            )
        })
        .unwrap_or_default();
    running_instances(&raw, slug)
}

pub(super) fn spec_copies(spec: &Value) -> BTreeSet<i64> {
    let own = match spec.get("instance") {
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                if i > 0 { i } else { 1 }
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f >= 1.0 && f <= i64::MAX as f64 {
                    f as i64
                } else {
                    1
                }
            } else {
                1
            }
        }
        Some(Value::String(s)) => s.trim().parse::<i64>().ok().filter(|&i| i > 0).unwrap_or(1),
        _ => 1,
    };
    if own > 1 {
        return BTreeSet::from([own]);
    }
    let count = match spec.get("instances") {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(1),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(1),
        _ => 1,
    }
    .clamp(1, 32);
    (1..=count).collect()
}

pub(super) async fn remove_extra_copies(
    state: &ActionState,
    worker_id: i64,
    slug: &str,
    running: &BTreeSet<i64>,
    instances: i64,
    locale: &str,
) -> Result<(Vec<String>, BTreeSet<i64>), ApiError> {
    let mut stayed = Vec::new();
    let mut deleted = BTreeSet::new();
    for n in copies_to_remove(running, instances) {
        let removed = match proxy_to_worker(
            &state.store,
            state.fleet_key.as_ref(),
            worker_id,
            Method::DELETE,
            &format!("/api/containers/{slug}/instances/{n}"),
            None,
            None,
            None,
            locale,
            Duration::from_secs(90),
        )
        .await
        {
            Ok(v) => Some(v),
            Err(e) if is_copy_not_found(e.status, &e.detail) => None,
            Err(e) => return Err(e),
        };
        deleted.insert(n);
        report::removed(&state.store, worker_id, slug, report::Which::Direct(n));
        if let Some(failed) = removed
            .as_ref()
            .and_then(|v| v.get("failed_volumes"))
            .and_then(Value::as_array)
        {
            for item in failed {
                if let Some(s) = item.as_str() {
                    stayed.push(s.to_owned());
                } else {
                    stayed.push(item.to_string());
                }
            }
        }
        let _ = state.store.with_connection(|c| {
            c.execute(
                "UPDATE device_identities SET status='retired', retired_at=datetime('now') \
                 WHERE slug=?1 AND worker_id=?2 AND instance=?3 AND status='active' AND kind!='backup'",
                rusqlite::params![slug, worker_id, n.to_string()],
            )
        });
    }
    Ok((stayed, deleted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn matches_3x_scale_down_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deploy_parity/scale_down.json");
        let raw = std::fs::read_to_string(&path).expect("scale_down.json fixture");
        let doc: Value = serde_json::from_str(&raw).expect("valid json");
        for case in doc["copies"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let got_running: Vec<i64> = running_instances(
                case["containers_raw"].as_str().unwrap(),
                case["slug"].as_str().unwrap(),
            )
            .into_iter()
            .collect();
            let exp_running: Vec<i64> = case["expected_running"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap())
                .collect();
            assert_eq!(got_running, exp_running, "case {name} running mismatch");
            let running_set: BTreeSet<i64> = got_running.into_iter().collect();
            let got_rem =
                copies_to_remove(&running_set, case["target_instances"].as_i64().unwrap());
            let exp_rem: Vec<i64> = case["expected_to_remove"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap())
                .collect();
            assert_eq!(got_rem, exp_rem, "case {name} to_remove mismatch");
        }
        for case in doc["copy_not_found"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let status = StatusCode::from_u16(case["status"].as_u64().unwrap() as u16).unwrap();
            let got = is_copy_not_found(status, &case["detail"]);
            assert_eq!(got, case["expected"].as_bool().unwrap(), "case {name}");
        }
    }
}
