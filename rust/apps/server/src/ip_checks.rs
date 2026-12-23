//! SQLite IP quality cache, local reputation signals and asynchronous refresh queue.
use crate::outside::{Client, Failure};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use flate2::read::MultiGzDecoder;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Read},
    net::IpAddr,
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
pub fn build_asn(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let tmp = path.with_extension("sqlite.tmp");
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        if tmp.try_exists()? {
            std::fs::remove_file(&tmp)?
        }
        let mut db = Connection::open(&tmp)?;
        let tx = db.transaction()?;
        tx.execute_batch("CREATE TABLE ranges(start TEXT PRIMARY KEY,end TEXT NOT NULL,asn INTEGER,cc TEXT,name TEXT) WITHOUT ROWID;CREATE TABLE meta(k TEXT PRIMARY KEY,v TEXT)")?;
        let mut inserted = 0;
        let mut bad = 0;
        let mut size = 0;
        let mut input = BufReader::new(MultiGzDecoder::new(bytes));
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let n = input.by_ref().take(4097).read_until(b'\n', &mut buf)?;
            if n == 0 {
                break;
            }
            size += n;
            if n > 4096 || size > 512 * 1024 * 1024 {
                return Err("table too large".into());
            }
            let line = String::from_utf8_lossy(&buf);
            let mut cols = line.split('\t');
            let (Some(start), Some(end), Some(asn), Some(cc), Some(name)) = (
                cols.next().and_then(key),
                cols.next().and_then(key),
                cols.next().and_then(|s| s.parse::<u32>().ok()),
                cols.next(),
                cols.next(),
            ) else {
                bad += 1;
                if bad > 1000 {
                    return Err("invalid table".into());
                }
                continue;
            };
            if asn == 0 {
                continue;
            }
            let cc = cc.trim().to_uppercase();
            let cc = if cc.len() == 2 && cc.chars().all(char::is_alphabetic) {
                cc.as_str()
            } else {
                ""
            };
            inserted += 1;
            if inserted > 3_000_000 {
                return Err("too many ranges".into());
            }
            tx.execute(
                "INSERT OR REPLACE INTO ranges VALUES(?,?,?,?,?)",
                params![
                    start,
                    end,
                    asn,
                    cc,
                    name.trim().chars().take(64).collect::<String>()
                ],
            )?;
        }
        if inserted < 1000 {
            return Err("truncated table".into());
        }
        tx.execute(
            "INSERT INTO meta VALUES ('rows',?),('built_at',?)",
            params![inserted.to_string(), Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        drop(db);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result.map_err(|_| Failure::Unavailable)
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
    pub download: Arc<tokio::sync::Mutex<()>>,
    queue: Mutex<Pending>,
    serial: tokio::sync::Mutex<BTreeMap<String, tokio::time::Instant>>,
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
            download: Default::default(),
            queue: Default::default(),
            serial: Default::default(),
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
}
