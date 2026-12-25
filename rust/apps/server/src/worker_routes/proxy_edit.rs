//! Edit a proxy without reusing a stored secret at a different destination.
use super::*;
use crate::action_routes::routed::{Proxy, proxy};
use chrono::Utc;
use rusqlite::params;
const SECRETS: [&str; 4] = ["username", "password", "auth_key", "wg_config"];
fn string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        v => v.to_string(),
    }
}
fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.),
        Value::String(s) => !s.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Array(a) => !a.is_empty(),
    }
}
fn number(v: &Value) -> Option<i64> {
    crate::s6a_support::py_int(v)
}
fn define(old: &Value, body: &Value, lang: &str) -> Result<Value, ApiError> {
    let bad = |name: &str| {
        error(
            StatusCode::BAD_REQUEST,
            lang,
            &format!("err.proxies.{name}"),
        )
    };
    let field = |k: &str| body.get(k).unwrap_or(&old[k]);
    let clean = |k: &str| string(field(k)).trim().to_string();
    let name: String = clean("name").chars().take(80).collect();
    if name.is_empty() {
        return Err(bad("give_proxy_name"));
    }
    let kind = clean("kind").to_ascii_lowercase();
    if !matches!(kind.as_str(), "http" | "socks5" | "wireguard" | "tailscale") {
        return Err(bad("type_must_socks5_http_tailscale"));
    }
    let mut out =
        json!({"name":name,"kind":kind,"exit_node":"","login_server":"","port":0,"host":""});
    let mut kept = Vec::new();
    for k in SECRETS {
        let value = if truth(&body[format!("clear_{k}")]) {
            String::new()
        } else if !body[k].is_null() && body[k] != "" {
            string(&body[k])
        } else {
            if text(&old[k]).is_some() {
                kept.push(k)
            }
            string(&old[k])
        };
        out[k] = json!(value);
    }
    match kind.as_str() {
        "tailscale" => {
            let exit = clean("exit_node");
            let server = clean("login_server");
            if !truth(&out["auth_key"]) {
                return Err(bad("tailscale_proxy_needs_auth_key"));
            }
            if !regex::Regex::new(r"^[A-Za-z0-9._:-]{1,253}$")
                .unwrap()
                .is_match(&exit)
            {
                return Err(bad("give_exit_node_s_tailscale"));
            }
            if !server.is_empty()
                && !regex::Regex::new(
                    r"^https://[A-Za-z0-9.-]{1,253}(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$",
                )
                .unwrap()
                .is_match(&server)
            {
                return Err(bad("login_server_must_https_url"));
            }
            out["exit_node"] = json!(exit);
            out["login_server"] = json!(server);
            for k in ["username", "password", "wg_config"] {
                out[k] = json!("")
            }
            if kept.contains(&"auth_key") && server != text(&old["login_server"]).unwrap_or("") {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    tr(
                        lang,
                        "err.proxies.login_server_changed_type_again",
                        json!({"what":tr(lang,"proxies.secret.auth_key",Value::Null)}),
                    ),
                ));
            }
        }
        "wireguard" => {
            let raw = text(&out["wg_config"]).ok_or_else(|| bad("wireguard_needs_file"))?;
            let (_, wg) = wireguard::parse(raw, lang)?;
            for k in ["host", "port", "wg"] {
                out[k] = wg[k].clone()
            }
            for k in ["username", "password", "auth_key"] {
                out[k] = json!("")
            }
        }
        _ => {
            let host = clean("host");
            if !wireguard::valid_host(&host) {
                return Err(bad("host_must_host_name_ipv4"));
            }
            let port = number(field("port"))
                .filter(|n| (1..=65535).contains(n))
                .ok_or_else(|| bad("port_must_between_1_65535"))?;
            kept.retain(|&k| matches!(k, "username" | "password"));
            if !kept.is_empty()
                && (!host.eq_ignore_ascii_case(text(&old["host"]).unwrap_or(""))
                    || number(&old["port"]) != Some(port))
            {
                let labels = |prefix: &str| {
                    kept.iter()
                        .map(|&k| {
                            tr(
                                lang,
                                &format!(
                                    "{prefix}{}",
                                    if k == "username" { "user" } else { "password" }
                                ),
                                Value::Null,
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" and ")
                };
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    tr(
                        lang,
                        "err.proxies.host_changed_type_again",
                        json!({"what":labels("proxies.secret."),"remove":labels("fleet.proxy.clear_"),"n":kept.len()}),
                    ),
                ));
            }
            out["host"] = json!(host);
            out["port"] = json!(port);
            out["auth_key"] = json!("");
            out["wg_config"] = json!("");
        }
    }
    out["rotating"] = json!(truth(field("rotating")));
    let cap = field("cap_gb");
    let cap_off = match cap {
        Value::Null => true,
        Value::String(s) => s.is_empty() || s == "0",
        v => crate::s6a_support::py_is_zero(v),
    };
    out["cap_gb"] = if !cap_off {
        let gb =
            crate::s6a_support::py_float(cap).ok_or_else(|| bad("traffic_cap_number_gb_empty"))?;
        if !(0.001..=1_000_000.).contains(&gb) {
            return Err(bad("traffic_cap_must_between_0"));
        }
        json!(gb)
    } else {
        Value::Null
    };
    let pct = field("cap_threshold_pct");
    let pct = if truth(pct) {
        number(pct).ok_or_else(|| bad("stop_threshold_percentage"))?
    } else {
        90
    };
    if !(10..=100).contains(&pct) {
        return Err(bad("stop_threshold_must_between_10"));
    }
    out["cap_threshold_pct"] = json!(pct);
    let day = field("reset_day");
    let day_off = match day {
        Value::Null => true,
        Value::String(s) => s.is_empty() || s == "0",
        v => crate::s6a_support::py_is_zero(v),
    };
    out["reset_day"] = if !day_off {
        let n = number(day).ok_or_else(|| bad("reset_day_day_month"))?;
        if !(1..=28).contains(&n) {
            return Err(bad("reset_day_must_between_1"));
        }
        json!(n)
    } else {
        Value::Null
    };
    Ok(out)
}
fn cap_bytes(d: &Value) -> Option<i64> {
    d["cap_gb"].as_f64().map(|n| (n * 1e9) as i64)
}
fn adjust(before: &Value, after: &Value, state: &mut Value) -> bool {
    let today = Utc::now().date_naive();
    let capped = truth(&state["capped_at"]);
    let pct = after["cap_threshold_pct"].as_i64().unwrap_or(90);
    let cap = cap_bytes(after);
    if cap.is_some() && cap_bytes(before).is_none() {
        state["period_start"] = json!(today.to_string());
        state["used_bytes"] = json!(0);
    } else if !capped {
        return false;
    } else if let Some(limit) = cap
        && number(&state["used_bytes"]).unwrap_or(0) >= limit * pct / 100
    {
        if ["cap_gb", "cap_threshold_pct", "reset_day", "name"]
            .iter()
            .any(|&k| before[k] != after[k])
        {
            let tail = after["reset_day"]
                .as_i64()
                .map(|n| format!("it resets on day {n} of the month"))
                .unwrap_or_else(|| "reset it by hand to start the copies again".into());
            state["cap_reason"] = json!(format!(
                "{} reached {pct}% of its {} GB cap on {today}; {tail}",
                string(&after["name"]),
                readings::general(limit as f64 / 1e9)
            ));
        }
        return false;
    }
    if let Some(obj) = state.as_object_mut() {
        obj.remove("cap_reason");
        obj.remove("capped_at");
    }
    capped
}
fn view(store: &ServerStore, p: Proxy) -> Reply {
    let d = &p.definition;
    let s = &p.state;
    let copies=store.with_connection(|c|->rusqlite::Result<Vec<_>>{
        let mut stmt=c.prepare("SELECT worker_id,slug,stopped_by_cap,removing_since,acknowledged FROM proxied_copies WHERE proxy_id=? ORDER BY worker_id,slug")?;
        stmt.query_map([p.id],|r|Ok(json!({"worker_id":r.get::<_,i64>(0)?,"slug":r.get::<_,String>(1)?,"stopped_by_cap":r.get::<_,bool>(2)?,"removing":r.get::<_,Option<String>>(3)?.is_some(),"acknowledged":rows(&decoded(&r.get::<_,String>(4)?))})))?.collect()
    }).map_err(internal)?;
    let mut out = json!({"id":p.id,"copies":copies,"secrets":{},"cap":{"enabled":cap_bytes(d).is_some(),"cap_bytes":cap_bytes(d),"threshold_pct":d["cap_threshold_pct"],"reset_day":d["reset_day"],"used_bytes":number(&s["used_bytes"]).unwrap_or(0),"period_start":s["period_start"],"capped_at":s["capped_at"],"cap_reason":s["cap_reason"]}});
    for k in SECRETS {
        out["secrets"][k] = json!(truth(&d[k]))
    }
    for k in [
        "name",
        "kind",
        "host",
        "port",
        "exit_node",
        "login_server",
        "rotating",
        "wg",
    ] {
        out[k] = d[k].clone()
    }
    for k in [
        "last_exit_ip",
        "last_country",
        "last_checked_at",
        "last_test",
    ] {
        out[k] = s[k].clone()
    }
    Ok(Json(out))
}
fn private(d: &Value, lang: &str) -> Option<String> {
    if d["kind"] != "wireguard" {
        return None;
    }
    wireguard::parse(text(&d["wg_config"])?, lang)
        .ok()
        .map(|(k, _)| k)
}
pub(super) async fn edit(
    State(api): State<Shared>,
    fleet: Option<axum::Extension<cashpilot_server_jobs::FleetHealthState>>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let fleet = fleet.map(|axum::Extension(f)| f);
    crate::detached::spawn(edit_inner(api, fleet, raw, headers, bytes))
        .await
        .map_err(internal)?
}
async fn edit_inner(
    api: Shared,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    raw: String,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let id = integer(&raw, "path", "proxy_id")?;
    let lang = resolve_locale(&headers);
    let store = api.store();
    let _guard = api.proxies.lock(id).await;
    let current = proxy(store, id, lang)?;
    let body: Value = serde_json::from_slice(&bytes)
        .map_err(|_| error(StatusCode::BAD_REQUEST, lang, "api.send_proxy_json_object"))?;
    let d = define(&current.definition, &body, lang)?;
    let new = private(&d, lang);
    let old = private(&current.definition, lang);
    let enc = store
        .fernet()
        .encrypt_value(&d.to_string())
        .map_err(internal)?;
    let release=store.with_connection_mut(|c|->Result<bool,ApiError>{
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(internal)?;
        let conflicts=|key|error(StatusCode::CONFLICT,lang,key);
        let tunnels=tx.query_row("SELECT count(*) FROM (SELECT DISTINCT worker_id, CASE WHEN runs_alone=1 THEN slug ELSE '' END FROM proxied_copies WHERE proxy_id=?)",[id],|r|r.get::<_,i64>(0)).map_err(internal)?;
        if old.is_some()&&old!=new&&tunnels>0{return Err(conflicts("api.wireguard_key_in_use"))}
        if let Some(key)=new{
            if current.definition["kind"]!="wireguard"&&tunnels>1{return Err(conflicts("api.wireguard_one_tunnel_edit"))}
            let mut stmt=tx.prepare("SELECT id,definition_encrypted FROM proxies WHERE id!=?").map_err(internal)?;
            let mut q=stmt.query([id]).map_err(internal)?;
            while let Some(row)=q.next().map_err(internal)?{
                let other_id=row.get::<_,i64>(0).map_err(internal)?;
                let other=decoded(&store.fernet().decrypt_value(&row.get::<_,String>(1).map_err(internal)?).map_err(internal)?);
                if private(&other,lang).is_some_and(|v|secrets::constant_time_eq(v.as_bytes(),key.as_bytes())){
                    let name=text(&other["name"]).map(str::to_owned).unwrap_or_else(||format!("#{other_id}"));
                    return Err(ApiError::new(StatusCode::CONFLICT,tr(lang,"api.wireguard_file_in_use",json!({"proxy":name}))))
                }
            }
        }
        let mut state=decoded(&tx.query_row("SELECT state FROM proxies WHERE id=?",[id],|r|r.get::<_,String>(0)).map_err(internal)?);
        if !state.is_object(){state=json!({})}
        let release=adjust(&current.definition,&d,&mut state);
        tx.execute("UPDATE proxies SET definition_encrypted=?,state=? WHERE id=?",params![enc,state.to_string(),id]).map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok(release)
    })?;
    drop(_guard);
    if release {
        super::proxy::release(&api, id, lang, fleet.as_ref()).await?;
    }
    view(store, proxy(store, id, lang)?)
}
