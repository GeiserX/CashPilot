//! The visible snapshot changes only after a complete rebuild. A later tick
//! retries a failed read with the same answers, unless a newer run supersedes them.
use super::*;
use crate::pycompat::{Dumps, py_dumps, py_json_loads};
use cashpilot_store_server::StoreError;

#[derive(Default)]
pub(super) struct Bell {
    pub(super) entries: Vec<Value>,
    pub(super) loaded: bool,
    pub(super) unanswered: Outcomes,
}

pub(super) fn sorted(value: &Value) -> Result<String, ApiError> {
    let raw =
        py_json_loads(&value.to_string()).map_err(|_| internal("invalid image configuration"))?;
    Ok(py_dumps(&raw, Dumps::SortedStorage))
}

pub(super) fn marks(store: &ServerStore, key: &str) -> Result<Value, ApiError> {
    let raw = store
        .with_connection(|db| {
            db.query_row("SELECT value FROM config WHERE key=?", [key], |row| {
                row.get::<_, String>(0)
            })
            .optional()
        })
        .map_err(internal)?;
    Ok(raw
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({})))
}

struct Row {
    id: i64,
    wid: i64,
    slug: String,
    result: String,
    new_image: String,
    detail: String,
}
impl Row {
    fn message(&self, name: &str) -> String {
        let detail = self.detail.trim();
        let message = match self.result.as_str() {
            "skipped" => {
                format!("A new build is out, but it was not installed on {name}: {detail}.")
            }
            "restore_failed" if self.new_image.is_empty() => format!(
                "An update on {name} left the old container stopped. Start it from the dashboard. {detail}"
            ),
            "restore_failed" => format!(
                "A new build failed on {name}, and the old container did not start again. Start it from the dashboard. {detail}"
            ),
            "rolled_back" if detail.is_empty() => {
                format!("A new build failed on {name} and was undone.")
            }
            "rolled_back" => format!("On {name}: {detail}"),
            "failed" => format!("The update on {name} did not go through. {detail}"),
            _ => format!(
                "A new build is out for {name}. Redeploy it from the dashboard to install it."
            ),
        };
        message.trim().to_owned()
    }
    fn push_title(&self) -> Option<&'static str> {
        match self.result.as_str() {
            "rolled_back" => Some("update undone"),
            "restore_failed" => Some("needs you, it did not start again"),
            "failed" => Some("update failed"),
            _ => None,
        }
    }
}

fn matches_id(value: &Value, id: i64) -> bool {
    value
        .as_i64()
        .map_or_else(|| value.as_f64() == Some(id as f64), |n| n == id)
}

pub(super) fn rebuild(state: &ActionState, outcomes: &Outcomes) -> Result<Vec<Value>, ApiError> {
    let store = &state.store;
    // No worker inventory is needed to name a bell row. A malformed
    // inventory on another box cannot hide this one.
    let (history, workers, custom) = store
        .with_connection(|c| -> rusqlite::Result<_> {
            let mut stmt = c.prepare(
                "SELECT id, worker_id, slug, result, new_image, detail FROM image_updates
             WHERE id IN (SELECT MAX(id) FROM image_updates GROUP BY worker_id, slug)
             ORDER BY id DESC",
            )?;
            let history = stmt
                .query_map([], |r| {
                    Ok(Row {
                        id: r.get(0)?,
                        wid: r.get(1)?,
                        slug: r.get(2)?,
                        result: r.get(3)?,
                        new_image: r.get(4)?,
                        detail: r.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut names =
                c.prepare("SELECT id, COALESCE(NULLIF(name,''), CAST(id AS TEXT)) FROM workers")?;
            let workers = names
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            Ok((history, workers, custom_service_names(store, c)?))
        })
        .map_err(internal)?;
    let cleared = marks(store, "image_updates_cleared")?;
    let pushed = marks(store, "image_updates_pushed")?;
    let settings = settings(store)?;
    let mut answered = json!({});
    let mut kept = json!({});
    let mut entries = Vec::new();
    for row in history {
        let key = format!("{}|{}", row.wid, row.slug);
        let sent = matches_id(&pushed[&key], row.id);
        if sent {
            kept[&key] = json!(row.id);
        }
        let outcome = outcomes.get(&key).copied();
        if matches!(outcome, Some("current" | "updated" | "pinned" | "held"))
            || (matches_id(&cleared[&key], row.id)
                && !matches!(outcome, Some("available" | "skipped")))
        {
            answered[key] = json!(row.id);
            continue;
        }
        let Some(name) = workers.get(&row.wid) else {
            continue;
        };
        if row.result == "updated"
            || settings.effective_mode(row.wid, &row.slug) == Mode::Off
            || crate::live_routes::load_catalog().is_discontinued(&row.slug)
        {
            continue;
        }
        let platform = image_service_name(&custom, &row.slug);
        let message = row.message(name);
        let mut entry =
            json!({"kind":"image_update","platform":platform,"error":message,"focus_target":key});
        if matches!(row.result.as_str(), "available" | "skipped") {
            entry["category"] = json!("notice");
        }
        entries.push(entry);
        if !sent
            && let Some(what) = row.push_title()
            && let Some(alert_id) = store
                .record_alert("image_update", &key, &message, None, None)
                .map_err(internal)?
        {
            let title = format!("{platform}: {what}");
            let state = state.clone();
            tokio::spawn(async move {
                if push::send(&state, &key, row.id, alert_id, &title, &message)
                    .await
                    .is_err()
                {
                    state.images.bell_update.lock().unwrap().loaded = false;
                    eprintln!("Could not settle image alert {key}");
                }
            });
        }
    }
    let cleared_write = (cleared != answered)
        .then(|| sorted(&answered))
        .transpose()?;
    let pushed_write = (pushed != kept).then(|| sorted(&kept)).transpose()?;
    store
        .with_connection_mut(|c| -> Result<(), StoreError> {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for (key, raw) in [
                ("image_updates_cleared", cleared_write),
                ("image_updates_pushed", pushed_write),
            ] {
                if let Some(value) = raw {
                    store.set_config_with_scope_in(&tx, key, &value, false)?;
                }
            }
            tx.commit()?;
            Ok(())
        })
        .map_err(internal)?;
    Ok(entries)
}
