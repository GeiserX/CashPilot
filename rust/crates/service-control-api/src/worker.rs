//! Dispatch through the sibling replay only. Paths and query values must not
//! let a slug or reviewed volume set change the selected worker operation.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request},
};
use cashpilot_worker_api::{Authorized, Fixture};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{
    Action, Options, Records, Refusal, Result, error,
    fleet::{PENDING, has_url, rows},
};

const REFUSED: &str = "The worker refused the key this server uses for it. Nothing was done there. If it joined in the last minute, try again shortly; otherwise its log says why.";
const UNKNOWN_ROUTE: &str =
    "The worker does not know this request (HTTP 404); it may be older than the UI, so update it";

fn worker_error(status: u16, detail: &Value) -> Refusal {
    if status == 401 {
        return error(503, REFUSED);
    }
    let code = detail["error"].as_str().unwrap_or_default();
    let message = detail["message"].as_str().unwrap_or_default();
    match code {
        "critical_volume" if detail["blocked"].is_array() => {
            let set: String = detail["critical_set"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(4096)
                .collect();
            let blocked: Vec<_> = rows(&detail["blocked"])
                .iter()
                .filter(|b| b.is_object())
                .map(|b| json!({"volume":b["volume"],"target":b["target"],"holds":b["holds"]}))
                .collect();
            return error(
                status,
                json!({"error":code,"message":message,"hint":detail["hint"],"critical_set":set,"blocked":blocked}),
            );
        }
        "critical_volume_mount"
        | "step_up_required"
        | "step_up_rejected"
        | "restore_unfinished"
        | "restore_cleared"
        | "route_locked"
        | "proxied_only"
        | "route_not_tunnel"
        | "route_unknown"
        | "routed_copy_may_exist"
        | "proxy_recovery_conflict"
        | "invalid_proxy_start_approval"
        | "tunnel_tripped"
        | "copy_not_found"
        | "proxied_copy_stopped"
        | "confirm_proxy_start_targets"
        | "deploy_target_changed" => return error(status, json!({"error":code,"message":message})),
        _ => {}
    }
    if matches!(status, 400 | 403 | 404 | 409 | 503)
        && let Some(raw) = detail.as_str().filter(|s| *s != "Not Found")
    {
        let mut text: String = raw
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        if text.chars().count() > 400 {
            text = format!("{}…", text.chars().take(399).collect::<String>().trim_end());
        }
        if !text.is_empty() {
            return error(status, text);
        }
    }
    if status == 404 {
        return error(404, UNKNOWN_ROUTE);
    }
    error(
        status,
        format!("Worker request failed (HTTP {status}); the worker's log has the reason"),
    )
}

pub(super) struct Target<'a> {
    router: &'a Router,
    worker: &'a Value,
    id: i64,
    slug: &'a str,
    path: String,
    input: &'a Value,
}

impl<'a> Target<'a> {
    pub(super) fn new(
        router: &'a Router,
        worker: &'a Value,
        id: i64,
        slug: &'a str,
        input: &'a Value,
    ) -> Self {
        Self {
            router,
            worker,
            id,
            slug,
            input,
            path: utf8_percent_encode(slug, NON_ALPHANUMERIC).to_string(),
        }
    }

    fn check(&self) -> Result<()> {
        let w = self.worker;
        if w.is_null() {
            return Err(error(404, "Worker not found"));
        }
        if !has_url(w) {
            return Err(error(
                503,
                "This device only reports to CashPilot, so the server cannot deploy to it or control it. Add services in the CashPilot app on that device, or pick a Docker worker.",
            ));
        }
        if w["status"] != "online" {
            return Err(error(503, "Worker is offline"));
        }
        if w["key_confirmed"] != true {
            if w["system_info"]["device_type"] == "desktop" {
                return Err(error(
                    503,
                    "This Desktop has not finished joining your fleet, so it has no key of its own yet. Wait for its next heartbeat and try again.",
                ));
            }
            if w["shared_allowed"] == false {
                return Err(error(
                    503,
                    "This server has not finished joining your fleet, so it has no confirmed key yet. Wait for its next heartbeat and try again.",
                ));
            }
        }
        match w["transport"].as_str() {
            Some("lost") => Err(error(
                504,
                "The connection to the worker dropped before it answered. It may still be working on it; check the worker.",
            )),
            Some("unreachable") => Err(error(503, "Worker communication failed")),
            Some("refused") => Err(error(503, REFUSED)),
            _ => Ok(()),
        }
    }

    async fn send(
        &self,
        method: Method,
        path: String,
        body: Option<Value>,
        fixture: Value,
    ) -> Result<Value> {
        self.check()?;
        let request = Request::builder()
            .method(method)
            .uri(path)
            .extension(Authorized)
            .extension(Fixture(fixture))
            .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
            .map_err(|_| error(503, "Worker communication failed"))?;
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("infallible Axum router");
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .map_err(|_| error(503, "Worker communication failed"))?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| error(503, "Worker communication failed"))?;
        if status >= 400 {
            return Err(worker_error(status, &value["detail"]));
        }
        Ok(value)
    }

    async fn direct(&self, action: Action, opts: &Options, removed: bool) -> Result<Value> {
        let mut lifecycle = self.worker["lifecycle"][self.slug].clone();
        if !lifecycle.is_object() {
            lifecycle = json!({})
        }
        if removed {
            lifecycle = json!({"copies":[]});
        } else if lifecycle.get("copies").is_none() {
            let copies: Vec<_> = rows(&self.worker["containers"])
                .iter()
                .filter(|c| {
                    c["slug"] == self.slug
                        && c["deployed_by"] != "external"
                        && c["status"] != "missing"
                })
                .map(|c| json!({"instance":c["instance"].as_i64().unwrap_or(1)}))
                .collect();
            lifecycle["copies"] = json!(copies);
        }
        let mut path = format!("/api/containers/{}", self.path);
        let (method, params) = {
            let mut query = form_urlencoded::Serializer::new(String::new());
            let method = if action == Action::Remove {
                if opts.volumes {
                    query.append_pair("delete_volumes", "true");
                    if opts.allow {
                        query.append_pair("allow_delete_critical", "true");
                        if let Some(set) = &opts.reviewed {
                            query.append_pair("critical_set", set);
                        }
                        lifecycle["approved"] = json!(self.worker["approval_rejected"] != true);
                    }
                }
                if opts.partial_only {
                    query.append_pair("only_if_restore_unfinished", "true");
                }
                Method::DELETE
            } else {
                path.push('/');
                path.push_str(action.name());
                if opts.instance > 1 {
                    query.append_pair("instance", &opts.instance.to_string());
                }
                if action == Action::Logs {
                    query.append_pair("lines", &opts.lines.to_string());
                    Method::GET
                } else {
                    Method::POST
                }
            };
            (method, query.finish())
        };
        if !params.is_empty() {
            path.push('?');
            path.push_str(&params)
        }
        self.send(method, path, None, json!({"lifecycle":lifecycle}))
            .await
    }

    fn proxy(&self, id: i64) -> Result<&Value> {
        rows(&self.input["proxies"])
            .iter()
            .find(|p| p["id"] == id)
            .ok_or_else(|| error(404, "No such proxy"))
    }

    async fn proxied(
        &self,
        id: i64,
        method: Method,
        suffix: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        let mut obs = self.worker["proxied"].clone();
        if !obs.is_object() {
            obs = json!({})
        }
        obs["persist"] = json!(true);
        let path = format!("/api/proxied/{}/{id}{suffix}", self.path);
        self.send(method, path, body, json!({"proxied":obs})).await
    }

    fn matching(&self, row: &Value) -> bool {
        row["worker_id"] == self.id && row["slug"] == self.slug
    }

    async fn routed(
        &self,
        id: i64,
        action: Action,
        opts: &Options,
        db: &mut Records,
    ) -> Result<Value> {
        if action == Action::Logs {
            return self
                .proxied(
                    id,
                    Method::GET,
                    &format!("/logs?lines={}", opts.lines.max(1)),
                    None,
                )
                .await;
        }
        let proxy = self.proxy(id)?;
        if action == Action::Restart {
            match self
                .proxied(
                    id,
                    Method::POST,
                    "/restart",
                    Some(json!({"report_stopped":true})),
                )
                .await
            {
                Err(e) if e.status == 409 && e.detail["error"] == "proxied_copy_stopped" => {}
                other => return other,
            }
        }
        let result = if action == Action::Stop {
            self.proxied(id, Method::POST, "/stop", None).await?
        } else {
            let state = &proxy["state"];
            if state["capped_at"].as_str().is_some_and(|s| !s.is_empty())
                || state["capped_at"] == true
                || state["capped_at"].as_i64().is_some_and(|n| n != 0)
            {
                return Err(error(
                    409,
                    state["cap_reason"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("This proxy reached its cap"),
                ));
            }
            let spec = &proxy["definition"];
            if spec["kind"] == "wireguard"
                && !rows(&self.worker["system_info"]["features"])
                    .iter()
                    .any(|f| f == "proxy_wireguard")
            {
                return Err(error(
                    409,
                    "This worker is too old for a WireGuard VPN. Update it to the latest version first.",
                ));
            }
            let checked = if self.worker["legacy_start"] == true {
                Err(error(404, UNKNOWN_ROUTE))
            } else {
                self.proxied(
                    id,
                    Method::POST,
                    "/start-checked",
                    Some(json!({"proxy":spec,"expected_container":null})),
                )
                .await
            };
            let start = match checked {
                Err(e) if e.status == 405 || (e.status == 404 && e.detail == UNKNOWN_ROUTE) => {
                    self.proxied(id, Method::POST, "/start", Some(json!({"proxy":spec})))
                        .await
                }
                other => other,
            };
            match start {
                Err(e)
                    if e.status == 409
                        && matches!(
                            e.detail["error"].as_str(),
                            Some("deploy_target_changed" | "confirm_proxy_start_targets")
                        ) =>
                {
                    return Err(error(
                        409,
                        format!(
                            "Starting {} would replace a container the worker cannot match to its saved ID. Press Start for this copy under Proxies on the Fleet page to review it. Nothing was changed.",
                            self.slug
                        ),
                    ));
                }
                other => other?,
            }
        };
        for copy in db
            .copies
            .iter_mut()
            .filter(|c| self.matching(c) && c["proxy_id"] == id)
        {
            copy["capped"] = json!(false);
        }
        Ok(result)
    }

    async fn remove_routed(
        &self,
        route: i64,
        db: &mut Records,
        workers: &[Value],
    ) -> Result<Value> {
        let mut ids: Vec<_> = db
            .copies
            .iter()
            .filter(|c| self.matching(c))
            .filter_map(|c| c["proxy_id"].as_i64())
            .collect();
        // The configured route goes last so pending siblings keep the record.
        ids.sort_by_key(|&id| id == route);
        let mut removed = Vec::new();
        let mut pending = false;
        for id in ids {
            self.proxy(id)?;
            let selected = |c: &Value| self.matching(c) && c["proxy_id"] == id;
            match self.proxied(id, Method::DELETE, "", None).await {
                Ok(result) => {
                    removed.extend_from_slice(rows(&result["containers"]));
                    db.copies.retain(|c| !selected(c));
                }
                Err(e) => {
                    let retry = matches!(e.status, 503 | 504) && e.detail != REFUSED;
                    if let Some(copy) = db.copies.iter_mut().find(|c| selected(c)) {
                        copy["removing_since"] = if retry { json!(true) } else { Value::Null };
                    }
                    if !retry {
                        if !db.copies.iter().any(|c| {
                            self.matching(c)
                                && (c["proxy_id"] == route || !c["removing_since"].is_null())
                        }) {
                            db.drop_record(workers, self.slug, Some(self.id));
                        }
                        return Err(e);
                    }
                    pending = true;
                }
            }
        }
        if pending {
            return Ok(json!({"status":"removing","containers":removed,"note":PENDING}));
        }
        db.drop_record(workers, self.slug, Some(self.id));
        Ok(json!({"status":"removed","containers":removed}))
    }

    pub(super) async fn run(
        &self,
        action: Action,
        opts: &Options,
        db: &mut Records,
        workers: &[Value],
    ) -> Result<Value> {
        let event = json!({"worker_id":self.id,"slug":self.slug,"instance":opts.instance,"event":action.name()});
        if action == Action::Stop {
            db.stops.push(event.clone())
        }
        let result = match self
            .direct(action, opts, db.was_removed(self.id, self.slug))
            .await
        {
            Err(mut e) if action == Action::Remove && e.detail["error"] == "restore_unfinished" => {
                e.detail["worker_id"] = json!(self.id);
                e.detail["worker_name"] = json!(self.worker["name"].as_str().unwrap_or_default());
                Err(e)
            }
            Err(e) if e.status == 404 && opts.instance == 1 && !opts.partial_only => {
                match db.route_on(self.worker, self.id, self.slug) {
                    Some(id) if action == Action::Remove => {
                        self.remove_routed(id, db, workers).await
                    }
                    Some(id) => self.routed(id, action, opts, db).await,
                    None => Err(e),
                }
            }
            Ok(result) if action == Action::Remove => {
                if opts.volumes && opts.allow {
                    let outcome = if !rows(&result["failed_volumes"]).is_empty()
                        || !rows(&result["replaced_volumes"]).is_empty()
                    {
                        "partial"
                    } else if !rows(&result["deleted_volumes"]).is_empty() {
                        "deleted"
                    } else {
                        "none_deleted"
                    };
                    db.audits.push(json!({"action":"delete_critical_volumes","worker_id":self.id,"slug":self.slug,"outcome":outcome}));
                }
                db.drop_record(workers, self.slug, Some(self.id));
                db.removed(self.worker, self.id, self.slug);
                if result["proxied_error"].as_str().is_none_or(str::is_empty) {
                    db.copies.retain(|c| !self.matching(c));
                }
                Ok(result)
            }
            other => other,
        };
        let unanswered = matches!(action, Action::Start | Action::Restart)
            && result.as_ref().is_err_and(|e| e.status == 504);
        if action != Action::Logs && (result.is_ok() || unanswered) {
            db.health_events.push(event)
        }
        result
    }
}
