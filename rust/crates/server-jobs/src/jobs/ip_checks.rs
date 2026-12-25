//! Startup step `ReadIpConfig` and hourly job `IpChecksHourly`, plus atomic
//! SQLite builders for the 8 local IP-quality blocklists (`ipq-<id>.sqlite`)
//! and the `ipgeo.sqlite` ASN table.
//!
//! Port of `app/main.py:_run_ip_checks_hourly`,
//! `app/ip_quality.py:73-381, 1168-1198`, and `app/ipgeo.py:44-245`.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cashpilot_config::IpChecks;
use cashpilot_scheduler::Outcome;
use chrono::Utc;
use flate2::read::MultiGzDecoder;
use ipnet::{Ipv4Net, Ipv6Net};
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::ServerJobs;

pub const OVERRIDE_IPGEO_KEY: &str = "ipgeo";
pub const OVERRIDE_IPLIST_PREFIX: &str = "iplist:";

pub const IPGEO_DEFAULT_URL: &str = "https://iptoasn.com/data/ip2asn-combined.tsv.gz";
pub const IPGEO_MAX_AGE_SECS: u64 = 7 * 86_400;
const IPGEO_TIMEOUT: Duration = Duration::from_secs(120);
const IPGEO_MIN_ROWS: usize = 1_000;
const IPGEO_MAX_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;
const IPGEO_MAX_TABLE_BYTES: usize = 512 * 1024 * 1024;
const IPGEO_MAX_LINE_BYTES: usize = 4_096;
const IPGEO_MAX_ROWS: usize = 3_000_000;
const IPGEO_MAX_BAD_LINES: usize = 1_000;

const LIST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LIST_BYTES: usize = 16 * 1024 * 1024;
const MAX_LIST_LINE: usize = 2_048;
const MAX_LIST_ROWS: usize = 2_000_000;
const MAX_BAD_LINES: usize = 1_000;
const MIN_PREFIX_V4: u8 = 8;
const MIN_PREFIX_V6: u8 = 16;
const MAX_ASN: u64 = 4_294_967_295;
const DAY: u64 = 86_400;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Nets,
    Asns,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ListParser {
    PlainNets,
    PlainAsns,
    DropNets,
    DropAsns,
}

pub struct ListSpec {
    pub id: &'static str,
    pub urls: &'static [&'static str],
    pub kind: ListKind,
    pub parser: ListParser,
    pub max_age: u64,
    pub min_rows: usize,
}

pub const LISTS: &[ListSpec] = &[
    ListSpec {
        id: "dc",
        urls: &[
            "https://raw.githubusercontent.com/X4BNet/lists_vpn/main/output/datacenter/ipv4.txt",
            "https://raw.githubusercontent.com/X4BNet/lists_vpn/main/output/datacenter/ipv6.txt",
        ],
        kind: ListKind::Nets,
        parser: ListParser::PlainNets,
        max_age: DAY,
        min_rows: 1000,
    },
    ListSpec {
        id: "dc_asn",
        urls: &["https://raw.githubusercontent.com/X4BNet/lists_vpn/main/input/datacenter/ASN.txt"],
        kind: ListKind::Asns,
        parser: ListParser::PlainAsns,
        max_age: DAY,
        min_rows: 100,
    },
    ListSpec {
        id: "vpn",
        urls: &[
            "https://raw.githubusercontent.com/X4BNet/lists_vpn/main/output/vpn/ipv4.txt",
            "https://raw.githubusercontent.com/X4BNet/lists_vpn/main/output/vpn/ipv6.txt",
        ],
        kind: ListKind::Nets,
        parser: ListParser::PlainNets,
        max_age: DAY,
        min_rows: 100,
    },
    ListSpec {
        id: "vpn_asn",
        urls: &["https://raw.githubusercontent.com/X4BNet/lists_vpn/main/input/vpn/ASN.txt"],
        kind: ListKind::Asns,
        parser: ListParser::PlainAsns,
        max_age: DAY,
        min_rows: 5,
    },
    ListSpec {
        id: "tor",
        urls: &["https://check.torproject.org/torbulkexitlist"],
        kind: ListKind::Nets,
        parser: ListParser::PlainNets,
        max_age: 6 * 3600,
        min_rows: 100,
    },
    ListSpec {
        id: "drop",
        urls: &[
            "https://www.spamhaus.org/drop/drop_v4.json",
            "https://www.spamhaus.org/drop/drop_v6.json",
        ],
        kind: ListKind::Nets,
        parser: ListParser::DropNets,
        max_age: DAY,
        min_rows: 100,
    },
    ListSpec {
        id: "drop_asn",
        urls: &["https://www.spamhaus.org/drop/asndrop.json"],
        kind: ListKind::Asns,
        parser: ListParser::DropAsns,
        max_age: DAY,
        min_rows: 50,
    },
    ListSpec {
        id: "ipsum",
        urls: &["https://raw.githubusercontent.com/stamparm/ipsum/master/levels/3.txt"],
        kind: ListKind::Nets,
        parser: ListParser::PlainNets,
        max_age: DAY,
        min_rows: 100,
    },
];

/// Port of `app/ipgeo.py:key`: 32 lowercase hex digits of IPv6 form (IPv4 mapped as `::ffff:a.b.c.d`).
pub fn ip_key(ip: &str) -> Option<String> {
    let addr: IpAddr = ip.trim().parse().ok()?;
    let v6 = match addr {
        IpAddr::V4(v4) => v4.to_ipv6_mapped(),
        IpAddr::V6(v6) => v6,
    };
    Some(u128_hex(u128::from_be_bytes(v6.octets())))
}

fn u128_hex(n: u128) -> String {
    format!("{n:032x}")
}

fn ip_to_u128(addr: IpAddr) -> u128 {
    let v6: Ipv6Addr = match addr {
        IpAddr::V4(v4) => v4.to_ipv6_mapped(),
        IpAddr::V6(v6) => v6,
    };
    u128::from_be_bytes(v6.octets())
}

fn db_dir(jobs: &ServerJobs) -> PathBuf {
    jobs.store
        .db_path()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| jobs.settings.common.data_dir.clone())
}

/// Resolve IP-check mode (`app/ip_quality.py:mode`): env override wins over DB config; default `"local"`.
pub fn resolve_mode(jobs: &ServerJobs, db_value: Option<&str>) -> String {
    if let Some(override_mode) = jobs.settings.ip_checks_override {
        return match override_mode {
            IpChecks::Off => "off",
            IpChecks::Local => "local",
            IpChecks::Online => "online",
        }
        .to_owned();
    }
    match db_value.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("off") => "off".to_owned(),
        Some("local") => "local".to_owned(),
        Some("online") => "online".to_owned(),
        _ => "local".to_owned(),
    }
}

/// Startup step `ReadIpConfig` (`app/ip_quality.py:read_config`).
pub fn read_ip_config(jobs: &ServerJobs) -> Result<String, String> {
    let config = jobs.store.get_all_config().map_err(|e| e.to_string())?;
    let mode = resolve_mode(jobs, config.get("ip_checks").map(String::as_str));
    jobs.ip_checks.set_mode(mode.clone());
    Ok(mode)
}

fn file_age_secs(path: &Path, now_unix: u64) -> Option<u64> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(now_unix.saturating_sub(mtime))
}

fn now_unix_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Port of `app/ip_quality.py:lists_due`.
pub fn lists_due(dir: &Path, now_unix: u64) -> Vec<&'static ListSpec> {
    LISTS
        .iter()
        .filter(|spec| {
            let path = dir.join(format!("ipq-{}.sqlite", spec.id));
            file_age_secs(&path, now_unix).is_none_or(|age| age > spec.max_age)
        })
        .collect()
}

/// Port of `app/ipgeo.py:needs_refresh`.
pub fn ipgeo_needs_refresh(jobs: &ServerJobs, now_unix: u64) -> bool {
    let url = ipgeo_url(jobs);
    if url.is_empty() {
        return false;
    }
    let path = db_dir(jobs).join("ipgeo.sqlite");
    file_age_secs(&path, now_unix).is_none_or(|age| age > IPGEO_MAX_AGE_SECS)
}

fn ipgeo_url(jobs: &ServerJobs) -> String {
    if let Some(ov) = jobs.overrides.get(OVERRIDE_IPGEO_KEY) {
        return ov.to_owned();
    }
    match &jobs.settings.activity_asn_url {
        Some(url) => url.trim().to_owned(),
        None => String::new(),
    }
}

fn collapse_ranges(mut ranges: Vec<(u128, u128)>) -> Vec<(String, String)> {
    if ranges.is_empty() {
        return Vec::new();
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u128, u128)> = Vec::with_capacity(ranges.len());
    let mut cur = ranges[0];
    for (s, e) in ranges.into_iter().skip(1) {
        if s <= cur.1.saturating_add(1) {
            if e > cur.1 {
                cur.1 = e;
            }
        } else {
            merged.push(cur);
            cur = (s, e);
        }
    }
    merged.push(cur);
    merged
        .into_iter()
        .map(|(s, e)| (u128_hex(s), u128_hex(e)))
        .collect()
}

fn parse_net_item(item: &str) -> Option<(u128, u128)> {
    let trimmed = item.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(net) = trimmed.parse::<Ipv4Net>() {
        if net.prefix_len() < MIN_PREFIX_V4 {
            return None;
        }
        return Some((
            ip_to_u128(IpAddr::V4(net.network())),
            ip_to_u128(IpAddr::V4(net.broadcast())),
        ));
    }
    if let Ok(net) = trimmed.parse::<Ipv6Net>() {
        if net.prefix_len() < MIN_PREFIX_V6 {
            return None;
        }
        return Some((
            ip_to_u128(IpAddr::V6(net.network())),
            ip_to_u128(IpAddr::V6(net.broadcast())),
        ));
    }
    if let Ok(addr) = trimmed.parse::<IpAddr>() {
        let k = ip_to_u128(addr);
        return Some((k, k));
    }
    None
}

/// Build one `ipq-<id>.sqlite` atomically via `.sqlite.tmp` -> rename.
pub fn build_list_db(
    spec: &ListSpec,
    texts: &[String],
    target: &Path,
    min_rows_override: Option<usize>,
) -> Result<usize, String> {
    let min_rows = min_rows_override.unwrap_or(spec.min_rows);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = target.with_extension("sqlite.tmp");
    let journal = tmp.with_file_name(format!(
        "{}-journal",
        tmp.file_name().and_then(|n| n.to_str()).unwrap_or("tmp")
    ));
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_file(&journal);

    let (net_rows, asn_rows, row_count) = match spec.kind {
        ListKind::Nets => {
            let mut ranges: Vec<(u128, u128)> = Vec::new();
            let mut bad = 0usize;
            for text in texts {
                for line in text.lines() {
                    if line.len() > MAX_LIST_LINE {
                        return Err("list line longer than any real one".into());
                    }
                    let items: Vec<Option<String>> = match spec.parser {
                        ListParser::PlainNets => {
                            let clean = line.split('#').next().unwrap_or("").trim();
                            if clean.is_empty() {
                                continue;
                            }
                            vec![Some(clean.to_owned())]
                        }
                        ListParser::DropNets => {
                            let clean = line.trim();
                            if clean.is_empty() {
                                continue;
                            }
                            match serde_json::from_str::<Value>(clean) {
                                Ok(Value::Object(obj)) => {
                                    if let Some(cidr) = obj.get("cidr").and_then(Value::as_str) {
                                        vec![Some(cidr.to_owned())]
                                    } else {
                                        continue;
                                    }
                                }
                                _ => vec![None],
                            }
                        }
                        _ => unreachable!(),
                    };
                    for item in items {
                        match item.as_deref().and_then(parse_net_item) {
                            Some(range) => {
                                ranges.push(range);
                                if ranges.len() > MAX_LIST_ROWS {
                                    return Err("more rows than any real list".into());
                                }
                            }
                            None => {
                                bad += 1;
                                if bad > MAX_BAD_LINES {
                                    return Err("too many lines that are not addresses".into());
                                }
                            }
                        }
                    }
                }
            }
            let collapsed = collapse_ranges(ranges);
            let merged_count = collapsed.len();
            if merged_count < min_rows {
                return Err(format!(
                    "{}: {} rows, fewer than any real list",
                    spec.id, merged_count
                ));
            }
            (collapsed, Vec::new(), merged_count)
        }
        ListKind::Asns => {
            let mut asns: BTreeSet<u64> = BTreeSet::new();
            let mut bad = 0usize;
            for text in texts {
                for line in text.lines() {
                    if line.len() > MAX_LIST_LINE {
                        return Err("list line longer than any real one".into());
                    }
                    let parsed: Option<u64> = match spec.parser {
                        ListParser::PlainAsns => {
                            let clean = line.split('#').next().unwrap_or("").trim();
                            if clean.is_empty() {
                                continue;
                            }
                            let tok = clean.split_whitespace().next().unwrap_or("");
                            let digits = tok
                                .strip_prefix("AS")
                                .or_else(|| tok.strip_prefix("as"))
                                .unwrap_or(tok);
                            digits.parse::<u64>().ok()
                        }
                        ListParser::DropAsns => {
                            let clean = line.trim();
                            if clean.is_empty() {
                                continue;
                            }
                            match serde_json::from_str::<Value>(clean) {
                                Ok(Value::Object(obj)) => match obj.get("asn") {
                                    Some(v) => v.as_u64(),
                                    None => continue,
                                },
                                _ => None,
                            }
                        }
                        _ => unreachable!(),
                    };
                    match parsed {
                        Some(asn) if (1..=MAX_ASN).contains(&asn) => {
                            asns.insert(asn);
                            if asns.len() > MAX_LIST_ROWS {
                                return Err("more rows than any real list".into());
                            }
                        }
                        _ => {
                            bad += 1;
                            if bad > MAX_BAD_LINES {
                                return Err("too many lines that are not ASNs".into());
                            }
                        }
                    }
                }
            }
            let count = asns.len();
            if count < min_rows {
                return Err(format!(
                    "{}: {} rows, fewer than any real list",
                    spec.id, count
                ));
            }
            (Vec::new(), asns.into_iter().collect(), count)
        }
    };
    let write_res = (|| -> Result<(), String> {
        let mut conn = Connection::open(&tmp).map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        match spec.kind {
            ListKind::Nets => {
                tx.execute(
                    "CREATE TABLE nets (start TEXT PRIMARY KEY, end TEXT NOT NULL) WITHOUT ROWID",
                    [],
                )
                .map_err(|e| e.to_string())?;
                let mut stmt = tx
                    .prepare("INSERT OR REPLACE INTO nets VALUES (?1, ?2)")
                    .map_err(|e| e.to_string())?;
                for (s, e) in &net_rows {
                    stmt.execute(params![s, e]).map_err(|e| e.to_string())?;
                }
            }
            ListKind::Asns => {
                tx.execute("CREATE TABLE asns (asn INTEGER PRIMARY KEY)", [])
                    .map_err(|e| e.to_string())?;
                let mut stmt = tx
                    .prepare("INSERT OR IGNORE INTO asns VALUES (?1)")
                    .map_err(|e| e.to_string())?;
                for &asn in &asn_rows {
                    stmt.execute([asn as i64]).map_err(|e| e.to_string())?;
                }
            }
        }
        tx.execute("CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT)", [])
            .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO meta VALUES ('rows', ?1), ('built_at', ?2)",
            params![row_count.to_string(), Utc::now().to_rfc3339()],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&journal);
        return Err(err);
    }
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })?;
    Ok(row_count)
}

/// Build `ipgeo.sqlite` atomically from gzipped TSV bytes (`app/ipgeo.py:build`).
pub fn build_ipgeo_from_gzip(
    gz_bytes: &[u8],
    target: &Path,
    min_rows_override: Option<usize>,
) -> Result<usize, String> {
    if gz_bytes.len() > IPGEO_MAX_DOWNLOAD_BYTES {
        return Err("download larger than real table".into());
    }
    let min_rows = min_rows_override.unwrap_or(IPGEO_MIN_ROWS);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = target.with_extension("sqlite.tmp");
    let _ = std::fs::remove_file(&tmp);

    let write_res = (|| -> Result<usize, String> {
        let decoder = MultiGzDecoder::new(gz_bytes);
        let mut reader = BufReader::new(decoder.take((IPGEO_MAX_TABLE_BYTES + 1) as u64));
        let mut conn = Connection::open(&tmp).map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "CREATE TABLE ranges (start TEXT PRIMARY KEY, end TEXT NOT NULL, asn INTEGER, cc TEXT, name TEXT) WITHOUT ROWID",
            [],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT)", [])
            .map_err(|e| e.to_string())?;

        let mut stmt = tx
            .prepare("INSERT OR REPLACE INTO ranges VALUES (?1, ?2, ?3, ?4, ?5)")
            .map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        let mut total_bytes = 0usize;
        let mut rows = 0usize;
        let mut bad = 0usize;
        loop {
            buf.clear();
            let n = reader
                .by_ref()
                .take((IPGEO_MAX_LINE_BYTES + 1) as u64)
                .read_until(b'\n', &mut buf)
                .map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            if n > IPGEO_MAX_LINE_BYTES {
                return Err("line longer than any real table".into());
            }
            total_bytes += n;
            if total_bytes > IPGEO_MAX_TABLE_BYTES {
                return Err("table unpacks more than real".into());
            }
            let line = String::from_utf8_lossy(&buf);
            let parts: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
            let parsed = if parts.len() >= 5 {
                match (ip_key(parts[0]), ip_key(parts[1]), parts[2].parse::<i64>()) {
                    (Some(s), Some(e), Ok(asn)) if asn >= 0 => {
                        Some((s, e, asn, parts[3], parts[4]))
                    }
                    _ => None,
                }
            } else {
                None
            };
            let Some((start, end, asn, raw_cc, raw_name)) = parsed else {
                bad += 1;
                if bad > IPGEO_MAX_BAD_LINES {
                    return Err("too many lines not in table format".into());
                }
                continue;
            };
            if asn == 0 {
                continue;
            }
            let cc_up = raw_cc.trim().to_ascii_uppercase();
            let cc = if cc_up.len() == 2 && cc_up.bytes().all(|b| b.is_ascii_alphabetic()) {
                cc_up
            } else {
                String::new()
            };
            let name: String = raw_name.trim().chars().take(64).collect();
            rows += 1;
            if rows > IPGEO_MAX_ROWS {
                return Err("table has more ranges than real".into());
            }
            stmt.execute(params![start, end, asn, cc, name])
                .map_err(|e| e.to_string())?;
        }
        drop(stmt);
        let stored_rows: usize = tx
            .query_row("SELECT COUNT(*) FROM ranges", [], |r| r.get::<_, i64>(0))
            .map_err(|e| e.to_string())?
            .try_into()
            .unwrap_or(0);
        if stored_rows < min_rows {
            return Err(format!("table too small ({stored_rows} rows)"));
        }
        tx.execute(
            "INSERT INTO meta VALUES ('rows', ?1), ('built_at', ?2)",
            params![stored_rows.to_string(), Utc::now().to_rfc3339()],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(stored_rows)
    })();

    match write_res {
        Ok(rows) => {
            std::fs::rename(&tmp, target).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                e.to_string()
            })?;
            Ok(rows)
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(err)
        }
    }
}

/// Single process-wide lock shared by the hourly `ipgeo` refresh and the "Download now"
/// HTTP route (`app/ipgeo.py:_lock`), preventing concurrent builds from clobbering `ipgeo.sqlite.tmp`.
pub fn shared_ipgeo_lock() -> std::sync::Arc<tokio::sync::Mutex<()>> {
    static LOCK: std::sync::OnceLock<std::sync::Arc<tokio::sync::Mutex<()>>> =
        std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

async fn fetch_https_bytes(
    jobs: &ServerJobs,
    url: &str,
    idle_timeout: Duration,
    max_bytes: usize,
    require_https: bool,
) -> Result<Vec<u8>, String> {
    let mut current = url.to_owned();
    let total_timeout = idle_timeout.saturating_mul(5);
    let client = jobs
        .client
        .clone()
        .with_timeout(total_timeout)
        .with_idle_timeout(idle_timeout)
        .with_max_body(max_bytes + 1);
    for _ in 0..6 {
        if require_https && !current.to_ascii_lowercase().starts_with("https://") {
            return Err("list URL must use https".into());
        }
        let resp = client
            .get(
                &current,
                &[("User-Agent", crate::jobs::update_check::NEUTRAL_USER_AGENT)],
                None,
                false,
            )
            .await
            .map_err(|e| e.to_string())?;
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = resp.headers.get("location").and_then(|v| v.first()) else {
                return Err("redirect missing location".into());
            };
            let base = url::Url::parse(&current).map_err(|e| e.to_string())?;
            let next = base.join(loc).map_err(|e| e.to_string())?;
            if require_https && next.scheme() != "https" {
                return Err("download redirected off https".into());
            }
            current = next.to_string();
            continue;
        }
        if !(200..300).contains(&resp.status) {
            return Err(format!("HTTP {}", resp.status));
        }
        if resp.body.len() > max_bytes {
            return Err("download exceeded size cap".into());
        }
        return Ok(resp.body.to_vec());
    }
    Err("too many redirects".into())
}

/// Download and atomically rebuild `ipgeo.sqlite` if due (single-flight).
pub async fn refresh_ipgeo_if_due(
    jobs: &ServerJobs,
    now_unix: u64,
    min_rows_override: Option<usize>,
) -> Result<Option<usize>, String> {
    if !ipgeo_needs_refresh(jobs, now_unix) {
        return Ok(None);
    }
    let lock = shared_ipgeo_lock();
    let Ok(guard) = lock.try_lock_owned() else {
        return Ok(None);
    };
    let url = ipgeo_url(jobs);
    if url.is_empty() {
        return Ok(None);
    }
    let require_https = url.to_ascii_lowercase().starts_with("https://");
    let bytes = match fetch_https_bytes(
        jobs,
        &url,
        IPGEO_TIMEOUT,
        IPGEO_MAX_DOWNLOAD_BYTES,
        require_https,
    )
    .await
    {
        Ok(b) => b,
        Err(err) => {
            eprintln!("ipgeo download failed: {err}");
            return Err(err);
        }
    };
    let target = db_dir(jobs).join("ipgeo.sqlite");
    let rows = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        build_ipgeo_from_gzip(&bytes, &target, min_rows_override)
    })
    .await
    .map_err(|e| e.to_string())?;
    match rows {
        Ok(n) => Ok(Some(n)),
        Err(err) => {
            eprintln!("ipgeo build failed: {err}");
            Err(err)
        }
    }
}

/// Download and atomically rebuild any due blocklists (single-flight).
pub async fn refresh_lists_if_due(
    jobs: &ServerJobs,
    now_unix: u64,
    min_rows_override: Option<usize>,
) -> usize {
    let Ok(_guard) = jobs.ip_checks.lists_lock.try_lock() else {
        return 0;
    };
    let dir = db_dir(jobs);
    let due = lists_due(&dir, now_unix);
    let mut refreshed = 0usize;
    for spec in due {
        let mut texts = Vec::with_capacity(spec.urls.len());
        let mut ok = true;
        for (idx, &default_url) in spec.urls.iter().enumerate() {
            let override_key = if spec.urls.len() == 1 {
                format!("{OVERRIDE_IPLIST_PREFIX}{}", spec.id)
            } else {
                format!("{OVERRIDE_IPLIST_PREFIX}{}:{idx}", spec.id)
            };
            let url = jobs.overrides.get(&override_key).unwrap_or(default_url);
            match fetch_https_bytes(jobs, url, LIST_TIMEOUT, MAX_LIST_BYTES, true).await {
                Ok(bytes) => texts.push(String::from_utf8_lossy(&bytes).into_owned()),
                Err(err) => {
                    eprintln!("IP blocklist '{}' download failed: {err}", spec.id);
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let target = dir.join(format!("ipq-{}.sqlite", spec.id));
        match tokio::task::spawn_blocking(move || {
            build_list_db(spec, &texts, &target, min_rows_override)
        })
        .await
        {
            Ok(Ok(_)) => refreshed += 1,
            Ok(Err(err)) => eprintln!("IP blocklist '{}' build failed: {err}", spec.id),
            Err(err) => eprintln!("IP blocklist '{}' build task failed: {err}", spec.id),
        }
    }
    refreshed
}

/// Job: `IpChecksHourly` (`app/main.py:_run_ip_checks_hourly`).
pub async fn run_ip_checks_hourly(jobs: &ServerJobs) -> Outcome {
    run_ip_checks_hourly_at(jobs, now_unix_u64(), None).await
}

/// Deterministic entry point for tests (custom clock + optional min_rows override for compact fixtures).
pub async fn run_ip_checks_hourly_at(
    jobs: &ServerJobs,
    now_unix: u64,
    min_rows_override: Option<usize>,
) -> Outcome {
    let mode_res = {
        let jobs_c = jobs.clone();
        tokio::task::spawn_blocking(move || read_ip_config(&jobs_c))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r)
    };
    let mode = match mode_res {
        Ok(m) => m,
        Err(err) => {
            eprintln!("IpChecksHourly: failed to read IP checks config: {err}");
            jobs.mark_job_error_logged(cashpilot_scheduler::Job::IpChecksHourly);
            return Outcome::Failed;
        }
    };
    if mode != "off" {
        let _ = refresh_lists_if_due(jobs, now_unix, min_rows_override).await;
        let _ = refresh_ipgeo_if_due(jobs, now_unix, min_rows_override).await;
    }
    // 30-day cache retention purge runs unconditionally regardless of mode.
    let purge_res = {
        let store = jobs.store.clone();
        tokio::task::spawn_blocking(move || store.purge_ip_checks_cache(now_unix as f64))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()))
    };
    if let Err(err) = purge_res {
        eprintln!("IpChecksHourly: cache purge failed: {err}");
        jobs.mark_job_error_logged(cashpilot_scheduler::Job::IpChecksHourly);
        return Outcome::Failed;
    }
    Outcome::Success
}
