//! Fleet and proxy egress visibility, IP scoring, network table and node earnings.
use crate::{
    ip_checks::{Checks, Settings},
    live_routes::load_catalog,
    outside::Client,
    stored_json,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_fleet_summary_api::egress::quality;
use cashpilot_server_auth::{GuardDeferred, Principal, Role, request_messages};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    sync::{Arc, LazyLock},
};
type Ctx = Arc<Checks>;
type Error = (StatusCode, Json<Value>);
type Answer = Result<Json<Value>, Error>;
fn error(code: StatusCode, detail: impl Into<Value>) -> Error {
    (code, Json(json!({"detail":detail.into()})))
}
fn failed<T>(_: T) -> Error {
    error(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn public(v: &Value) -> Option<String> {
    static EXCLUDED: LazyLock<Vec<ipnet::IpNet>> = LazyLock::new(|| {
        [
            "0.0.0.0/8",
            "10.0.0.0/8",
            "100.64.0.0/10",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "172.16.0.0/12",
            "192.0.0.0/24",
            "192.0.2.0/24",
            "192.88.99.0/24",
            "192.168.0.0/16",
            "198.18.0.0/15",
            "198.51.100.0/24",
            "203.0.113.0/24",
            "224.0.0.0/3",
            "::/128",
            "::1/128",
            "64:ff9b::/96",
            "64:ff9b:1::/48",
            "100::/64",
            "2001::/23",
            "2001:db8::/32",
            "2002::/16",
            "3fff::/20",
            "fc00::/7",
            "fe80::/10",
            "fec0::/10",
            "ff00::/8",
        ]
        .iter()
        .map(|n| n.parse().unwrap())
        .collect()
    });
    let mut ip = s(v).trim().parse::<IpAddr>().ok()?;
    if let IpAddr::V6(v6) = ip
        && let Some(v4) = v6.to_ipv4()
    {
        ip = IpAddr::V4(v4)
    }
    (!EXCLUDED.iter().any(|net| net.contains(&ip))).then(|| ip.to_string())
}
struct Worker {
    row: Value,
    info: Value,
    containers: Value,
    apps: Value,
    ip: Option<String>,
    phone: bool,
}
fn workers(ctx: &Checks) -> Result<Vec<Worker>, Error> {
    ctx.store
        .with_connection(|db| -> rusqlite::Result<_> {
            let mut stmt = db.prepare(
                "SELECT id,client_id,name,system_info,containers,apps FROM workers ORDER BY name",
            )?;
            stmt.query_map([], |r| {
                let info =
                    stored_json::object(&r.get::<_, String>(3)?).unwrap_or_else(|| json!({}));
                let phone = info["device_type"] == "android"
                    || s(&info["os"]).trim().eq_ignore_ascii_case("android");
                Ok(Worker {
                    row: json!({
                        "id":r.get::<_,i64>(0)?,
                        "client_id":r.get::<_,Option<String>>(1)?,
                        "name":r.get::<_,String>(2)?
                    }),
                    phone,
                    ip: public(&info["egress_ip"]),
                    info,
                    containers: stored_json::array(&r.get::<_, String>(4)?)
                        .unwrap_or_else(|| json!([])),
                    apps: stored_json::array(&r.get::<_, String>(5)?).unwrap_or_else(|| json!([])),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(failed)
}
fn worker_name(w: &Worker) -> String {
    let name = s(&w.row["name"]);
    if name.is_empty() {
        w.row["id"].to_string()
    } else {
        name.to_owned()
    }
}
fn hint<'a>(members: impl Iterator<Item = &'a Worker>) -> &'static str {
    let mut found = "unknown";
    for w in members {
        let v = match s(&w.info["egress_network_type"])
            .trim()
            .to_lowercase()
            .as_str()
        {
            "hosting" => "hosting",
            "residential" => "residential",
            _ => continue,
        };
        if found != "unknown" && found != v {
            return "unknown";
        }
        found = v
    }
    found
}
fn groups_of(workers: &[Worker]) -> BTreeMap<Option<String>, Vec<&Worker>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for w in workers {
        groups.entry(w.ip.clone()).or_default().push(w)
    }
    groups
}
async fn groups(
    State(ctx): State<Ctx>,
    deferred: Option<Extension<GuardDeferred>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Answer {
    let custom = match q
        .get("check_ip_quality")
        .map(|v| v.to_lowercase())
        .as_deref()
    {
        None | Some("false" | "0" | "off" | "no" | "n" | "f") => false,
        Some("true" | "1" | "on" | "yes" | "y" | "t") => true,
        Some(_) => {
            return Err(error(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!([{"loc":["query","check_ip_quality"],"type":"bool_parsing","msg":"Input should be a valid boolean, unable to interpret input","input":q["check_ip_quality"]}]),
            ));
        }
    };
    if deferred.is_some() {
        return Ok(Json(json!({})));
    }
    let workers = workers(&ctx)?;
    let config = ctx.store.get_all_config().map_err(failed)?;
    let mut groups: Vec<_> = groups_of(&workers).into_iter().collect();
    groups.sort_by_key(|(ip, w)| (ip.is_none(), Reverse(w.len()), ip.clone()));
    let (mut shared, mut unknown) = (0, 0);
    let mut out = vec![];
    for (ip, members) in groups {
        let kind = if ip.is_some() {
            hint(members.iter().copied())
        } else {
            "unknown"
        };
        let checked = if let Some(ip) = &ip
            && members.iter().any(|w| !w.phone)
        {
            ctx.score(
                ip,
                hint(members.iter().copied().filter(|w| !w.phone)),
                &config,
                true,
                false,
                custom,
            )
            .map_err(failed)?
        } else {
            Value::Null
        };
        let multiple = ip.is_some() && members.len() > 1;
        if multiple {
            shared += 1
        }
        if ip.is_none() {
            unknown += members.len()
        }
        let legacy = quality(
            &checked,
            if ctx.mode(&config) == "off" {
                "unknown"
            } else {
                kind
            },
        );
        out.push(json!({
            "egress_ip":ip, "known":ip.is_some(), "network_type":kind, "shared":multiple,
            "worker_count":members.len(), "workers":members.iter().map(|w|&w.row).collect::<Vec<_>>(),
            "ip_quality":legacy, "ip_score":checked
        }));
    }
    Ok(Json(
        json!({"groups":out,"shared_groups":shared,"undetermined":unknown}),
    ))
}
struct Proxy {
    id: i64,
    def: Value,
    state: Value,
    ip: Option<String>,
    rotating: bool,
}
fn proxies(ctx: &Checks) -> Result<Vec<Proxy>, Error> {
    ctx.store
        .with_connection(|db| -> rusqlite::Result<_> {
            let mut stmt =
                db.prepare("SELECT id,definition_encrypted,state FROM proxies ORDER BY id")?;
            let mut rows = stmt.query([])?;
            let mut out = vec![];
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let Some(def) =
                    stored_json::encrypted_object(&ctx.store, &row.get::<_, String>(1)?)
                else {
                    eprintln!("Skipping unreadable proxy {id}");
                    continue;
                };
                let state =
                    stored_json::object(&row.get::<_, String>(2)?).unwrap_or_else(|| json!({}));
                let rotating = def["rotating"] == true;
                let ip = public(
                    &state[if rotating {
                        "last_test_exit_ip"
                    } else {
                        "last_exit_ip"
                    }],
                );
                out.push(Proxy {
                    id,
                    def,
                    state,
                    ip,
                    rotating,
                })
            }
            Ok(out)
        })
        .map_err(failed)
}
fn lines(workers: &[Worker], ip: &str) -> Vec<Value> {
    workers
        .iter()
        .filter(|w| w.ip.as_deref() == Some(ip))
        .map(|w| json!({"worker_id":w.row["id"],"worker_name":worker_name(w)}))
        .collect()
}
fn slug(v: &Value) -> &str {
    v["slug"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| s(&v["service"]))
}
fn exits(workers: &[Worker], rotating: &BTreeSet<i64>) -> Vec<Value> {
    let mut groups = BTreeMap::<String, Vec<Value>>::new();
    let mut unknown = vec![];
    let mut rotate = vec![];
    for w in workers {
        for e in items(&w.info["proxied"]).filter(|v| v["status"] == "running") {
            let member = json!({"worker_id":w.row["id"],"worker_name":w.row["name"],"slug":slug(e),"proxy_id":e["proxy_id"]});
            if e["proxy_id"]
                .as_i64()
                .is_some_and(|id| rotating.contains(&id))
            {
                rotate.push(member)
            } else if let Some(ip) = public(&e["exit_ip"]) {
                groups.entry(ip).or_default().push(member)
            } else {
                unknown.push(member)
            }
        }
    }
    let mut out = vec![];
    for (ip, members) in groups {
        let mut clashes = vec![];
        for service in members.iter().map(slug).collect::<BTreeSet<_>>() {
            let mut sources = vec![];
            for w in workers {
                let src = |id: &Value| json!({"worker_id":w.row["id"],"worker_name":worker_name(w),"proxy_id":id});
                if w.ip.as_ref() == Some(&ip)
                    && (items(&w.containers).any(|c| {
                        slug(c) == service && s(&c["status"]).eq_ignore_ascii_case("running")
                    }) || items(&w.apps)
                        .any(|app| slug(app) == service && app["running"] == true))
                {
                    sources.push(src(&Value::Null))
                }
                for e in items(&w.info["proxied"]) {
                    if e["status"] == "running"
                        && slug(e) == service
                        && public(&e["exit_ip"]).as_ref() == Some(&ip)
                    {
                        sources.push(src(&e["proxy_id"]))
                    }
                }
            }
            if sources.len() > 1 {
                clashes.push(json!({"slug":service,"sources":sources}))
            }
        }
        out.push(json!({"exit_ip":ip,"known":true,"shared":members.len()>1,"lines":lines(workers,&ip),"members":members,"clashes":clashes}));
    }
    out.sort_by_key(|v| Reverse(items(&v["members"]).count()));
    if !rotate.is_empty() {
        out.push(
            json!({"exit_ip":null,"known":false,"rotating":true,"members":rotate,"shared":false}),
        )
    }
    if !unknown.is_empty() {
        out.push(json!({"exit_ip":null,"known":false,"members":unknown,"shared":false}))
    }
    out
}
// Only the public fields of the encrypted proxy definition may leave this route.
// In particular, a WireGuard summary is distinct from the configuration file.
fn proxy_view(p: &Proxy, copies: Vec<Value>) -> Value {
    let d = &p.def;
    let state = &p.state;
    let mut secrets = json!({});
    for name in ["username", "password", "auth_key", "wg_config"] {
        secrets[name] = json!(!s(&d[name]).is_empty());
    }
    let wg = if d["kind"] == "wireguard" {
        let mut summary = json!({});
        for name in ["endpoint", "address", "dns", "mtu", "peer"] {
            if let Some(value) = d["wg"].get(name) {
                summary[name] = if name == "peer" {
                    json!(s(value).chars().take(8).collect::<String>())
                } else {
                    value.clone()
                };
            }
        }
        summary
    } else {
        Value::Null
    };
    let bytes = d["cap_gb"]
        .as_f64()
        .filter(|v| *v > 0.)
        .map(|v| (v * 1e9) as i64);
    json!({
        "id":p.id, "name":s(&d["name"]), "kind":s(&d["kind"]),
        "host":s(&d["host"]), "port":d["port"].as_i64().unwrap_or(0),
        "exit_node":s(&d["exit_node"]), "login_server":s(&d["login_server"]),
        "wg":wg, "rotating":p.rotating, "secrets":secrets, "copies":copies,
        "cap":{
            "enabled":bytes.is_some(), "cap_bytes":bytes,
            "threshold_pct":d["cap_threshold_pct"].as_i64().filter(|v|*v!=0).unwrap_or(90),
            "reset_day":d["reset_day"], "used_bytes":state["used_bytes"].as_i64().unwrap_or(0),
            "period_start":state["period_start"], "capped_at":state["capped_at"],
            "cap_reason":state["cap_reason"]
        },
        "last_exit_ip":state["last_exit_ip"], "last_country":state["last_country"],
        "last_checked_at":state["last_checked_at"], "last_test":state["last_test"]
    })
}
async fn inventory(State(ctx): State<Ctx>) -> Answer {
    let workers = workers(&ctx)?;
    let config = ctx.store.get_all_config().map_err(failed)?;
    let all = proxies(&ctx)?;
    let rotating = all.iter().filter(|p| p.rotating).map(|p| p.id).collect();
    let mut views = vec![];
    for p in all {
        let copies = ctx
            .store
            .with_connection(|db| -> rusqlite::Result<Vec<_>> {
                let mut stmt = db.prepare(
                    "SELECT worker_id,slug,stopped_by_cap,removing_since,acknowledged
                 FROM proxied_copies WHERE proxy_id=? ORDER BY worker_id,slug",
                )?;
                stmt.query_map([p.id], |r| {
                    let since = r.get::<_, Option<String>>(3)?;
                    let acknowledged = r.get::<_, String>(4)?;
                    Ok(json!({
                        "worker_id":r.get::<_,i64>(0)?,
                        "slug":r.get::<_,String>(1)?,
                        "stopped_by_cap":r.get::<_,bool>(2)?,
                        "removing":since.is_some_and(|v|!v.is_empty()),
                        "acknowledged":stored_json::array(&acknowledged).unwrap_or_else(|| json!([]))
                    }))
                })?
                .collect()
            })
            .map_err(failed)?;
        let mut v = proxy_view(&p, copies);
        v["same_as_lines"] = json!(
            p.ip.as_deref()
                .filter(|_| !p.rotating)
                .map(|ip| lines(&workers, ip))
                .unwrap_or_default()
        );
        let score = if let Some(ip) = p.ip {
            ctx.score(&ip, "unknown", &config, !p.rotating, false, false)
                .map_err(failed)?
        } else {
            Value::Null
        };
        v["ip_quality"] = quality(&score, "unknown");
        v["ip_score"] = score;
        views.push(v)
    }
    let ips: BTreeMap<_, _> = workers
        .iter()
        .map(|w| (w.row["id"].to_string(), &w.ip))
        .collect();
    Ok(Json(
        json!({"proxies":views,"exits":exits(&workers,&rotating),"box_ips":ips}),
    ))
}
async fn scores(
    State(ctx): State<Ctx>,
    user: Option<Extension<Principal>>,
    deferred: Option<Extension<GuardDeferred>>,
    req: Request,
) -> Response {
    match scores_inner(ctx, user, deferred, req).await {
        Ok(resp) => resp,
        Err(resp) => resp,
    }
}

async fn scores_inner(
    ctx: Ctx,
    user: Option<Extension<Principal>>,
    deferred: Option<Extension<GuardDeferred>>,
    req: Request,
) -> Result<Response, Response> {
    use crate::pycompat;
    let msgs = request_messages(req.headers());
    let refresh_ip = if req.method() == axum::http::Method::POST {
        let headers = req.headers().clone();
        let bytes = axum::body::to_bytes(req.into_body(), 2 * 1024 * 1024)
            .await
            .map_err(|_| {
                error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large").into_response()
            })?;
        let mut errs = pycompat::Errors::new();
        let dict = match pycompat::json_body(&headers, &bytes, &mut errs) {
            pycompat::Body::Object(d) => d,
            pycompat::Body::Invalid => return Err(errs.into_response()),
            pycompat::Body::Reject(resp) => return Err(resp),
        };
        let model = pycompat::Model::new(&dict);
        let ip = model.str("ip", &mut errs);
        if !errs.is_empty() {
            return Err(errs.into_response());
        }
        if deferred.is_some() {
            return Ok(Json(json!({})).into_response());
        }
        Some(json!(ip.unwrap_or_default()))
    } else {
        if deferred.is_some() {
            return Ok(Json(json!({})).into_response());
        }
        None
    };
    let Some(Extension(user)) = user else {
        return Err(error(StatusCode::UNAUTHORIZED, "Not authenticated").into_response());
    };
    let mut known = BTreeMap::new();
    for (ip, members) in groups_of(&workers(&ctx).map_err(IntoResponse::into_response)?) {
        if let Some(ip) = ip
            && members.iter().any(|w| !w.phone)
        {
            known.insert(ip, (hint(members.into_iter().filter(|w| !w.phone)), true));
        }
    }
    if user.role == Role::Owner {
        for p in proxies(&ctx).map_err(IntoResponse::into_response)? {
            if let Some(ip) = p.ip {
                known.entry(ip).or_insert(("unknown", false)).1 |= !p.rotating
            }
        }
    }
    let cfg = ctx
        .store
        .get_all_config()
        .map_err(|e| failed(e).into_response())?;
    if let Some(ip_val) = refresh_ip {
        let (ip, (hint, _)) = public(&ip_val)
            .and_then(|ip| known.get_key_value(&ip))
            .ok_or_else(|| {
                error(
                    StatusCode::NOT_FOUND,
                    msgs.t("api.ipq.unknown_egress", &Value::Null),
                )
                .into_response()
            })?;
        return Ok(Json(
            ctx.score(ip, hint, &cfg, true, true, false)
                .map_err(|e| failed(e).into_response())?,
        )
        .into_response());
    }
    let mut result = json!({});
    for (ip, (hint, refresh)) in known {
        result[&ip] = ctx
            .score(&ip, hint, &cfg, refresh, false, false)
            .map_err(|e| failed(e).into_response())?
    }
    Ok(Json(json!({"scores":result,"mode":ctx.mode(&cfg)})).into_response())
}
async fn checks(State(ctx): State<Ctx>) -> Answer {
    let config = ctx.store.get_all_config().map_err(failed)?;
    Ok(Json(ctx.status(&config).map_err(failed)?))
}
async fn refresh(State(ctx): State<Ctx>, headers: axum::http::HeaderMap) -> Answer {
    let msgs = request_messages(&headers);
    let url = ctx.settings.asn_url.clone();
    if url.is_empty() {
        return Err(error(
            StatusCode::CONFLICT,
            msgs.t("api.download_disabled_cashpilot_activity_asn", &Value::Null),
        ));
    }
    let guard = cashpilot_server_jobs::jobs::ip_checks::shared_ipgeo_lock()
        .try_lock_owned()
        .map_err(|_| {
            error(
                StatusCode::CONFLICT,
                msgs.t("api.download_already_running", &Value::Null),
            )
        })?;
    let problem = || {
        error(
            StatusCode::BAD_GATEWAY,
            msgs.t("api.network_table_could_not_downloaded", &Value::Null),
        )
    };
    let job = crate::detached::spawn(async move {
        let _guard = guard;
        let bytes = ctx.client.download(&url).await.map_err(|_| ())?;
        let path = ctx.dir.join("ipgeo.sqlite");
        tokio::task::spawn_blocking(move || {
            cashpilot_server_jobs::jobs::ip_checks::build_ipgeo_from_gzip(&bytes, &path, None)
        })
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
        Ok::<Value, ()>(ctx.asn_status())
    });
    match job.await {
        Ok(Ok(status)) => Ok(Json(status)),
        _ => Err(problem()),
    }
}
fn can_query_nodes(slug: &str, declared: bool, config: &BTreeMap<String, String>) -> bool {
    declared
        && cashpilot_collectors_live::has_credentials(slug, config)
        && cashpilot_collectors_live::providers::node_provider(slug).is_some()
}

#[test]
fn declared_breakdown_needs_a_collector_implementation() {
    let config = BTreeMap::from([
        ("honeygain_email".into(), "owner@example.invalid".into()),
        ("honeygain_password".into(), "fixture".into()),
    ]);
    assert!(cashpilot_collectors_live::has_credentials(
        "honeygain",
        &config
    ));
    assert!(!can_query_nodes("honeygain", true, &config));
    assert!(!can_query_nodes("without-collector", true, &config));
}

async fn nodes(State(ctx): State<Ctx>, Path(slug): Path<String>) -> Answer {
    let config = ctx.store.get_all_config().map_err(failed)?;
    let declared = load_catalog()
        .get(&slug)
        .is_some_and(|svc| svc.data()["collector"]["per_node_earnings"] == true);
    if can_query_nodes(&slug, declared, &config) {
        return Ok(Json(Value::Array(
            ctx.client.nodes(&slug, &config).await.map_err(failed)?,
        )));
    }
    Ok(Json(json!([])))
}
pub fn routes(
    store: Arc<ServerStore>,
    fixed: Option<DateTime<Utc>>,
    client: Arc<dyn Client>,
    settings: Settings,
) -> Router {
    Router::new()
        .route("/api/proxies", get(inventory))
        .route("/api/fleet/egress-groups", get(groups))
        .route("/api/services/{slug}/per-node-earnings", get(nodes))
        .route("/api/activity/asn/refresh", post(refresh))
        .route("/api/ip-checks", get(checks))
        .route("/api/ip-scores", get(scores))
        .route("/api/ip-scores/refresh", post(scores))
        .with_state(Arc::new(Checks::new(store, fixed, client, settings)))
}
