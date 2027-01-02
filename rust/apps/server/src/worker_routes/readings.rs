use super::*;
use cashpilot_collectors_live as collectors;
use chrono::Utc;
use rusqlite::params;

fn running(c: &Value) -> bool {
    text(&c["status"]).is_some_and(|s| s.eq_ignore_ascii_case("running"))
}

fn advertised_host(address: &str) -> &str {
    let address = address.trim();
    if let Some(v6) = address.strip_prefix('[') {
        return v6.split(']').next().unwrap_or_default().trim();
    }
    if let Some((name, port)) = address.split_once(':')
        && !name.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        return name.trim();
    }
    address
}

fn valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn is_definitive_dns_miss(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(11001 | 11004)) {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    if msg.contains("temporary") || msg.contains("try again") || msg.contains("timed out") {
        return false;
    }
    msg.contains("nodename nor servname")
        || msg.contains("name or service not known")
        || msg.contains("name does not resolve")
        || msg.contains("no address associated with hostname")
        || msg.contains("no such host")
        || msg.contains("not known")
}

const RESOLVE_CACHE_TTL: Duration = Duration::from_secs(60);
const RESOLVE_CACHE_MAX: usize = 256;

type ResolveEntry = (std::time::Instant, Option<Vec<String>>);

#[derive(Default)]
struct ResolveCache(Mutex<HashMap<String, ResolveEntry>>);

impl ResolveCache {
    fn get(&self, host: &str, now: std::time::Instant) -> Option<Option<Vec<String>>> {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (stamp, entry) = guard.get(host)?;
        if now.saturating_duration_since(*stamp) < RESOLVE_CACHE_TTL {
            Some(entry.clone())
        } else {
            None
        }
    }

    fn insert(&self, host: String, now: std::time::Instant, result: Option<Vec<String>>) {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, (stamp, _)| now.saturating_duration_since(*stamp) < RESOLVE_CACHE_TTL);
        while guard.len() >= RESOLVE_CACHE_MAX {
            let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, (stamp, _))| *stamp)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            guard.remove(&oldest);
        }
        guard.insert(host, (now, result));
    }
}

fn shared_resolve_cache() -> &'static ResolveCache {
    static CACHE: std::sync::OnceLock<ResolveCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(ResolveCache::default)
}

async fn resolve_advertised_host_cached<F, Fut>(
    containers: &[Value],
    egress: &Value,
    wid: Option<i64>,
    cache: &ResolveCache,
    now: std::time::Instant,
    lookup: F,
) -> Value
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Result<Vec<std::net::IpAddr>, std::io::Error>, ()>>,
{
    let mut resolved = serde_json::Map::new();
    let Some(reported) = containers.iter().find(|c| {
        running(c)
            && c["_worker_id"]
                .as_i64()
                .is_some_and(|id| wid.is_none_or(|w| w == id))
            && text(&c["advertised_address"]).is_some()
    }) else {
        return Value::Object(resolved);
    };
    let Some(id) = reported["_worker_id"].as_i64() else {
        return Value::Object(resolved);
    };
    if text(&egress[id.to_string()]).is_none() {
        return Value::Object(resolved);
    }
    let Some(raw) = text(&reported["advertised_address"]) else {
        return Value::Object(resolved);
    };
    let host = advertised_host(raw);
    if host.parse::<std::net::IpAddr>().is_ok() || !valid_hostname(host) {
        return Value::Object(resolved);
    }
    if let Some(cached) = cache.get(host, now) {
        if let Some(ips) = cached {
            resolved.insert(host.to_owned(), json!(ips));
        }
        return Value::Object(resolved);
    }
    let result = match lookup(host.to_owned()).await {
        Ok(Ok(addrs)) => {
            let mut ips: Vec<String> = addrs.into_iter().map(|ip| ip.to_string()).collect();
            ips.sort();
            ips.dedup();
            Some(ips)
        }
        Ok(Err(err)) if is_definitive_dns_miss(&err) => Some(Vec::new()),
        Ok(Err(_)) | Err(()) => None,
    };
    cache.insert(host.to_owned(), now, result.clone());
    if let Some(ips) = result {
        resolved.insert(host.to_owned(), json!(ips));
    }
    Value::Object(resolved)
}

#[cfg(test)]
async fn resolve_advertised_host_with<F, Fut>(
    containers: &[Value],
    egress: &Value,
    wid: Option<i64>,
    lookup: F,
) -> Value
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Result<Vec<std::net::IpAddr>, std::io::Error>, ()>>,
{
    let cache = ResolveCache::default();
    resolve_advertised_host_cached(
        containers,
        egress,
        wid,
        &cache,
        std::time::Instant::now(),
        lookup,
    )
    .await
}

async fn resolve_advertised_host(containers: &[Value], egress: &Value, wid: Option<i64>) -> Value {
    resolve_advertised_host_cached(
        containers,
        egress,
        wid,
        shared_resolve_cache(),
        std::time::Instant::now(),
        |host| async move {
            match tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::lookup_host((host.as_str(), 0)),
            )
            .await
            {
                Ok(Ok(addrs)) => Ok(Ok(addrs.map(|a| a.ip()).collect())),
                Ok(Err(err)) => Ok(Err(err)),
                Err(_) => Err(()),
            }
        },
    )
    .await
}

pub(super) async fn producer(
    State(api): State<Shared>,
    Path(slug): Path<String>,
    Extension(WorkerId(wid)): Extension<WorkerId>,
    headers: HeaderMap,
) -> Reply {
    let lang = resolve_locale(&headers);
    crate::worker_proxy::validate_slug(&slug, lang)?;
    let svc = service(&slug, lang)?;
    let mut workers = list_workers(api.store());
    workers.sort_by(|a, b| a.name.cmp(&b.name));
    let mut egress = json!({});
    let mut containers = Vec::new();
    for w in workers.iter().filter(|w| w.status == "online") {
        egress[w.id.to_string()] = w.system_info["egress_ip"].clone();
        containers.extend(inventory(w).into_iter().filter(|c| c["slug"] == slug));
    }
    let has_collector = collectors::collector_args(&slug).is_some();
    let mut data =
        json!({"services":{slug.clone():svc},"now":Utc::now().timestamp(),"egress":egress});
    data["services"][&slug]["has_collector"] = json!(has_collector);
    if has_collector {
        let (step, balance_history) = api
            .store()
            .with_connection(|c| -> rusqlite::Result<_> {
                let step = cashpilot_account_history::prepare_lenient_cached(c)?;
                let mut stmt = c.prepare(
                    "WITH intervals AS (SELECT *, LEAD(effective) OVER (PARTITION BY stream ORDER BY effective) AS until \
                                        FROM account_rules), \
                     registered AS (SELECT e.*, COALESCE(r.canonical, CASE WHEN e.account_id = '' THEN 'legacy' ELSE a.id END) AS series \
                                    FROM earnings e JOIN source_accounts a USING(platform, source, account_id) \
                                    LEFT JOIN intervals r ON r.stream = a.id AND r.effective <= e.date AND (r.until IS NULL OR r.until > e.date) \
                                    WHERE e.platform = ?), \
                     ranked AS (SELECT *, ROW_NUMBER() OVER (PARTITION BY platform, series, date \
                                ORDER BY date DESC, CASE WHEN series = 'legacy' THEN id END DESC, \
                                         (source='server') DESC, (earned IS NOT NULL) DESC, source, account_id, id DESC) AS rn \
                                FROM registered) \
                     SELECT date, currency, fx_rate_usd \
                     FROM ranked WHERE rn = 1 AND date >= date('now', '-7 days') ORDER BY date, series",
                )?;
                let hist: Vec<Value> = stmt
                    .query_map([&slug], |r| {
                        Ok(json!({
                            "date": r.get::<_, String>(0)?,
                            "currency": r.get::<_, String>(1)?,
                            "fx_rate_usd": r.get::<_, Option<f64>>(2)?
                        }))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((step, hist))
            })
            .map_err(internal)?;
        // Compute reports and 7-day movement outside the shared SQLite connection lock.
        let cached = step.finish();
        let mut first_hist: std::collections::BTreeMap<(&str, &str), bool> =
            std::collections::BTreeMap::new();
        let mut hist_valid = true;
        for row in &balance_history {
            let Some(date) = row["date"].as_str() else {
                hist_valid = false;
                break;
            };
            let currency = row["currency"].as_str().unwrap_or("USD");
            let ok = currency.is_empty()
                || currency.eq_ignore_ascii_case("USD")
                || row["fx_rate_usd"].as_f64().is_some_and(|r| r != 0.0);
            first_hist.entry((date, currency)).or_insert(ok);
        }
        let movement: Option<bool> =
            if hist_valid && first_hist.len() >= 2 && first_hist.values().all(|&ok| ok) {
                let today_day = Utc::now().timestamp().div_euclid(86_400);
                let cutoff = today_day - 7;
                let earned_usd: f64 = cached
                    .report(&slug)
                    .map(|r| {
                        r.priced_spans
                            .iter()
                            .filter(|&&(since, day, _)| since >= cutoff && day >= cutoff)
                            .map(|&(_, _, amt)| amt)
                            .sum()
                    })
                    .unwrap_or(0.0);
                Some(earned_usd > 0.0)
            } else {
                None
            };
        data["movement"] = json!(movement);
        data["balance_history"] = json!(balance_history);
    }
    let docker = &svc["docker"];
    if containers.iter().any(running)
        && (!rows(&docker["health_signals"]).is_empty()
            || !rows(&svc["health_signals"]).is_empty()
            || docker["health_probe"].is_object())
        && let Some(id) = wid.or_else(|| containers.first()?["_worker_id"].as_i64())
        && let Ok(logs) = proxy_to_worker(
            api.store(),
            api.auth.bearer.fleet.as_ref(),
            id,
            Method::GET,
            &format!("/api/containers/{slug}/logs"),
            Some(&[("lines".into(), "200".into())]),
            None,
            None,
            lang,
            Duration::from_secs(30),
        )
        .await
    {
        data["logs"][id.to_string()][&slug] = logs["logs"].clone();
    }
    data["resolved"] = resolve_advertised_host(&containers, &data["egress"], wid).await;
    data["containers"] = Value::Array(containers);
    let mut verdict = cashpilot_readings_api::producer_state(
        &data,
        &slug,
        wid,
        &mut api.baselines.lock().unwrap(),
    )
    .ok_or_else(|| internal("no producer state"))?;
    if let Some(reasons) = verdict["reasons"].as_array_mut() {
        for reason in reasons {
            if let Some(s) = reason
                .as_str()
                .filter(|s| s.starts_with("This service has no collector,"))
            {
                *reason = json!(s.replace("CashPilot cannot", "CashPilotClub cannot"));
            }
        }
    }
    Ok(Json(verdict))
}

fn service(slug: &str, lang: &str) -> Result<&'static Value, ApiError> {
    load_catalog().get(slug).map(|s| s.data()).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            tr(lang, "api.unknown_service", json!({"slug":slug})),
        )
    })
}

fn address(spec: &Value, payout: &Value) -> Value {
    let Some(key) = text(&payout["address_env"]) else {
        return spec["wallet_address"].clone();
    };
    let env = spec
        .get("environment")
        .filter(|v| !v.is_null())
        .unwrap_or(&spec["env"]);
    let prefix = format!("{key}=");
    json!(
        env[key]
            .as_str()
            .or_else(|| rows(env)
                .iter()
                .find_map(|v| v.as_str()?.strip_prefix(&prefix)))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    )
}

pub(super) async fn registry(State(api): State<Shared>, headers: HeaderMap) -> Reply {
    let lang = resolve_locale(&headers);
    let store = api.store();
    let mut services = Vec::new();
    let mut readable = std::collections::HashSet::new();
    for s in load_catalog().services() {
        let mut svc = s.data().clone();
        let p = &svc["payout"];
        if (p["model"] == "external" && p["address_read"].is_object())
            || (p["model"] == "minted" && p["address_file"].is_object())
        {
            readable.insert(s.slug());
        }
        if rows(&svc["docker"]["env"])
            .iter()
            .any(|v| v["seed_file"].is_object())
        {
            svc["payout"]["recorded_address"] = json!(true);
        }
        services.push(svc);
    }
    let mut settings = json!({});
    if let Ok(config) = store.get_all_config() {
        for s in &services {
            if s["payout"]["address_source"] == "collector" {
                let key = format!("{}_address", s["slug"].as_str().unwrap_or_default());
                if let Some(address) = config.get(&key) {
                    settings[key] = json!(address)
                }
            }
        }
    } else {
        settings = Value::Null
    }
    let confirmations=store.with_connection(|c|->rusqlite::Result<Vec<_>>{
        let mut stmt=c.prepare("SELECT slug,worker_id,state_id,method,confirmed_at FROM state_backups")?;
        stmt.query_map([],|r|Ok(json!({"slug":r.get::<_,String>(0)?,"worker_id":r.get::<_,i64>(1)?,"state_id":r.get::<_,Option<String>>(2)?,"method":r.get::<_,String>(3)?,"confirmed_at":r.get::<_,String>(4)?})))?.collect()
    }).unwrap_or_default();
    let mut deployments = Vec::new();
    let mut legacy = HashMap::new();
    if store
        .with_connection(|c| -> rusqlite::Result<()> {
            let mut stmt =
                c.prepare("SELECT slug,status,spec_encrypted,container_id FROM deployments")?;
            let mut q = stmt.query([])?;
            while let Some(r) = q.next()? {
                let slug = r.get::<_, String>(0)?;
                let Some(svc) = load_catalog().get(&slug) else {
                    continue;
                };
                let spec = r
                    .get::<_, Option<String>>(2)?
                    .and_then(|s| store.fernet().decrypt_value(&s).ok())
                    .map(|s| decoded(&s))
                    .unwrap_or_default();
                let value = address(&spec, &svc.data()["payout"]);
                deployments.push(
                    json!({"slug":slug,"status":r.get::<_,Option<String>>(1)?,"address":value}),
                );
                if let Some(id) = r.get::<_, Option<String>>(3)?
                    && spec.is_object()
                {
                    legacy.insert(slug, (id, value));
                }
            }
            Ok(())
        })
        .is_err()
    {
        eprintln!("Could not read deployments for the payout registry");
        deployments.clear();
        legacy.clear();
    }
    let mut workers = Vec::new();
    let mut tasks = tokio::task::JoinSet::new();
    let fleet = crate::worker_proxy::try_workers(store);
    let unknown = fleet.is_err();
    for w in fleet.unwrap_or_else(|_| {
        eprintln!("Could not read workers for the payout registry");
        Vec::new()
    }) {
        let mut records = json!({});
        let mut target = false;
        let containers = decoded(&w.containers_raw);
        if !w.is_android() {
            for row in inventory(&w) {
                let Some(slug) = text(&row["slug"]) else {
                    continue;
                };
                let Some(svc) = load_catalog().get(slug) else {
                    continue;
                };
                if w.status == "online" && row["status"] == "running" && readable.contains(slug) {
                    target = true
                }
                if svc.data()["payout"]["model"] != "external" {
                    continue;
                }
                if let Some(spec) = crate::action_routes::get_recorded_spec(store, slug, w.id) {
                    records[slug] = address(&spec, &svc.data()["payout"]);
                } else if let Some((cid, value)) = legacy.get(slug)
                    && text(&row["container_id"])
                        .is_some_and(|short| short.len() >= 12 && cid.starts_with(short))
                {
                    records[slug] = value.clone();
                }
            }
        }
        if target {
            let api = api.clone();
            let index = workers.len();
            let id = w.id;
            tasks.spawn(async move {
                (
                    index,
                    api.call(id, Method::GET, "/api/payout-addresses", None, lang, 15)
                        .await,
                )
            });
        }
        workers.push(json!({"id":w.id,"name":w.name,"status":w.status,"containers":containers,"apps":decoded(&w.apps_raw),"system_info":w.system_info,"records":records}));
    }
    while let Some(out) = tasks.join_next().await {
        if let Ok((idx, Ok(reply))) = out {
            workers[idx]["reads"] = reply["addresses"].clone()
        }
    }
    let workers = if unknown { Value::Null } else { json!(workers) };
    Ok(Json(cashpilot_payout_registry_api::registry(
        &json!({"now":api.chains.now.unwrap_or_else(Utc::now).to_rfc3339(),"services":services,"workers":workers,"deployments":deployments,"config":settings,"confirmations":confirmations}),
    )))
}

pub(super) async fn credentials(
    State(api): State<Shared>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Reply {
    collect_credentials(
        api,
        slug,
        resolve_locale(&headers),
        &collectors::EndpointOverrides::new(),
    )
    .await
}
async fn collect_credentials(
    api: Shared,
    slug: String,
    lang: &str,
    endpoints: &collectors::EndpointOverrides,
) -> Reply {
    let svc = service(&slug, lang)?;
    let name = text(&svc["name"]).unwrap_or(&slug);
    let answer = |outcome: &str, message: String| json!({"outcome":outcome,"message":message,"ok":outcome=="ok"});
    let is_dead = crate::live_routes::load_catalog().is_discontinued(&slug);
    let Some(args) = collectors::collector_args(&slug).filter(|_| !is_dead) else {
        return Ok(Json(answer(
            "unsupported",
            format!(
                "CashPilotClub has no earnings collector for {name}, so there is nothing to test."
            ),
        )));
    };
    let config = api.store().get_all_config().map_err(internal)?;
    {
        let mut attempts = api.attempts.lock().unwrap();
        if let Some(last) = attempts.get(&slug)
            && let Some(wait) = Duration::from_secs(20).checked_sub(last.elapsed())
        {
            let mut reply=answer("rate_limited","Give it a few seconds before testing again — repeatedly retrying a bad login can get an account flagged.".into());
            reply["retry_after"] = json!(wait.as_secs_f64().ceil() as u64);
            return Ok(Json(reply));
        }
        if !collectors::collector_kwargs(&slug, &config).1.is_empty() {
            return Ok(Json(answer(
                "not_configured",
                format!("{name} has no credentials saved yet."),
            )));
        }
        attempts.insert(slug.clone(), Instant::now());
    }
    let mut context = collectors::Context::default();
    if svc["collector"]["node_read"].is_object() {
        context.node_readings = Some(node_readings(&api, &slug, lang).await);
    }
    let client = collectors::HttpClient::new(Duration::from_secs(30));
    let out = collectors::collect_one(&slug, &config, context, None, &client, endpoints).await;
    let outcome = classify(&out);
    let message = match outcome {
        "ok" => {
            let balance = out.balance.filter(|_| out.error.is_empty());
            let currency = out.currency.as_deref().unwrap_or_default();
            let msg = match balance {
                Some(n) => format!(
                    "{}.",
                    format!(
                        "{name} accepted these credentials and reported a balance of {} {currency}",
                        general(n)
                    )
                    .trim_end()
                ),
                None => format!("{name} accepted these credentials."),
            };
            return Ok(Json(
                json!({"ok":true,"outcome":"ok","message":msg,"balance":balance,"currency":currency}),
            ));
        }
        "bad_credentials" if args.contains(&"address") => format!(
            "CashPilotClub could not verify this payout address with {name}. Check it, and the coin if the pool asks for one, against what your miner uses. If your miner is new, try again after it sends shares."
        ),
        "bad_credentials" => format!(
            "{name} rejected these credentials. If they are a browser cookie or token, they have most likely expired — copy a fresh one and try again."
        ),
        "account_disabled" => format!(
            "{name} has disabled this account. The credentials are fine; only {name} support can re-enable it."
        ),
        "not_configured" => format!("{name} has no credentials saved yet."),
        "unreachable" => format!(
            "Could not reach {name}. That is a network problem here, not a problem with your credentials."
        ),
        "provider_rate_limited" => format!(
            "{name} is rate-limiting requests right now, so it could not check these credentials. Try again later."
        ),
        "provider_down" => format!(
            "{name} is having trouble right now (it answered with a server error), so it could not check these credentials. Try again later."
        ),
        _ => format!(
            "{name} answered in a way CashPilotClub did not understand. The credentials may still be fine — this usually means the provider changed its API."
        ),
    };
    Ok(Json(answer(outcome, message)))
}

pub(super) fn general(value: f64) -> String {
    let scientific = format!("{value:.5e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific;
    };
    let e = exponent.parse::<i32>().unwrap_or(0);
    if !(-4..6).contains(&e) {
        return format!(
            "{}e{e:+03}",
            mantissa.trim_end_matches('0').trim_end_matches('.')
        );
    }
    let s = format!("{value:.prec$}", prec = (5 - e) as usize);
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').into()
    } else {
        s
    }
}

fn classify(out: &collectors::Output) -> &'static str {
    use collectors::ErrorKind::*;
    let s = out.error.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| s.contains(w));
    match out.error_kind {
        _ if s.is_empty() => "ok",
        _ if s.contains("account disabled") => "account_disabled",
        _ if has(&[
            "rate-limit",
            "rate limit",
            "too many requests",
            "throttl",
            "http 429",
        ]) =>
        {
            "provider_rate_limited"
        }
        Some(Auth) => "bad_credentials",
        Some(Unread) => "ok",
        Some(Shape) => "unexpected_shape",
        _ if has(&[
            "server error",
            "service unavailable",
            "bad gateway",
            "gateway time",
            // What the collectors say of a 5xx.
            "temporary provider failure",
            "http 5",
        ]) =>
        {
            "provider_down"
        }
        Some(Transient) => "unreachable",
        _ if has(&["[ssl:", "certificate verify failed", "ssl handshake"]) => "unreachable",
        _ if has(&[
            "401",
            "403",
            "unauthorized",
            "forbidden",
            "invalid credentials",
            "login failed",
            "bad credentials",
            "authentication failed",
            "rejected",
            "session expired",
            "token expired",
            "cookie expired",
            "no record of",
        ]) =>
        {
            "bad_credentials"
        }
        _ if has(&[
            "timeout",
            "timed out",
            "connect",
            "dns",
            "network",
            "unreachable",
            "not reachable",
            "ssl",
            "certificate",
        ]) =>
        {
            "unreachable"
        }
        _ if has(&[
            "keyerror",
            "no access_token",
            "not in",
            "expecting value",
            "jsondecode",
            "nonetype",
            "unexpected",
            "shape",
            "structure",
            "field missing",
        ]) =>
        {
            "unexpected_shape"
        }
        _ if regex::Regex::new(r"not configured|\bno\b.*\bconfigured\b|missing")
            .unwrap()
            .is_match(&s) =>
        {
            "not_configured"
        }
        _ => "unexpected_shape",
    }
}

async fn node_readings(api: &Shared, slug: &str, lang: &str) -> Vec<Value> {
    let mut result = Vec::new();
    let mut workers = list_workers(api.store());
    workers.sort_by_key(|w| w.id.to_string());
    let uuid =
        regex::Regex::new("^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$")
            .unwrap();
    for w in workers.into_iter().filter(|w| {
        w.status == "online"
            && !w.is_android()
            && inventory(w)
                .iter()
                .any(|c| c["slug"] == slug && c["status"] == "running")
    }) {
        let Ok(data) = api
            .call(w.id, Method::GET, "/api/node-earnings", None, lang, 20)
            .await
        else {
            continue;
        };
        for node in rows(&data["nodes"])
            .iter()
            .filter(|r| r["slug"] == slug && text(&r["error"]).is_none() && r["error"] != true)
        {
            let Some(name) = text(&node["node"]) else {
                continue;
            };
            let _ = remember_node(api.store(), slug, w.id, name.trim(), &node["instance"]);
            let number = |key: &str| {
                node[key]
                    .as_f64()
                    .or_else(|| node[key].as_str()?.parse().ok())
                    .filter(|n| n.is_finite() && *n >= 0.)
            };
            let (Some(balance), Some(lifetime)) = (number("balance"), number("lifetime")) else {
                continue;
            };
            if balance > lifetime {
                continue;
            }
            let mut row = json!({"node":name,"balance":balance,"lifetime":lifetime});
            if let Some(account) = node.get("account_id") {
                if !text(account).is_some_and(|s| uuid.is_match(s)) {
                    continue;
                }
                row["account_id"] = account.clone();
                row["worker_id"] = json!(w.id);
            }
            if let (Some(net), Some(fees)) = (number("settled_net"), number("settled_fees")) {
                row["settled_net"] = json!(net);
                row["settled_fees"] = json!(fees);
            }
            result.push(row)
        }
    }
    result
}

fn remember_node(
    store: &ServerStore,
    slug: &str,
    id: i64,
    name: &str,
    instance: &Value,
) -> Result<(), ApiError> {
    if !regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$")
        .unwrap()
        .is_match(name)
    {
        return Ok(());
    }
    let copy = if instance.is_null() || instance == 0 || instance == "" {
        1
    } else {
        instance
            .as_i64()
            .or_else(|| instance.as_str()?.parse().ok())
            .unwrap_or_default()
    };
    if !(1..=32).contains(&copy) {
        return Ok(());
    }
    let encrypted = store.fernet().encrypt_value(name).map_err(internal)?;
    let copy = copy.to_string();
    store.with_connection_mut(|c|->rusqlite::Result<()>{
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut existing=None;
        {
            let mut stmt=tx.prepare("SELECT id,value_encrypted FROM device_identities WHERE slug=? AND worker_id=? AND instance=? AND kind='node' ORDER BY id DESC")?;
            let mut query=stmt.query(params![slug,id,copy])?;
            while let Some(r)=query.next()?{
                if store.fernet().decrypt_value(&r.get::<_,String>(1)?).is_ok_and(|v|v.eq_ignore_ascii_case(name)){existing=Some(r.get::<_,i64>(0)?);break}
            }
        }
        tx.execute("UPDATE device_identities SET status='retired',retired_at=datetime('now') WHERE slug=? AND worker_id=? AND instance=? AND kind='node' AND status='active' AND id!=?",params![slug,id,copy,existing.unwrap_or(-1)])?;
        if let Some(row)=existing{tx.execute("UPDATE device_identities SET status='active',retired_at=NULL,last_seen=datetime('now') WHERE id=?",[row])?;}
        else{tx.execute("INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) VALUES(?,?,?,'node','node identity',?,'node')",params![slug,id,copy,encrypted])?;}
        tx.execute("DELETE FROM device_identities WHERE id IN (SELECT id FROM device_identities WHERE slug=? AND worker_id=? AND kind='node' AND status='retired' ORDER BY retired_at DESC,id DESC LIMIT -1 OFFSET 4)",params![slug,id])?;
        tx.commit()
    }).map_err(internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_config::secrets::Secret;
    use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
    use cashpilot_store_server::OpenOptions;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn credential_check_records_worker_identity_even_if_provider_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let store = Arc::new(store);
        let fixture = format!("{}-{}", "test", "w".repeat(34));
        let key = store.fernet().encrypt_value(&fixture).unwrap();
        store
            .set_config("mysterium_email", "owner@example.org")
            .unwrap();
        store.set_config("mysterium_password", &fixture).unwrap();
        let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        sock.connect("192.0.2.1:9").unwrap();
        let listener = TcpListener::bind((sock.local_addr().unwrap().ip(), 0))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let inventory = json!([{"slug":"mysterium","status":"running"}]);
        store.with_connection(|c|c.execute("INSERT INTO workers(client_id,name,url,status,containers,api_key_enc,key_confirmed) VALUES('box','Box',?,'online',?,?,1)",params![base,inventory.to_string(),key]).unwrap());
        let auth = Arc::new(
            AuthState::new(
                store.clone(),
                Secret::new(format!("{fixture}1")),
                BearerKeys::default(),
                0.,
                SecureCookiePolicy::Never,
                false,
            )
            .unwrap(),
        );
        let api = Arc::new(WorkerApi {
            auth,
            reveals: Mutex::default(),
            attempts: Mutex::default(),
            baselines: Mutex::default(),
            proxies: Default::default(),
            chains: Default::default(),
            uploads: Arc::new(crate::restore_uploads::RestoreUploads::new(None, None)),
        });
        let expected = format!("Bearer {fixture}");
        let worker=Router::new().route("/api/node-earnings",get(move|headers:HeaderMap,bytes:Bytes|async move{
            assert_eq!(headers["authorization"],expected);
            assert!(headers.get("x-cashpilot-step-up").is_none());
            assert!(bytes.is_empty());
            Json(json!({"nodes":[{"slug":"mysterium","node":"first-node","instance":1,"balance":1,"lifetime":3}]}))
        })).route("/auth/login",post(||async{StatusCode::UNAUTHORIZED}));
        tokio::spawn(async move { axum::serve(listener, worker).await.unwrap() });
        let endpoints = collectors::EndpointOverrides::new().with_base("mysterium", base);
        let Json(reply) = collect_credentials(api.clone(), "mysterium".into(), "en", &endpoints)
            .await
            .unwrap();
        assert_eq!(reply["outcome"], "bad_credentials", "{reply}");
        assert!(!reply.to_string().contains(&fixture));
        let value:String=store.with_connection(|c|c.query_row("SELECT value_encrypted FROM device_identities WHERE kind='node' AND worker_id=1 AND slug='mysterium' AND instance='1' AND status='active'",[],|r|r.get(0)).unwrap());
        assert_eq!(store.fernet().decrypt_value(&value).unwrap(), "first-node");
        let Json(reply) = collect_credentials(api, "mysterium".into(), "en", &endpoints)
            .await
            .unwrap();
        assert_eq!(reply["outcome"], "rate_limited");
    }

    #[test]
    fn each_collector_error_has_its_own_outcome() {
        use collectors::{ErrorKind::*, Output};
        for (kind, error, want) in [
            (None, "", "ok"),
            (Some(Unread), "no usable readings", "ok"),
            (None, "401 Unauthorized", "bad_credentials"),
            (None, "HTTP 403", "bad_credentials"),
            (Some(Auth), "authentication failed", "bad_credentials"),
            (
                None,
                "Session expired — refresh the cookie",
                "bad_credentials",
            ),
            (
                None,
                "Auth token rejected — check Settings",
                "bad_credentials",
            ),
            (
                None,
                "OCEAN has no record of this address yet",
                "bad_credentials",
            ),
            // "certificate" in an address does not hide a 401.
            (
                None,
                "HTTP 401 for https://certificate.x.com/",
                "bad_credentials",
            ),
            (
                None,
                "Account disabled by Pawns — after a 401",
                "account_disabled",
            ),
            // For now is not "the provider changed its API".
            (None, "HTTP 429", "provider_rate_limited"),
            (
                None,
                "Pawns rate-limited the login",
                "provider_rate_limited",
            ),
            (
                Some(Transient),
                "Cloudflare rate limit — will retry",
                "provider_rate_limited",
            ),
            // The provider's own trouble is neither this network nor the password.
            (
                Some(Transient),
                "temporary provider failure",
                "provider_down",
            ),
            (
                Some(Transient),
                "2Miners returned HTTP 503.",
                "provider_down",
            ),
            (None, "Server error '502 Bad Gateway'", "provider_down"),
            (
                Some(Transient),
                "Honeygain login failed: timed out",
                "unreachable",
            ),
            (
                None,
                "Storagenode API not reachable at http://localhost:14002",
                "unreachable",
            ),
            (
                None,
                "certificate verify failed: certificate has expired",
                "unreachable",
            ),
            (
                Some(Shape),
                "usd_cents field missing — API shape may have changed",
                "unexpected_shape",
            ),
            (
                None,
                "balance field missing — API shape may have changed",
                "unexpected_shape",
            ),
            (None, "JSONDecodeError", "unexpected_shape"),
            (None, "something nobody anticipated", "unexpected_shape"),
            (
                None,
                "No token configured — copy it from the browser",
                "not_configured",
            ),
        ] {
            let mut out = Output::unclassified(error);
            out.error_kind = kind;
            assert_eq!(classify(&out), want, "{error}");
        }
        // The shared texts for an HTTP status keep a limit apart from a provider that is down.
        for (status, want) in [
            (403, "bad_credentials"),
            (429, "provider_rate_limited"),
            (500, "provider_down"),
            (503, "provider_down"),
        ] {
            let out = collectors::status_error(status).unwrap();
            assert_eq!(classify(&out), want, "{status}: {}", out.error);
        }
    }

    /// Runs the "Test login" button for `slug` against a provider that gives these answers.
    async fn test_login(
        slug: &str,
        config: &[(&str, &str)],
        login: Option<(u16, Value)>,
        balance: (u16, Value),
    ) -> Value {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let store = Arc::new(store);
        for (key, value) in config {
            store.set_config(key, value).unwrap();
        }
        let auth = AuthState::new(
            store,
            Secret::new("t".repeat(40)),
            BearerKeys::default(),
            0.,
            SecureCookiePolicy::Never,
            false,
        )
        .unwrap();
        let api = Arc::new(WorkerApi {
            auth: Arc::new(auth),
            reveals: Mutex::default(),
            attempts: Mutex::default(),
            baselines: Mutex::default(),
            proxies: Default::default(),
            chains: Default::default(),
            uploads: Arc::new(crate::restore_uploads::RestoreUploads::new(None, None)),
        });
        // With no login answer nobody listens there. The port stays taken until the test ends.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let _closed = if let Some(login) = login {
            let provider = Router::new().fallback(move |method: Method| {
                let (status, body) = if method == Method::POST {
                    login.clone()
                } else {
                    balance.clone()
                };
                async move { (StatusCode::from_u16(status).unwrap(), Json(body)) }
            });
            let listener = socket.listen(16).unwrap();
            tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
            None
        } else {
            Some(socket)
        };
        let endpoints = collectors::EndpointOverrides::new().with_base(slug, base);
        let Json(reply) = collect_credentials(api, slug.into(), "en", &endpoints)
            .await
            .unwrap();
        reply
    }

    #[tokio::test]
    async fn the_test_login_button_says_what_is_wrong_and_who_can_fix_it() {
        const PHRASE: &str = "example-phrase-of-the-owner";
        let honeygain = [
            ("honeygain_email", "owner@example.org"),
            ("honeygain_password", PHRASE),
        ];
        let token = || Some((200, json!({"data": {"access_token": "t"}})));
        // A provider can send the password back, and no reply may repeat it.
        let echo = || json!({"error": format!("no such login {PHRASE}")});
        let none = || (200, json!({}));
        let cents = json!({"data": {"payout": {"usd_cents": 1250}}});
        for (slug, config, login, balance, outcome, words) in [
            (
                "honeygain",
                &honeygain[..],
                token(),
                (200, cents),
                "ok",
                "a balance of 12.5 USD.",
            ),
            (
                "honeygain",
                &honeygain[..],
                Some((401, echo())),
                none(),
                "bad_credentials",
                "rejected these credentials",
            ),
            (
                "honeygain",
                &honeygain[..],
                Some((503, echo())),
                none(),
                "provider_down",
                "is having trouble right now",
            ),
            (
                "honeygain",
                &honeygain[..],
                token(),
                (502, echo()),
                "provider_down",
                "is having trouble right now",
            ),
            (
                "honeygain",
                &honeygain[..],
                token(),
                (429, echo()),
                "provider_rate_limited",
                "is rate-limiting requests",
            ),
            (
                "honeygain",
                &honeygain[..],
                token(),
                none(),
                "unexpected_shape",
                "changed its API",
            ),
            (
                "honeygain",
                &honeygain[..],
                None,
                none(),
                "unreachable",
                "a network problem here",
            ),
            (
                "2miners-etc",
                &[("2miners-etc_address", "0x12")][..],
                Some(none()),
                none(),
                "bad_credentials",
                "could not verify this payout address",
            ),
        ] {
            let reply = test_login(slug, config, login, balance).await;
            assert_eq!(reply["outcome"], outcome, "{slug}: {reply}");
            assert_eq!(reply["ok"], outcome == "ok", "{slug}: {reply}");
            assert!(
                reply["message"].as_str().unwrap().contains(words),
                "{slug}: {reply}"
            );
            assert!(!reply.to_string().contains(PHRASE), "{slug}: {reply}");
            if outcome == "ok" {
                assert_eq!(
                    (&reply["balance"], &reply["currency"]),
                    (&json!(12.5), &json!("USD"))
                );
            }
        }
    }

    #[tokio::test]
    async fn discontinued_service_test_credentials_returns_unsupported_without_hitting_provider_or_cooldown()
     {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let store = Arc::new(store);
        let fixture = format!("{}-{}", "test", "r".repeat(34));
        store
            .set_config("repocket_email", "owner@example.org")
            .unwrap();
        store.set_config("repocket_password", &fixture).unwrap();
        let auth = Arc::new(
            AuthState::new(
                store.clone(),
                Secret::new(format!("{fixture}1")),
                BearerKeys::default(),
                0.,
                SecureCookiePolicy::Never,
                false,
            )
            .unwrap(),
        );
        let api = Arc::new(WorkerApi {
            auth,
            reveals: Mutex::default(),
            attempts: Mutex::default(),
            baselines: Mutex::default(),
            proxies: Default::default(),
            chains: Default::default(),
            uploads: Arc::new(crate::restore_uploads::RestoreUploads::new(None, None)),
        });

        let hits = Arc::new(AtomicUsize::new(0));
        let h1 = hits.clone();
        let h2 = hits.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let provider = Router::new()
            .route(
                "/v1/accounts:signInWithPassword",
                post(move || {
                    let h = h1.clone();
                    async move {
                        h.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"idToken": "tok-1", "refreshToken": "ref-1"}))
                    }
                }),
            )
            .route(
                "/api/reports/current",
                get(move || {
                    let h = h2.clone();
                    async move {
                        h.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"centsCredited": 500}))
                    }
                }),
            );
        tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
        let endpoints = collectors::EndpointOverrides::new()
            .with_base("repocket_firebase", &base)
            .with_base("repocket", &base);

        let Json(first) = collect_credentials(api.clone(), "repocket".into(), "en", &endpoints)
            .await
            .unwrap();
        assert_eq!(first["outcome"], "unsupported", "{first}");
        assert_eq!(first["ok"], false);
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        // Cooldown must NOT have been claimed: a second call still returns "unsupported", not "rate_limited".
        let Json(second) = collect_credentials(api, "repocket".into(), "en", &endpoints)
            .await
            .unwrap();
        assert_eq!(second["outcome"], "unsupported", "{second}");
        assert_eq!(second["ok"], false);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn advertised_hostname_definite_miss_writes_empty_and_timeout_omits_key() {
        let containers = vec![json!({
            "_worker_id": 1,
            "slug": "storj",
            "status": "running",
            "advertised_address": "missing.example.invalid:28967"
        })];
        let egress = json!({"1": "198.51.100.20"});

        // Definite NXDOMAIN/NODATA (glibc & musl) -> empty array so readings-api reports "does not resolve".
        for msg in [
            "failed to lookup address information: Name or service not known",
            "failed to lookup address information: Name does not resolve",
        ] {
            let miss = resolve_advertised_host_with(&containers, &egress, Some(1), |_| async {
                Ok(Err(std::io::Error::other(msg)))
            })
            .await;
            assert_eq!(miss["missing.example.invalid"], json!([]), "{msg}");
        }

        // Timeout -> key omitted (no false mismatch).
        let timeout =
            resolve_advertised_host_with(&containers, &egress, Some(1), |_| async { Err(()) })
                .await;
        assert!(timeout.get("missing.example.invalid").is_none());

        // Temporary resolver error -> key omitted.
        let temp = resolve_advertised_host_with(&containers, &egress, Some(1), |_| async {
            Ok(Err(std::io::Error::other(
                "failed to lookup address information: Temporary failure in name resolution",
            )))
        })
        .await;
        assert!(temp.get("missing.example.invalid").is_none());
    }

    #[tokio::test]
    async fn advertised_hostname_dns_cache_hits_within_ttl_refreshes_after_60s_and_bounds_size() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let containers = vec![json!({
            "_worker_id": 1,
            "slug": "storj",
            "status": "running",
            "advertised_address": "node.example.test:28967"
        })];
        let egress = json!({"1": "198.51.100.20"});
        let cache = ResolveCache::default();
        let t0 = std::time::Instant::now();
        let calls = Arc::new(AtomicUsize::new(0));

        // 1. First lookup populates the cache.
        let c1 = calls.clone();
        let r1 = resolve_advertised_host_cached(&containers, &egress, Some(1), &cache, t0, |_| {
            let c1 = c1.clone();
            async move {
                c1.fetch_add(1, Ordering::SeqCst);
                Ok(Ok(vec!["198.51.100.20".parse().unwrap()]))
            }
        })
        .await;
        assert_eq!(r1["node.example.test"], json!(["198.51.100.20"]));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 2. Second lookup 30s later hits cache without invoking resolver.
        let c2 = calls.clone();
        let r2 = resolve_advertised_host_cached(
            &containers,
            &egress,
            Some(1),
            &cache,
            t0 + Duration::from_secs(30),
            |_| {
                let c2 = c2.clone();
                async move {
                    c2.fetch_add(1, Ordering::SeqCst);
                    Ok(Ok(vec!["203.0.113.99".parse().unwrap()]))
                }
            },
        )
        .await;
        assert_eq!(r2["node.example.test"], json!(["198.51.100.20"]));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 3. Lookup at +60s expires cache and returns the new address (no stale IP).
        let c3 = calls.clone();
        let r3 = resolve_advertised_host_cached(
            &containers,
            &egress,
            Some(1),
            &cache,
            t0 + Duration::from_secs(60),
            |_| {
                let c3 = c3.clone();
                async move {
                    c3.fetch_add(1, Ordering::SeqCst);
                    Ok(Ok(vec!["203.0.113.99".parse().unwrap()]))
                }
            },
        )
        .await;
        assert_eq!(r3["node.example.test"], json!(["203.0.113.99"]));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // 4. Failed DNS lookup (None) is cached within the 60s TTL (second call does not re-query).
        let fail_containers = vec![json!({
            "_worker_id": 1,
            "slug": "storj",
            "status": "running",
            "advertised_address": "fail.example.test:28967"
        })];
        let fail_calls = Arc::new(AtomicUsize::new(0));
        for step in [0u64, 30] {
            let fc = fail_calls.clone();
            let res = resolve_advertised_host_cached(
                &fail_containers,
                &egress,
                Some(1),
                &cache,
                t0 + Duration::from_secs(step),
                |_| {
                    let fc = fc.clone();
                    async move {
                        fc.fetch_add(1, Ordering::SeqCst);
                        Ok(Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "dns timeout",
                        )))
                    }
                },
            )
            .await;
            assert!(res.get("fail.example.test").is_none());
        }
        assert_eq!(
            fail_calls.load(Ordering::SeqCst),
            1,
            "failed DNS lookup must be cached for 60s without re-querying"
        );

        // 5. Cache size never exceeds RESOLVE_CACHE_MAX (256).
        for i in 0..(RESOLVE_CACHE_MAX + 20) {
            cache.insert(
                format!("h{i}.example.test"),
                t0 + Duration::from_secs(60) + Duration::from_millis(i as u64),
                Some(vec!["198.51.100.1".to_owned()]),
            );
        }
        assert!(cache.0.lock().unwrap().len() <= RESOLVE_CACHE_MAX);
    }

    #[test]
    fn a_node_no_worker_could_read_says_nothing_against_the_login() {
        let out = collectors::Output {
            error: "CashPilotClub couldn't reach worker box-a to read node 0xaa".into(),
            ..collectors::Output::error(collectors::ErrorKind::Unread)
        };
        assert_eq!(classify(&out), "ok");
    }
}
