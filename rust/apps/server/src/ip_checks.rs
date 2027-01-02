//! SQLite IP quality cache, local reputation signals and asynchronous refresh queue.
use crate::outside::{Client, Failure};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv6Addr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};

type Config = BTreeMap<String, String>;
const LISTS: [(&str, &str); 8] = [
    ("dc", "dc_list"),
    ("dc_asn", "dc_list"),
    ("vpn", "dc_list"),
    ("vpn_asn", "dc_list"),
    ("tor", "tor_list"),
    ("drop", "drop_list"),
    ("drop_asn", "drop_list"),
    ("ipsum", "ipsum"),
];
const SOURCES: [(&str, &str, &str); 3] = [
    (
        "proxycheck",
        "proxycheck.io",
        "ip_checks_proxycheck_api_key",
    ),
    ("ipapi_is", "api.ipapi.is", "ip_checks_ipapi_api_key"),
    (
        "abuseipdb",
        "api.abuseipdb.com",
        "ip_checks_abuseipdb_api_key",
    ),
];
fn key(ip: &str) -> Option<String> {
    Some(hex::encode(
        match ip.parse::<IpAddr>().ok()? {
            IpAddr::V4(v) => v.to_ipv6_mapped(),
            IpAddr::V6(v) => v,
        }
        .octets(),
    ))
}
fn is_public_ipv6(v6: Ipv6Addr) -> bool {
    let segs = v6.segments();
    // Multicast (ff00::/8) and 3.x egress._TRANSLATION_PREFIXES:
    // 64:ff9b::/96, 64:ff9b:1::/48, 2002::/16, fec0::/10.
    if v6.is_multicast()
        || segs[0] == 0x2002
        || (segs[0] & 0xffc0) == 0xfec0
        || (segs[0] == 0x0064
            && segs[1] == 0xff9b
            && ((segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0) || segs[2] == 1))
    {
        return false;
    }
    // Python 3.12/3.15 ipaddress._IPv6Constants._private_networks_exceptions (all inside 2001::/23):
    // 2001:1::1/128, 2001:1::2/128, 2001:3::/32, 2001:4:112::/48, 2001:20::/28, 2001:30::/28.
    let is_exception = segs[0] == 0x2001
        && ((segs[1] == 1
            && segs[2] == 0
            && segs[3] == 0
            && segs[4] == 0
            && segs[5] == 0
            && segs[6] == 0
            && matches!(segs[7], 1 | 2))
            || segs[1] == 3
            || (segs[1] == 4 && segs[2] == 0x0112)
            || (segs[1] & 0xfff0) == 0x0020
            || (segs[1] & 0xfff0) == 0x0030);
    if is_exception {
        return true;
    }
    // Python 3.12/3.15 ipaddress._IPv6Constants._private_networks:
    // ::1/128, ::/128, ::ffff:0.0.0.0/96, 64:ff9b:1::/48, 100::/64,
    // 2001::/23, 2001:db8::/32, 2002::/16, 3fff::/20, fc00::/7, fe80::/10.
    let is_private = v6.is_loopback()
        || v6.is_unspecified()
        || v6.to_ipv4_mapped().is_some()
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0)
        || (segs[0] == 0x2001 && (segs[1] & 0xfe00) == 0)
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        || (segs[0] == 0x3fff && (segs[1] & 0xf000) == 0)
        || (segs[0] & 0xfe00) == 0xfc00
        || (segs[0] & 0xffc0) == 0xfe80;
    !is_private
}

/// Public exit IP matching `app/egress.py:public_ip`.
pub(crate) fn public_exit_ip(value: Option<&Value>) -> Option<String> {
    if let Some(v4) = crate::fleet_bridge::public_ipv4(value) {
        return Some(v4);
    }
    let text = value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let IpAddr::V6(v6) = text.parse::<IpAddr>().ok()? else {
        return None;
    };
    if v6.to_ipv4_mapped().is_some() {
        return None;
    }
    let bits = u128::from(v6);
    if bits >> 32 == 0 && bits > 1 {
        return None;
    }
    is_public_ipv6(v6).then(|| v6.to_string())
}
fn read(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}
fn meta(path: &Path, now: i64) -> Value {
    let mut value = json!({"present":false,"age_seconds":null,"rows":null});
    if let Ok(db) = read(path)
        && let Ok(rows) = db
            .query_row("SELECT v FROM meta WHERE k='rows'", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()
        && let Ok(stamp) = path.metadata().and_then(|m| m.modified())
        && let Ok(age) = stamp.duration_since(UNIX_EPOCH)
    {
        value = json!({"present":true,"age_seconds":now-age.as_secs()as i64,"rows":rows.and_then(|v|v.parse::<i64>().ok())});
    }
    value
}
#[cfg(test)]
pub fn build_asn(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    cashpilot_server_jobs::jobs::ip_checks::build_ipgeo_from_gzip(bytes, path, None)
        .map(|_| ())
        .map_err(|_| Failure::Unavailable)
}

#[derive(Clone)]
pub struct Settings {
    pub mode: String,
    pub asn_url: String,
    pub reputation_url: String,
}
impl Settings {
    pub fn from_env() -> Self {
        let env = |k: &str| std::env::var(k).unwrap_or_default().trim().to_string();
        Self {
            mode: env("CASHPILOT_IP_CHECKS").to_lowercase(),
            asn_url: std::env::var("CASHPILOT_ACTIVITY_ASN_URL")
                .unwrap_or_else(|_| "https://iptoasn.com/data/ip2asn-combined.tsv.gz".into())
                .trim()
                .into(),
            reputation_url: env("CASHPILOT_IP_REPUTATION_URL"),
        }
    }
}
#[derive(Default)]
struct Pending {
    ips: BTreeSet<String>,
    forced: BTreeMap<String, i64>,
    custom: BTreeMap<String, (i64, Value)>,
    custom_paused_until: i64,
    custom_busy: BTreeSet<String>,
}
pub struct Checks {
    pub settings: Settings,
    pub dir: PathBuf,
    pub store: Arc<ServerStore>,
    pub client: Arc<dyn Client>,
    pub fixed: Option<DateTime<Utc>>,
    queue: Mutex<Pending>,
    serial: tokio::sync::Mutex<BTreeMap<String, tokio::time::Instant>>,
    custom_sem: Arc<tokio::sync::Semaphore>,
}
fn mode_valid(v: &str) -> bool {
    matches!(v, "off" | "local" | "online")
}
fn source_key<'a>(config: &'a Config, name: &str) -> &'a str {
    config.get(name).map_or("", |s| s.trim())
}
fn cap(id: &str, key: &str) -> i64 {
    if !key.is_empty() {
        800
    } else if id == "proxycheck" {
        80
    } else {
        0
    }
}
impl Checks {
    pub fn new(
        store: Arc<ServerStore>,
        fixed: Option<DateTime<Utc>>,
        client: Arc<dyn Client>,
        settings: Settings,
    ) -> Self {
        let dir = store
            .db_path()
            .and_then(Path::parent)
            .unwrap_or(Path::new("/data"))
            .to_path_buf();
        Self {
            dir,
            store,
            client,
            settings,
            fixed,
            queue: Default::default(),
            serial: Default::default(),
            custom_sem: Arc::new(tokio::sync::Semaphore::new(4)),
        }
    }
    pub fn mode(&self, config: &Config) -> String {
        if mode_valid(&self.settings.mode) {
            return self.settings.mode.clone();
        }
        let value = source_key(config, "ip_checks").to_lowercase();
        if mode_valid(&value) {
            value
        } else {
            "local".into()
        }
    }
    fn now(&self) -> i64 {
        self.fixed.unwrap_or_else(Utc::now).timestamp()
    }
    pub fn asn_status(&self) -> Value {
        let mut value = meta(&self.dir.join("ipgeo.sqlite"), self.now());
        value["download_enabled"] = json!(!self.settings.asn_url.is_empty());
        value
    }
    fn cache(&self) -> rusqlite::Result<Connection> {
        let db = Connection::open(self.dir.join("ipq-cache.sqlite"))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS answers(ip TEXT NOT NULL,source TEXT NOT NULL,data TEXT,at REAL NOT NULL,ok INTEGER NOT NULL,fails INTEGER NOT NULL DEFAULT 0,next_at REAL NOT NULL,PRIMARY KEY(ip,source));
 CREATE TABLE IF NOT EXISTS seen(ip TEXT PRIMARY KEY,at REAL NOT NULL);
 CREATE TABLE IF NOT EXISTS budget(source TEXT PRIMARY KEY,day TEXT NOT NULL,used INTEGER NOT NULL,paused_until REAL NOT NULL DEFAULT 0)")?;
        Ok(db)
    }
    pub fn status(&self, config: &Config) -> rusqlite::Result<Value> {
        let mut sources = vec![];
        let now = self.now();
        let cache = if self.dir.join("ipq-cache.sqlite").is_file() {
            Some(self.cache()?)
        } else {
            None
        };
        for (id, host, k) in SOURCES {
            let key = source_key(config, k);
            let (used, pause) = if let Some(db) = &cache {
                budget(db, id, now)?
            } else {
                (0, 0)
            };
            sources.push(json!({"id":id,"host":host,"key_set":!key.is_empty(),"key_required":id!="proxycheck","daily_cap":cap(id,key),"used_today":used,"paused_for":pause}));
        }
        let lists: Vec<_> = LISTS
            .into_iter()
            .map(|(id, source)| {
                let mut row = meta(&self.dir.join(format!("ipq-{id}.sqlite")), now);
                row["id"] = json!(id);
                row["source"] = json!(source);
                row
            })
            .collect();
        let host = url::Url::parse(&self.settings.reputation_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_default();
        Ok(
            json!({"mode":self.mode(config),"mode_from_env":mode_valid(&self.settings.mode),"lists":lists,"network_table":self.asn_status(),"sources":sources,"custom_host":host}),
        )
    }
    fn signals(&self, ip: &str) -> Value {
        let mut out = json!({"in":{},"answers":[]});
        let Some(ip_key) = key(ip) else { return out };
        // The optional ASN and denylist databases are independent downloads.
        // ipgeo.lookup and ip_quality.local_signals skip a missing or broken list.
        if let Ok(db)=read(&self.dir.join("ipgeo.sqlite"))
            && let Ok(asn)=db.query_row(
                "SELECT asn,name,cc FROM ranges WHERE start<=?1 AND end>=?1 ORDER BY start DESC LIMIT 1",
                [&ip_key], |r|Ok(json!({
                    "number":r.get::<_,i64>(0)?,
                    "name":r.get::<_,String>(1)?,
                    "country":r.get::<_,String>(2)?
                })),
            ){
            out["asn"]=asn;
        }
        for (id, _) in LISTS {
            let Ok(db) = read(&self.dir.join(format!("ipq-{id}.sqlite"))) else {
                continue;
            };
            let hit = if id.ends_with("_asn") {
                let Some(asn) = out["asn"]["number"].as_i64() else {
                    continue;
                };
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM asns WHERE asn=?)",
                    [asn],
                    |r| r.get::<_, bool>(0),
                )
            } else {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM nets WHERE start<=?1 AND end>=?1)",
                    [&ip_key],
                    |r| r.get::<_, bool>(0),
                )
            };
            if let Ok(hit) = hit {
                out["in"][id] = json!(hit)
            }
        }
        out
    }
    /// Read config once and return it only when IP checks are switched to `online`.
    pub fn online_config(&self) -> Option<Config> {
        if mode_valid(&self.settings.mode) && self.settings.mode != "online" {
            return None;
        }
        let config = self.store.get_all_config().ok()?;
        (self.mode(&config) == "online").then_some(config)
    }

    /// Start a background IP quality lookup for a single address learned from a proxy test
    /// (`app/main.py:_queue_ip_quality`).
    pub fn queue_background(self: &Arc<Self>, ip: &str) {
        let Some(addr) = public_exit_ip(Some(&Value::String(ip.to_owned()))) else {
            return;
        };
        let Some(config) = self.online_config() else {
            return;
        };
        self.queue_background_batch(&[addr], &config);
    }

    /// Start background IP quality lookups for a deduplicated batch of already-validated public
    /// exit addresses using a config already verified to be in `online` mode.
    ///
    /// Opens the cache database at most once for the whole batch, never blocks on network calls,
    /// and never holds any database lock across network I/O.
    pub fn queue_background_batch(self: &Arc<Self>, addrs: &[String], config: &Config) {
        if addrs.is_empty() {
            return;
        }
        let now = self.now();
        let Ok(db) = self.cache() else {
            return;
        };
        let mut active_sources: Vec<&'static str> = Vec::new();
        for (id, _, name) in SOURCES {
            let limit = cap(id, source_key(config, name));
            if limit == 0 {
                continue;
            }
            if let Ok((used, pause)) = budget(&db, id, now)
                && used < limit
                && pause == 0
            {
                active_sources.push(id);
            }
        }
        let mut due_addrs: Vec<(&str, bool)> = Vec::with_capacity(addrs.len());
        for addr in addrs {
            let ask = active_sources
                .iter()
                .any(|id| due(&db, addr, id, false, now).unwrap_or(false));
            due_addrs.push((addr.as_str(), ask));
        }
        drop(db);

        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        for (addr, ask) in due_addrs {
            if !self.settings.reputation_url.is_empty()
                && q.custom_paused_until <= now
                && q.custom.get(addr).is_none_or(|(until, _)| *until <= now)
                && q.custom_busy.len() < 256
                && q.custom_busy.insert(addr.to_owned())
            {
                let this = Arc::clone(self);
                let target = addr.to_owned();
                tokio::spawn(async move {
                    this.refresh_custom(&target).await;
                    this.queue
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .custom_busy
                        .remove(&target);
                });
            }
            if ask && q.ips.len() < 256 && q.ips.insert(addr.to_owned()) {
                let this = Arc::clone(self);
                let target = addr.to_owned();
                tokio::spawn(async move {
                    if this.refresh(&target, false).await.is_err() {
                        eprintln!("IP checks: cache update failed");
                    }
                    this.queue
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .ips
                        .remove(&target);
                });
            }
        }
    }
    pub fn score(
        self: &Arc<Self>,
        ip: &str,
        hint: &str,
        config: &Config,
        refresh: bool,
        force: bool,
        custom: bool,
    ) -> rusqlite::Result<Value> {
        let mode = self.mode(config);
        let now = self.now();
        let mut obs = Value::Null;
        if mode != "off" {
            obs = self.signals(ip);
            let db = self.cache()?;
            db.execute("INSERT INTO seen VALUES(?,?) ON CONFLICT(ip) DO UPDATE SET at=excluded.at WHERE seen.at>excluded.at OR seen.at<=excluded.at-3600",params![ip,now])?;
            if mode == "online" {
                let mut q = self.queue.lock().unwrap();
                let force = force && q.forced.get(ip).is_none_or(|at| now - at >= 600);
                let mut ask = false;
                let mut answers = vec![];
                for (id, _, name) in SOURCES {
                    let limit = cap(id, source_key(config, name));
                    if limit == 0 {
                        continue;
                    }
                    let (used, pause) = budget(&db, id, now)?;
                    if let Some((data, at, ok)) = db
                        .query_row(
                            "SELECT data,at,ok FROM answers WHERE ip=? AND source=?",
                            [ip, id],
                            |r| {
                                Ok((
                                    r.get::<_, Option<String>>(0)?,
                                    r.get::<_, f64>(1)? as i64,
                                    r.get::<_, bool>(2)?,
                                ))
                            },
                        )
                        .optional()?
                    {
                        // A damaged provider blob has no usable score. Keep the
                        // row's freshness and retry metadata (ip_quality.read_cache).
                        let value = data.and_then(|text| serde_json::from_str::<Value>(&text).ok());
                        answers.push(json!({"id":id,"data":value,"at":at,"ok":ok}));
                    }
                    ask |= used < limit && pause == 0 && due(&db, ip, id, force, now)?;
                }
                if custom
                    && !self.settings.reputation_url.is_empty()
                    && q.custom_paused_until <= now
                    && q.custom.get(ip).is_none_or(|(until, _)| *until <= now)
                    && q.custom_busy.len() < 256
                    && q.custom_busy.insert(ip.to_owned())
                {
                    let this = self.clone();
                    let addr = ip.to_owned();
                    tokio::spawn(async move {
                        this.refresh_custom(&addr).await;
                        this.queue.lock().unwrap().custom_busy.remove(&addr);
                    });
                }
                if let Some((until, v)) = q.custom.get(ip)
                    && *until > now
                    && !v.is_null()
                {
                    answers.push(v.clone())
                }
                if (refresh || force) && ask && q.ips.len() < 256 && q.ips.insert(ip.to_string()) {
                    if force {
                        q.forced.insert(ip.into(), now);
                    }
                    let this = self.clone();
                    let addr = ip.to_string();
                    tokio::spawn(async move {
                        if this.refresh(&addr, force).await.is_err() {
                            eprintln!("IP checks: cache update failed")
                        }
                        this.queue.lock().unwrap().ips.remove(&addr);
                    });
                }
                obs["answers"] = Value::Array(answers);
                obs["queued"] = json!(ask && q.ips.contains(ip));
                obs["source_enabled"] = json!(true);
            }
        }
        Ok(cashpilot_fleet_summary_api::egress::score(
            ip, &obs, hint, &mode, now,
        ))
    }
    async fn refresh_custom(&self, ip: &str) {
        let Ok(_permit) = self.custom_sem.acquire().await else {
            return;
        };
        if self
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .custom_paused_until
            > self.now()
        {
            return;
        }
        let Ok(config) = self.store.get_all_config() else {
            eprintln!("IP checks: configuration read failed");
            return;
        };
        if self.mode(&config) != "online" {
            return;
        }
        let response = self
            .client
            .lookup("custom_url", ip, &self.settings.reputation_url)
            .await;
        let now = self.now();
        let mut queue = self.queue.lock().unwrap();
        if let Err(Failure::RateLimited(wait)) = response {
            queue.custom_paused_until = queue.custom_paused_until.max(now + wait);
            return;
        }
        let answer = response.ok().and_then(|v| normalize("custom_url", ip, &v));
        let ttl = if answer.is_some() { 21600 } else { 300 };
        queue.custom.retain(|_, (until, _)| *until > now);
        queue.custom.insert(
            ip.to_string(),
            (
                now + ttl,
                json!({"id":"custom_url","at":null,"ok":answer.is_some(),"data":answer}),
            ),
        );
    }
    async fn refresh(&self, ip: &str, force: bool) -> rusqlite::Result<()> {
        let mut last = self.serial.lock().await;
        for (id, _, k) in SOURCES {
            if let Some(t) = last.get(id) {
                tokio::time::sleep_until(*t + Duration::from_secs(10)).await
            }
            let config = self
                .store
                .get_all_config()
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            if self.mode(&config) != "online" {
                return Ok(());
            }
            let key = source_key(&config, k);
            let limit = cap(id, key);
            if limit == 0 {
                continue;
            }
            let now = self.now();
            {
                let db = self.cache()?;
                let (used, pause) = budget(&db, id, now)?;
                if used >= limit || pause > 0 || !due(&db, ip, id, force, now)? {
                    continue;
                }
                db.execute(
                    "INSERT OR REPLACE INTO budget VALUES(?,?,?,0)",
                    params![id, day(now), used + 1],
                )?;
            }
            last.insert(id.to_string(), tokio::time::Instant::now());
            let response = self.client.lookup(id, ip, key).await;
            let mut db = self.cache()?;
            let now = self.now();
            let response = response.and_then(|body| provider_result(id, body, now));
            if let Err(Failure::RateLimited(wait)) = response {
                db.execute(
                    "UPDATE budget SET paused_until=? WHERE source=?",
                    params![now + wait, id],
                )?;
                continue;
            }
            if let Some(data) = response.ok().and_then(|v| normalize(id, ip, &v)) {
                let tx = db.transaction()?;
                tx.execute(
                    "INSERT OR REPLACE INTO answers VALUES(?,?,?,?,1,0,?)",
                    params![ip, id, data.to_string(), now, now + 86400],
                )?;
                tx.execute("INSERT OR REPLACE INTO seen VALUES(?,?)", params![ip, now])?;
                tx.commit()?;
            } else {
                // Carry forward the last successful answer on a transient failure.
                db.execute(
                    "INSERT INTO answers VALUES(?,?,NULL,?,0,1,?+300)
                     ON CONFLICT(ip,source) DO UPDATE SET fails=fails+1,
                     next_at=excluded.at+min(21600,300 << min(7,fails))",
                    params![ip, id, now, now],
                )?;
            }
        }
        Ok(())
    }
}
fn day(now: i64) -> String {
    DateTime::from_timestamp(now, 0)
        .unwrap()
        .date_naive()
        .to_string()
}
fn budget(db: &Connection, id: &str, now: i64) -> rusqlite::Result<(i64, i64)> {
    Ok(db
        .query_row(
            "SELECT day,used,paused_until FROM budget WHERE source=?",
            [id],
            |r| {
                Ok((
                    if r.get::<_, String>(0)? == day(now) {
                        r.get(1)?
                    } else {
                        0
                    },
                    (r.get::<_, f64>(2)? as i64 - now).max(0),
                ))
            },
        )
        .optional()?
        .unwrap_or_default())
}
fn due(db: &Connection, ip: &str, id: &str, force: bool, now: i64) -> rusqlite::Result<bool> {
    Ok(db
        .query_row(
            "SELECT next_at,fails,ok FROM answers WHERE ip=? AND source=?",
            [ip, id],
            |r| {
                Ok(r.get::<_, f64>(0)? <= now as f64
                    || force && r.get::<_, i64>(1)? == 0 && r.get::<_, bool>(2)?)
            },
        )
        .optional()?
        .unwrap_or(true))
}
fn provider_result(id: &str, body: Value, now: i64) -> Result<Value, Failure> {
    let present =
        |v: &Value| !v.is_null() && v != false && v != "" && v != &json!([]) && v != &json!({});
    let denied = match id {
        "proxycheck" => matches!(
            body["status"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .as_str(),
            "denied" | "error"
        ),
        "ipapi_is" => present(&body["error"]) || present(&body["errors"]),
        "abuseipdb" => present(&body["errors"]),
        _ => false,
    };
    if !denied {
        return Ok(body);
    }
    let quota = |v: &Value| {
        let text = v.to_string().to_lowercase();
        ["limit", "quota", "exceeded", "too many"]
            .iter()
            .any(|s| text.contains(s))
    };
    let limited = if id == "abuseipdb" {
        let errors = &body["errors"];
        let hit = |e: &Value| e["status"] == 429 || quota(&e["detail"]);
        errors
            .as_array()
            .map_or_else(|| hit(errors), |list| list.iter().any(hit))
    } else {
        quota(&body["message"]) || quota(&body["error"]) || quota(&body["errors"])
    };
    Err(if limited {
        Failure::RateLimited((86400 - now.rem_euclid(86400)).max(60))
    } else {
        Failure::Unavailable
    })
}
fn normalize(id: &str, ip: &str, v: &Value) -> Option<Value> {
    let percent = |v: &Value| v.as_u64().filter(|n| *n <= 100);
    if !v.is_object() {
        return None;
    }
    let mut data = json!({"type":null,"hosting":null,"vpn":null,"proxy":null,"tor":null,"abuser":null,"abuse_score":null,"risk":null});
    let kind = match id {
        "proxycheck" => {
            let d = &v[ip]["detections"];
            for k in ["hosting", "vpn", "proxy", "tor"] {
                data[k] = json!(d[k].as_bool())
            }
            data["abuser"] = json!(d["compromised"].as_bool());
            data["risk"] = json!(percent(&d["risk"]));
            v[ip]["network"]["type"].as_str()
        }
        "ipapi_is" => {
            for (k, f) in [
                ("hosting", "is_datacenter"),
                ("proxy", "is_proxy"),
                ("vpn", "is_vpn"),
                ("tor", "is_tor"),
                ("abuser", "is_abuser"),
            ] {
                data[k] = json!(v[f].as_bool())
            }
            if v["is_mobile"] == true {
                Some("mobile")
            } else {
                if !v["is_mobile"].is_boolean() && data.as_object()?.values().all(Value::is_null) {
                    return None;
                }
                v["asn"]["type"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| v["company"]["type"].as_str().filter(|s| !s.is_empty()))
            }
        }
        "abuseipdb" => {
            let d = &v["data"];
            data["abuse_score"] = json!(percent(&d["abuseConfidenceScore"])?);
            data["tor"] = json!(d["isTor"].as_bool());
            let usage = d["usageType"].as_str().unwrap_or_default().to_lowercase();
            if ["hosting", "data center", "content delivery"]
                .iter()
                .any(|k| usage.contains(k))
            {
                data["hosting"] = json!(true);
                Some("hosting")
            } else if usage.contains("mobile") {
                Some("mobile")
            } else if usage.contains("isp") || usage.contains("fixed line") {
                Some("isp")
            } else if [
                "business",
                "commercial",
                "university",
                "school",
                "government",
                "military",
            ]
            .iter()
            .any(|k| usage.contains(k))
            {
                Some("business")
            } else {
                None
            }
        }
        _ => {
            let kinds = ["asn", "company"].map(|k| {
                v[k]["type"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase()
            });
            let proxy = ["is_proxy", "is_vpn", "is_tor"]
                .iter()
                .any(|k| v[*k] == true);
            let hosting = v["is_datacenter"] == true
                || v["is_hosting"] == true
                || kinds
                    .iter()
                    .any(|k| matches!(k.as_str(), "hosting" | "datacenter"));
            data["proxy"] = json!(proxy.then_some(true));
            data["hosting"] = json!(hosting.then_some(true));
            data["type"] = json!(if proxy {
                None
            } else if hosting {
                Some("hosting")
            } else if v["is_mobile"] == true {
                Some("mobile")
            } else if kinds
                .iter()
                .any(|k| matches!(k.as_str(), "isp" | "residential"))
                || ["is_datacenter", "is_proxy", "is_vpn"]
                    .iter()
                    .all(|k| v[*k] == false)
            {
                Some("residential")
            } else {
                None
            });
            return Some(data);
        }
    };
    data["type"] = json!(
        match kind.unwrap_or_default().trim().to_lowercase().as_str() {
            "isp" if id != "proxycheck" => Some("residential"),
            "residential" if id == "proxycheck" => Some("residential"),
            "hosting" => Some("hosting"),
            "wireless" if id == "proxycheck" => Some("mobile"),
            "mobile" if id != "proxycheck" => Some("mobile"),
            "government" | "business" | "military" | "education" => Some("business"),
            _ => None,
        }
    );
    data.as_object()?
        .values()
        .any(|x| !x.is_null())
        .then_some(data)
}

#[cfg(test)]
mod refresh_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    #[test]
    fn partial_or_invalid_asn_download_keeps_previous_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ipgeo.sqlite");
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        for idx in 0..1000 {
            writeln!(
                gzip,
                "8.8.{}.{}\t8.8.{}.{}\t123\tes\tTest ISP",
                idx / 256,
                idx % 256,
                idx / 256,
                idx % 256
            )
            .unwrap();
        }
        build_asn(&path, &gzip.finish().unwrap()).unwrap();
        let previous = std::fs::read(&path).unwrap();
        let db = read(&path).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM ranges WHERE cc='ES' AND asn=123",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1000
        );
        drop(db);
        for bytes in [
            GzEncoder::new(Vec::new(), Compression::fast())
                .finish()
                .unwrap(),
            vec![0, 1, 2],
        ] {
            assert!(build_asn(&path, &bytes).is_err());
            assert!(std::fs::read(&path).unwrap() == previous);
        }
    }

    #[test]
    fn normalize_known_sources_and_recognize_quota_errors() {
        assert!(matches!(
            provider_result(
                "proxycheck",
                json!({"status":"denied","message":"Quota exceeded"}),
                86395
            ),
            Err(Failure::RateLimited(60))
        ));
        assert!(matches!(
            provider_result("ipapi_is", json!({"error":"Request limit reached"}), 1),
            Err(Failure::RateLimited(86399))
        ));
        assert!(matches!(
            provider_result("abuseipdb", json!({"errors":[{"status":429}]}), 0),
            Err(Failure::RateLimited(86400))
        ));
        assert!(normalize("ipapi_is", "", &json!({"asn":{"type":"isp"}})).is_none());
        assert_eq!(
            normalize("ipapi_is", "", &json!({"is_mobile":true})).unwrap()["type"],
            "mobile"
        );
        assert!(
            normalize(
                "abuseipdb",
                "",
                &json!({"data":{"abuseConfidenceScore":true}})
            )
            .is_none()
        );
        assert_eq!(
            normalize(
                "abuseipdb",
                "",
                &json!({"data":{"abuseConfidenceScore":99,"usageType":"Data center"}})
            )
            .unwrap()["hosting"],
            true
        );
        let custom = normalize(
            "custom_url",
            "",
            &json!({"is_vpn":true,"asn":{"type":"isp"}}),
        )
        .unwrap();
        assert!(custom["type"].is_null());
        assert_eq!(custom["proxy"], true);
    }

    #[test]
    fn ipapi_empty_asn_type_falls_back_to_company_type() {
        let out = normalize(
            "ipapi_is",
            "",
            &json!({"is_proxy": false, "asn": {"type": ""}, "company": {"type": "isp"}}),
        )
        .unwrap();
        assert_eq!(out["type"], "residential");
    }

    #[test]
    fn public_exit_ip_matches_3x_filter_rules() {
        for bad in [
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.254",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:192.168.1.1",
            "::192.168.1.1",
            "64:ff9b::192.0.2.1",
            "64:ff9b::8.8.8.8",
            "64:ff9b:1::1",
            "100::1",
            "2001::1",
            "2001:0:4136:e378::1",
            "2001:db8::1",
            "2002::1",
            "2002:c0a8:101::1",
            "3fff::1",
            "fc00::1",
            "fd00::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "",
            "not-an-ip",
        ] {
            assert_eq!(
                public_exit_ip(Some(&json!(bad))),
                None,
                "expected 3.x-rejected address {bad} to return None"
            );
        }

        for (raw, expected) in [
            ("8.8.8.8", "8.8.8.8"),
            (" 1.1.1.1 ", "1.1.1.1"),
            ("::ffff:8.8.8.8", "8.8.8.8"),
            ("::8.8.8.8", "8.8.8.8"),
            ("2606:4700:4700::1111", "2606:4700:4700::1111"),
            ("2001:1::1", "2001:1::1"),
            ("2001:1::2", "2001:1::2"),
            ("2001:3::1", "2001:3::1"),
            ("2001:4:112::1", "2001:4:112::1"),
            ("2001:20::1", "2001:20::1"),
            ("2001:30::1", "2001:30::1"),
        ] {
            assert_eq!(
                public_exit_ip(Some(&json!(raw))).as_deref(),
                Some(expected),
                "expected public address {raw} -> {expected}"
            );
        }
    }

    #[tokio::test]
    async fn online_config_and_in_flight_dedupe_skip_offline_and_duplicate_tasks() {
        struct GatedClient {
            started: Arc<tokio::sync::Notify>,
            release: Arc<tokio::sync::Notify>,
        }
        #[async_trait::async_trait]
        impl Client for GatedClient {
            async fn download(&self, _: &str) -> Result<Vec<u8>, Failure> {
                Err(Failure::Unavailable)
            }
            async fn lookup(&self, _: &str, _: &str, _: &str) -> Result<Value, Failure> {
                self.started.notify_one();
                self.release.notified().await;
                Err(Failure::Unavailable)
            }
            async fn nodes(
                &self,
                _: &str,
                _: &BTreeMap<String, String>,
            ) -> Result<Vec<Value>, Failure> {
                Ok(Vec::new())
            }
            async fn reward(
                &self,
                _: &str,
                _: &BTreeMap<String, String>,
                _: bool,
            ) -> Result<cashpilot_collectors_live::providers::mysterium::ClaimOutcome, Failure>
            {
                Err(Failure::Unavailable)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let checks = Arc::new(Checks::new(
            store.clone(),
            None,
            Arc::new(GatedClient {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            }),
            Settings {
                mode: String::new(),
                asn_url: String::new(),
                reputation_url: String::new(),
            },
        ));

        // Default local mode and explicit off mode return None from online_config().
        assert!(checks.online_config().is_none());
        store.set_config("ip_checks", "off").unwrap();
        assert!(checks.online_config().is_none());

        // Switch to online: online_config() returns Some.
        store.set_config("ip_checks", "online").unwrap();
        assert!(checks.online_config().is_some());

        // Queueing the same address twice while the first lookup is in flight spawns only one task.
        assert_eq!(Arc::strong_count(&checks), 1);
        checks.queue_background("1.1.1.1");
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .expect("first lookup should start");
        assert_eq!(
            Arc::strong_count(&checks),
            2,
            "first queue_background should spawn one task"
        );
        checks.queue_background("1.1.1.1");
        tokio::task::yield_now().await;
        assert_eq!(
            Arc::strong_count(&checks),
            2,
            "second queue_background for the same in-flight address must not spawn a duplicate task"
        );
        release.notify_waiters();
    }

    #[tokio::test]
    async fn refresh_custom_skips_lookup_when_paused_while_waiting_for_permit() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingClient {
            custom_calls: Arc<AtomicUsize>,
        }
        #[async_trait::async_trait]
        impl Client for CountingClient {
            async fn download(&self, _: &str) -> Result<Vec<u8>, Failure> {
                Err(Failure::Unavailable)
            }
            async fn lookup(&self, source: &str, _: &str, _: &str) -> Result<Value, Failure> {
                if source == "custom_url" {
                    self.custom_calls.fetch_add(1, Ordering::SeqCst);
                }
                Err(Failure::Unavailable)
            }
            async fn nodes(
                &self,
                _: &str,
                _: &BTreeMap<String, String>,
            ) -> Result<Vec<Value>, Failure> {
                Ok(Vec::new())
            }
            async fn reward(
                &self,
                _: &str,
                _: &BTreeMap<String, String>,
                _: bool,
            ) -> Result<cashpilot_collectors_live::providers::mysterium::ClaimOutcome, Failure>
            {
                Err(Failure::Unavailable)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);
        store.set_config("ip_checks", "online").unwrap();

        let custom_calls = Arc::new(AtomicUsize::new(0));
        let fixed_now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 6, 1, 12, 0, 0).unwrap();
        let checks = Arc::new(Checks::new(
            store,
            Some(fixed_now),
            Arc::new(CountingClient {
                custom_calls: Arc::clone(&custom_calls),
            }),
            Settings {
                mode: String::new(),
                asn_url: String::new(),
                reputation_url: "https://reputation.example/{ip}".into(),
            },
        ));

        // Hold all semaphore permits so the queued custom lookup blocks waiting for a permit.
        let permits = checks.custom_sem.available_permits() as u32;
        let held = checks.custom_sem.acquire_many(permits).await.unwrap();

        checks.queue_background("8.8.8.8");
        assert!(
            checks.queue.lock().unwrap().custom_busy.contains("8.8.8.8"),
            "queued address must be marked busy"
        );
        tokio::task::yield_now().await;

        // Simulate a 429 pause recorded while the task was waiting for a semaphore permit.
        checks.queue.lock().unwrap().custom_paused_until = checks.now() + 3600;
        drop(held);

        tokio::time::timeout(Duration::from_secs(5), async {
            while checks.queue.lock().unwrap().custom_busy.contains("8.8.8.8") {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("custom_busy must be released after refresh_custom exits");

        assert_eq!(
            custom_calls.load(Ordering::SeqCst),
            0,
            "paused custom lookup must not call the remote endpoint after acquiring a permit"
        );
    }
}
