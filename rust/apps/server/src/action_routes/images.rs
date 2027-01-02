//! One manual or scheduled check per dashboard. Workers run concurrently, services on a
//! worker run in order. The worker owns the settle window and rollback.
use super::*;
use crate::worker_proxy::try_workers;
use cashpilot_updates_api::images::{Mode, Settings};
use rusqlite::{OptionalExtension, params};
use std::sync::Mutex;
mod drift;
mod push;

use crate::metadata_routes::{custom_service_names, image_service_name, image_settings};
use axum::{Router, routing::post};
use cashpilot_scheduler::Outcome;
use chrono::{DateTime, Utc};
mod bell;

type Outcomes = HashMap<String, &'static str>;

#[derive(Default)]
pub struct Job {
    bell_update: Mutex<bell::Bell>,
    lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) settings: Mutex<()>,
    pending: Mutex<Vec<Event>>,
    fixed_now: Option<DateTime<Utc>>,
}
impl Job {
    pub(super) fn new(fixed_now: Option<DateTime<Utc>>) -> Self {
        Self {
            fixed_now,
            ..Default::default()
        }
    }
    pub fn running(&self) -> bool {
        self.lock.try_lock().is_err()
    }
    /// A complete owner snapshot, before the bell's public projection.
    pub fn alerts(&self) -> Vec<Value> {
        self.bell_update.lock().unwrap().entries.clone()
    }

    fn now(&self) -> DateTime<Utc> {
        self.fixed_now.unwrap_or_else(Utc::now)
    }
}

pub(crate) fn routes(state: ActionState) -> Router {
    Router::new()
        .route("/api/image-updates/run", post(run))
        .with_state(state)
}

pub(crate) fn scheduler(state: ActionState) -> cashpilot_server_jobs::ImageTick {
    Arc::new(move || {
        let state = state.clone();
        Box::pin(async move {
            let Ok(_guard) = state.images.lock.try_lock() else {
                return Outcome::Success;
            };
            if !state.images.bell_update.lock().unwrap().loaded {
                refresh(&state, Outcomes::new());
            }
            match check_all(&state, false).await {
                Ok(()) => Outcome::Success,
                Err(_) => Outcome::Failed,
            }
        })
    })
}

pub(crate) fn refresh(state: &ActionState, outcomes: Outcomes) {
    let mut bell = state.images.bell_update.lock().unwrap();
    bell.unanswered.extend(outcomes);
    bell.loaded = false;
    match bell::rebuild(state, &bell.unanswered) {
        Ok(entries) => {
            bell.entries = entries;
            bell.unanswered.clear();
            bell.loaded = true;
        }
        Err(_) => eprintln!("Image update bell refresh deferred"),
    }
}
#[derive(Clone)]
pub(super) struct Update {
    pub image: String,
    pub answer: Arc<Mutex<Option<Value>>>,
    pub malformed: Arc<std::sync::atomic::AtomicBool>,
}

pub(super) async fn run(State(state): State<ActionState>) -> Result<Json<Value>, ApiError> {
    let lock = state
        .images
        .lock
        .clone()
        .try_lock_owned()
        .map_err(|_| ApiError::new(StatusCode::CONFLICT, "A check is already running."))?;
    drop(crate::detached::spawn(async move {
        let _lock = lock;
        if let Err(e) = check_all(&state, true).await {
            eprintln!("Image update check failed ({})", e.status)
        }
    }));
    Ok(Json(json!({"status":"started"})))
}

fn settings(store: &ServerStore) -> Result<Settings, ApiError> {
    Ok(Settings::parse(&image_settings(store).map_err(internal)?))
}
async fn check_all(state: &ActionState, force: bool) -> Result<(), ApiError> {
    let store = &state.store;
    if state.images.flush(store, None) > 0 {
        refresh(state, Outcomes::new());
    }
    let now = crate::net_earnings_routes::obligations_now(store, state.images.now())
        .ok_or_else(|| internal("invalid clock"))?;
    let day = now.date().to_string();
    if !force {
        let _settings = state.images.settings.lock().unwrap();
        let s = settings(store)?;
        let on = s.mode != Mode::Off
            || s.workers
                .values()
                .chain(s.services.values())
                .any(|m| *m != Mode::Off);
        if !on || now.hour() < s.hour as i8 || s.last_run.as_deref() == Some(day.as_str()) {
            return Ok(());
        }
    }
    let mut tasks = tokio::task::JoinSet::new();
    for w in store
        .with_connection(crate::metadata_routes::image_workers)
        .map_err(internal)?
    {
        if !w.online {
            continue;
        }
        let slugs = w.targets.unwrap_or_default();
        if slugs.is_empty() {
            continue;
        }
        let state = state.clone();
        tasks.spawn(async move {
            let mut outcomes = HashMap::new();
            for slug in slugs {
                let result = match check(&state, w.id, &slug).await {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!(
                            "Image check for {slug} on worker {} failed ({})",
                            w.id, e.status
                        );
                        "error"
                    }
                };
                outcomes.insert(format!("{}|{slug}", w.id), result);
                if matches!(
                    result,
                    "updated" | "unverified" | "rolled_back" | "restore_failed"
                ) {
                    tokio::time::sleep(Duration::from_secs(60)).await
                }
            }
            outcomes
        });
    }
    let mut outcomes = HashMap::new();
    while let Some(done) = tasks.join_next().await {
        outcomes.extend(done.map_err(internal)?)
    }

    // A PUT during a pull wins. Only add the day to the current settings.
    // Even when that write fails, save the run's answers in the bell.
    let stamp = if force {
        Ok(())
    } else {
        stamp_day(state, &day)
    };
    refresh(state, outcomes);
    stamp
}

fn stamp_day(state: &ActionState, day: &str) -> Result<(), ApiError> {
    let _settings = state.images.settings.lock().unwrap();
    let mut current = image_settings(&state.store).map_err(internal)?;
    current["last_run"] = json!(day);
    state
        .store
        .set_config("image_updates", &bell::sorted(&current)?)
        .map_err(internal)
}
struct Event {
    wid: i64,
    slug: String,
    result: &'static str,
    old: String,
    new: String,
    old_digest: String,
    new_digest: String,
    detail: String,
}
impl Event {
    fn write(&self, store: &ServerStore) -> rusqlite::Result<()> {
        store.with_connection_mut(|c|{
            let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.execute("INSERT INTO image_updates(worker_id,slug,result,old_image,new_image,old_digest,new_digest,detail) VALUES(?,?,?,?,?,?,?,substr(?,1,1000))",params![self.wid,self.slug,self.result,self.old,self.new,self.old_digest,self.new_digest,self.detail])?;
            tx.execute("DELETE FROM image_updates WHERE result NOT IN ('rolled_back','restore_failed') AND id <= (SELECT max(id) FROM image_updates)-1000 AND id NOT IN (SELECT max(id) FROM image_updates GROUP BY worker_id,slug)",[])?;
            tx.commit()
        })
    }
}
impl Job {
    fn flush(&self, store: &ServerStore, only: Option<(i64, &str)>) -> usize {
        let mut pending = self.pending.lock().unwrap();
        let before = pending.len();
        let mut failed = HashSet::new();
        pending.retain(|row| {
            if only.is_some_and(|key| key != (row.wid, row.slug.as_str())) {
                return true;
            }
            let key = (row.wid, row.slug.clone());
            if failed.contains(&key) {
                return true;
            }
            if row.write(store).is_ok() {
                return false;
            }
            failed.insert(key);
            true
        });
        before - pending.len()
    }
    fn save(&self, store: &ServerStore, event: Event, changed: bool) -> &'static str {
        let result = event.result;
        let wid = event.wid;
        let slug = event.slug.clone();
        let key = Some((wid, slug.as_str()));
        if !changed {
            self.flush(store, key);
            if !self
                .pending
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.wid == wid && e.slug == slug)
            {
                return if event.write(store).is_ok() {
                    result
                } else {
                    "error"
                };
            }
            if result != "failed" {
                return "deferred";
            }
        }
        // A changed container's evidence must survive a transient write error.
        self.pending.lock().unwrap().push(event);
        self.flush(store, key);
        if changed { result } else { "deferred" }
    }
}
async fn check(state: &ActionState, wid: i64, slug: &str) -> Result<&'static str, ApiError> {
    crate::worker_proxy::validate_slug(slug, "en")?;
    let store = &state.store;
    let mode = settings(store)?.effective_mode(wid, slug);
    state.images.flush(store, Some((wid, slug)));
    if mode == Mode::Off {
        return Ok("off");
    }
    let answer = proxy_to_worker(
        store,
        state.fleet_key.as_ref(),
        wid,
        Method::POST,
        &format!("/api/containers/{slug}/image-check"),
        None,
        None,
        None,
        "en",
        Duration::from_secs(960),
    )
    .await?;
    if !crate::placement::truthy(answer.get("floating")) {
        return Ok("pinned");
    }
    let new = text(&answer["latest"]["id"]);
    let copies: Vec<_> = rows(&answer["containers"])
        .iter()
        .filter(|c| c.is_object())
        .collect();
    if new.is_empty() || copies.is_empty() {
        return Ok("unknown");
    }
    let latest = store.with_connection(|c| {
        c.query_row(
            "SELECT result,new_image FROM image_updates WHERE worker_id=? AND slug=? ORDER BY id DESC LIMIT 1",
            params![wid,slug], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)),
        ).optional()
    }).map_err(internal)?.unwrap_or_default();
    let down = copies.iter().any(|c| c["status"] != "running");
    let aside = copies
        .iter()
        .any(|c| crate::placement::truthy(c.get("set_aside")));
    let (restoring, held) = {
        let pending = state.images.pending.lock().unwrap();
        let mut here = pending.iter().filter(|e| e.wid == wid && e.slug == slug);
        let latest = here
            .clone()
            .next_back()
            .map(|e| e.result)
            .unwrap_or(&latest.0);
        (
            latest == "restore_failed",
            here.any(|e| e.new == new && matches!(e.result, "restore_failed" | "rolled_back")),
        )
    };
    if (down || aside) && restoring {
        return Ok("needs_owner");
    }
    let Some(old) = copies.iter().find(|c| c["image_id"] != new) else {
        return Ok("current");
    };
    if held
        || store
            .with_connection(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM image_updates WHERE worker_id=? AND slug=?
                AND new_image=? AND result IN ('rolled_back','restore_failed'))",
                    params![wid, slug, new],
                    |r| r.get::<_, bool>(0),
                )
            })
            .map_err(internal)?
    {
        return Ok("held");
    }
    let mut event = Event {
        wid,
        slug: slug.to_owned(),
        old: text(&old["image_id"]).into(),
        new: new.into(),
        old_digest: text(&old["digest"]).into(),
        new_digest: text(&answer["latest"]["digest"]).into(),
        result: "available",
        detail: String::new(),
    };
    let announce = |e: Event| {
        if latest.0 == e.result && latest.1 == new {
            e.result
        } else {
            state.images.save(store, e, false)
        }
    };
    if mode == Mode::Notify {
        return Ok(announce(event));
    }
    let _claim = state.claim(slug).await;
    let why = drift::blocker(state, wid, slug, &answer)?.or_else(|| {
        if down {
 Some("not every copy of it is running, and an update would start it".into())}
        else if aside {
 Some("a copy of it runs under its set-aside name (-replaced), so give it back its name first".into())}
        else if copies.len()>1 {
 Some(format!("it runs {} copies here, and only a single copy is updated by itself",copies.len()))}
        else{None}
    });
    if let Some(why) = why {
        event.result = "skipped";
        event.detail = why;
        return Ok(announce(event));
    }
    match settings(store)?.effective_mode(wid, slug) {
        Mode::Off => return Ok("off"),
        Mode::Notify => return Ok(announce(event)),
        Mode::Auto => {}
    }
    let expected = copies
        .iter()
        .map(|c| {
            (
                c["instance"].as_i64().unwrap_or(1).to_string(),
                text(&c["container_id"]).to_owned(),
            )
        })
        .collect();
    let update = Update {
        image: new.to_owned(),
        answer: Default::default(),
        malformed: Default::default(),
    };
    let body = DeployRequest {
        replace_existing: true,
        expected_containers: Some(expected),
        update: Some(update.clone()),
        ..Default::default()
    };
    let response = deploy_locked(
        Extension(ClientIp(String::new())),
        State(state.clone()),
        Path(slug.into()),
        DeployQuery {
            worker_id: Some(wid),
        },
        HeaderMap::new(),
        None,
        Json(body),
    )
    .await;
    let worker = update.answer.lock().unwrap().take();
    if let Some(result) = worker {
        if !response.status().is_success() {
            eprintln!(
                "Image update bookkeeping failed for {slug} on worker {wid} ({})",
                response.status()
            );
        }
        event.result = "updated";
        let done = &result["image_update"];
        if let Some(id) = done["new_image"].as_str().filter(|v| !v.is_empty()) {
            event.new = id.to_owned()
        }
        if let Some(kept) = done["old_kept"].as_str().filter(|v| !v.is_empty()) {
            event.detail = format!("The old image stays on disk: {kept}.")
        }
        return Ok(state.images.save(store, event, true));
    }
    if update.malformed.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok("error");
    }
    let body_bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .map_err(internal)?;
    let v: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
    let detail = &v["detail"];
    let message = detail["message"]
        .as_str()
        .or_else(|| detail.as_str())
        .unwrap_or_default();
    event.detail = Regex::new(r#"(?i)https?://[^\s"']+"#)
        .unwrap()
        .replace_all(message, "[redacted]")
        .into_owned();
    let code = text(&detail["error"]);
    event.result = match code {
        "image_update_rolled_back" => "rolled_back",
        "image_update_restore_failed" => "restore_failed",
        "image_update_restore_failed_unverified" => {
            event.new.clear();
            "restore_failed"
        }
        _ => "failed",
    };
    let unverified = code == "image_update_unverified";
    let changed = event.result != "failed" || unverified;
    let result = state.images.save(store, event, changed);
    Ok(if unverified { "unverified" } else { result })
}

#[cfg(test)]
pub(crate) fn push_http_client() -> Result<reqwest::Client, ()> {
    push::build_client()
}
#[cfg(test)]
mod tests;
