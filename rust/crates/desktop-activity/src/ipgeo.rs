//! Local ASN/country lookup table (`ipgeo.sqlite`) and downloader.
//!
//! Ported line-for-line from Go `internal/activity/ipgeo.go:28-381` and `activity_sampler.go:379-398`.

use chrono::Utc;
use flate2::read::GzDecoder;
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};
use tokio::io::AsyncWriteExt;

static RUSTLS_PROVIDER_INIT: Once = Once::new();

/// Numbers each download's temporary gzip so no two attempts share a path.
static GZ_ATTEMPT: AtomicU64 = AtomicU64::new(0);

fn ensure_rustls_provider() {
    RUSTLS_PROVIDER_INIT.call_once(|| {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

pub const IPGEO_URL: &str = "https://iptoasn.com/data/ip2asn-combined.tsv.gz";
pub const IPGEO_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
pub const IPGEO_TIMEOUT: Duration = Duration::from_secs(120);
pub const IPGEO_MIN_ROWS: usize = 1000;
pub const IPGEO_MAX_ROWS: usize = 3_000_000;
pub const IPGEO_MAX_DOWN: u64 = 64 << 20;
pub const IPGEO_MAX_TABLE: u64 = 512 << 20;
pub const IPGEO_MAX_LINE: usize = 4096;
pub const IPGEO_MAX_BAD: usize = 1000;
pub const IPGEO_FILE_NAME: &str = "ipgeo.sqlite";
pub const IPGEO_LOCK_NAME: &str = "ipgeo.lock";
const IPGEO_BATCH_COUNT: usize = 5000;

/// Error returned when a download is requested while another is already running
/// (`internal/activity/ipgeo.go:57`).
pub const ERR_DOWNLOAD_BUSY: &str = "a download is already running";

/// Network label and country code (`internal/activity/ipgeo.go:43-46`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Geo {
    pub asn: String,
    pub cc: String,
}

/// Raw AS row from `ipgeo.sqlite` (`internal/activity/ipgeo.go:112-116`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AsRow {
    pub asn: i64,
    pub name: String,
    pub cc: String,
}

/// Status of the local network table (`internal/activity/ipgeo.go:75-79`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpGeoStatus {
    pub present: bool,
    pub age_seconds: Option<i64>,
    pub rows: Option<i64>,
}

/// 32-hex key of an IP address, IPv4 mapped into IPv6 (`::ffff:a.b.c.d`), or `""`
/// (`internal/activity/ipgeo.go:62-72`).
pub fn ip_key(ip: &str) -> String {
    let Ok(addr) = ip.trim().parse::<IpAddr>() else {
        return String::new();
    };
    let octets = match addr {
        IpAddr::V4(v4) => v4.to_ipv6_mapped().octets(),
        IpAddr::V6(v6) => v6.octets(),
    };
    hex::encode(octets)
}

struct BusyGuard<'a>(&'a AtomicBool);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Local network table under the app's data directory (`internal/activity/ipgeo.go:49-54`).
pub struct IpGeo {
    pub dir: PathBuf,
    pub url: String,
    busy: AtomicBool,
}

impl IpGeo {
    pub fn new(dir: impl Into<PathBuf>, url: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            url: url.into(),
            busy: AtomicBool::new(false),
        }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(IPGEO_FILE_NAME)
    }

    /// Report whether the table is present, how old it is, and how many ranges it holds
    /// (`internal/activity/ipgeo.go:82-99`).
    pub fn status(&self) -> IpGeoStatus {
        let path = self.path();
        let Ok(meta) = fs::metadata(&path) else {
            return IpGeoStatus::default();
        };
        let Ok(conn) = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            return IpGeoStatus::default();
        };
        let Ok(rows_str) =
            conn.query_row::<String, _, _>("SELECT v FROM meta WHERE k = 'rows'", [], |r| r.get(0))
        else {
            return IpGeoStatus::default();
        };
        let age = meta
            .modified()
            .ok()
            .and_then(|m| SystemTime::now().duration_since(m).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let n = rows_str.parse::<i64>().unwrap_or(0);
        IpGeoStatus {
            present: true,
            age_seconds: Some(age),
            rows: Some(n),
        }
    }

    /// True when the table is missing or older than `IPGEO_MAX_AGE`
    /// (`internal/activity/ipgeo.go:102-108`).
    pub fn needs_refresh(&self) -> bool {
        if self.url.is_empty() {
            return false;
        }
        let Ok(meta) = fs::metadata(self.path()) else {
            return true;
        };
        let Ok(mtime) = meta.modified() else {
            return true;
        };
        SystemTime::now()
            .duration_since(mtime)
            .map(|d| d > IPGEO_MAX_AGE)
            .unwrap_or(false)
    }

    /// Look up network label (`AS<n> <name>`, truncated to 80 chars) and country code
    /// (`internal/activity/ipgeo.go:120-130`).
    pub fn lookup(&self, ips: &[String]) -> BTreeMap<String, Geo> {
        let mut found = BTreeMap::new();
        for (ip, row) in self.as_rows(ips) {
            let mut label = format!("AS{} {}", row.asn, row.name).trim().to_owned();
            if label.len() > 80 {
                // Match Go byte-slice truncation safely on UTF-8 char boundary.
                let mut end = 80;
                while end > 0 && !label.is_char_boundary(end) {
                    end -= 1;
                }
                label.truncate(end);
            }
            found.insert(
                ip,
                Geo {
                    asn: label,
                    cc: row.cc,
                },
            );
        }
        found
    }

    /// Look up raw AS rows locally (`internal/activity/ipgeo.go:134-169`).
    pub fn as_rows(&self, ips: &[String]) -> BTreeMap<String, AsRow> {
        let mut found = BTreeMap::new();
        if ips.is_empty() {
            return found;
        }
        let path = self.path();
        if fs::metadata(&path).is_err() {
            return found;
        }
        let Ok(conn) = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            return found;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT end, asn, cc, name FROM ranges WHERE start <= ?1 ORDER BY start DESC LIMIT 1",
        ) else {
            return found;
        };
        for ip in ips {
            if found.contains_key(ip) {
                continue;
            }
            let k = ip_key(ip);
            if k.is_empty() {
                continue;
            }
            match stmt.query_row(params![&k], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            }) {
                Ok((end, asn, cc, name)) => {
                    if k <= end {
                        found.insert(ip.clone(), AsRow { asn, name, cc });
                    }
                }
                Err(rusqlite::Error::QueryReturnedNoRows) => continue,
                Err(_) => return BTreeMap::new(),
            }
        }
        found
    }

    /// Build `ipgeo.sqlite` from a TSV reader into a temp file, then move into place
    /// (`internal/activity/ipgeo.go:243-260`).
    pub fn build<R: Read>(&self, reader: R) -> Result<usize, String> {
        self.build_with_limits(reader, IPGEO_MIN_ROWS, IPGEO_MAX_ROWS)
    }

    /// Build `ipgeo.sqlite` with explicit row limits (used by tests to verify `IPGEO_MAX_ROWS`).
    pub fn build_with_limits<R: Read>(
        &self,
        reader: R,
        min_rows: usize,
        max_rows: usize,
    ) -> Result<usize, String> {
        self.build_with_table_limit(reader, min_rows, max_rows, IPGEO_MAX_TABLE)
    }

    /// Build `ipgeo.sqlite` with explicit row limits and an explicit cap on the
    /// unpacked table size (used by tests to verify the size cap without 512 MiB of input).
    pub fn build_with_table_limit<R: Read>(
        &self,
        reader: R,
        min_rows: usize,
        max_rows: usize,
        max_table: u64,
    ) -> Result<usize, String> {
        build_table_at(&self.dir, reader, min_rows, max_rows, max_table)
    }

    /// Download and build the table, guarded by an in-process lock and a cross-process
    /// lock file `ipgeo.lock` (`internal/activity/ipgeo.go:172-233`, `activity_sampler.go:383-398`).
    pub async fn download(&self) -> Result<usize, String> {
        if self.url.is_empty() {
            return Err("disabled".to_owned());
        }
        if self
            .busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err(ERR_DOWNLOAD_BUSY.to_owned());
        }
        let _guard = BusyGuard(&self.busy);
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| e.to_string())?;

        // Cross-process non-blocking file lock (`activity_sampler.go:391`).
        let lock_path = self.dir.join(IPGEO_LOCK_NAME);
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| e.to_string())?;
        if lock_file.try_lock_exclusive().is_err() {
            return Err(ERR_DOWNLOAD_BUSY.to_owned());
        }
        // A dropped attempt (the app quit mid-download) leaves its gzip behind. While
        // this process holds the lock no live attempt owns one, so clear them all here,
        // the legacy fixed name included; Go truncates its one fixed file each time
        // (`ipgeo.go:208-210`).
        remove_stale_gz(&self.dir);

        ensure_rustls_provider();
        let source_https = self.url.to_ascii_lowercase().starts_with("https://");
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            if source_https && attempt.url().scheme() != "https" {
                attempt.error("the download was redirected off https")
            } else if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        });
        let client = reqwest::Client::builder()
            .timeout(IPGEO_TIMEOUT)
            .redirect(policy)
            .build()
            .map_err(|e| e.to_string())?;

        let mut resp = client
            .get(&self.url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        // Exact HTTP 200 required (Go `ipgeo.go:205`: `resp.StatusCode != http.StatusOK`).
        if resp.status() != reqwest::StatusCode::OK {
            let _ = lock_file.unlock();
            return Err(format!("download: HTTP {}", resp.status().as_u16()));
        }

        // Each attempt gets its own file, so a dropped attempt's late open or write
        // cannot touch a later one. Go uses one fixed name (`ipgeo.go:208-210`), but
        // its download never leaves file I/O running past the lock.
        let gz_path = self.dir.join(format!(
            "ipgeo.tsv.gz.{}.{}.tmp",
            std::process::id(),
            GZ_ATTEMPT.fetch_add(1, Ordering::Relaxed)
        ));
        let write_res = async {
            let mut file = tokio::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&gz_path)
                .await
                .map_err(|e| e.to_string())?;
            let mut downloaded: u64 = 0;
            while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                if downloaded > IPGEO_MAX_DOWN {
                    return Err("the download is larger than the real table".to_owned());
                }
                file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            }
            file.flush().await.map_err(|e| e.to_string())?;
            Ok(())
        }
        .await;

        // The blocking builder owns the file lock and the download's cleanup: if this
        // future is dropped while it builds, the detached builder still holds the lock
        // until it is done, so no second refresh can take it and remove the temporary
        // table under it.
        match write_res {
            Ok(()) => {
                let dir = self.dir.clone();
                let gz_for_build = gz_path.clone();
                tokio::task::spawn_blocking(move || {
                    let res = File::open(&gz_for_build)
                        .map_err(|e| e.to_string())
                        .and_then(|f| {
                            build_table_at(
                                &dir,
                                GzDecoder::new(f).take(IPGEO_MAX_TABLE + 1),
                                IPGEO_MIN_ROWS,
                                IPGEO_MAX_ROWS,
                                IPGEO_MAX_TABLE,
                            )
                        });
                    let _ = fs::remove_file(&gz_for_build);
                    let _ = lock_file.unlock();
                    res
                })
                .await
                .map_err(|e| e.to_string())?
            }
            Err(e) => {
                let _ = tokio::fs::remove_file(&gz_path).await;
                let _ = lock_file.unlock();
                Err(e)
            }
        }
    }
}

/// Removes every leftover download gzip (`ipgeo.tsv.gz.tmp` and
/// `ipgeo.tsv.gz.<pid>.<n>.tmp`) in `dir`, and no other file. Callers must hold `ipgeo.lock`.
fn remove_stale_gz(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_download_gz(&name) && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether `name` is a download gzip this code writes: the legacy fixed
/// `ipgeo.tsv.gz.tmp` or exactly `ipgeo.tsv.gz.<digits>.<digits>.tmp`.
fn is_download_gz(name: &str) -> bool {
    if name == "ipgeo.tsv.gz.tmp" {
        return true;
    }
    let Some(mid) = name
        .strip_prefix("ipgeo.tsv.gz.")
        .and_then(|rest| rest.strip_suffix(".tmp"))
    else {
        return false;
    };
    let all_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    mid.split_once('.')
        .is_some_and(|(pid, n)| all_digits(pid) && all_digits(n))
}

fn build_table_at<R: Read>(
    dir: &Path,
    reader: R,
    min_rows: usize,
    max_rows: usize,
    max_table: u64,
) -> Result<usize, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let target = dir.join(IPGEO_FILE_NAME);
    // Appended to the native path, so a non-UTF-8 data directory keeps its bytes
    // (Go `ipgeo.go`: `path + ".tmp"`).
    let mut tmp = target.clone().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);

    let build_res = (|| -> Result<usize, String> {
        let mut conn = Connection::open(&tmp).map_err(|e| e.to_string())?;
        build_into(&mut conn, reader, min_rows, max_rows, max_table)
    })();

    match build_res {
        Ok(n) => {
            replace_file(&tmp, &target).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                e.to_string()
            })?;
            Ok(n)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

/// `tmp` becomes `target` in one step, on every system. Never delete `target` first: when the step
/// fails, the table from before has to be there. On Windows it fails while something reads that
/// table, because SQLite opens a file so that nobody can replace it.
fn replace_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(tmp, target)
}

struct GeoRow {
    start: String,
    end: String,
    asn: i64,
    cc: String,
    name: String,
}

fn build_into<R: Read>(
    conn: &mut Connection,
    reader: R,
    min_rows: usize,
    max_rows: usize,
    max_table: u64,
) -> Result<usize, String> {
    conn.execute_batch(
        "CREATE TABLE ranges (start TEXT PRIMARY KEY, end TEXT NOT NULL, asn INTEGER, cc TEXT, name TEXT) WITHOUT ROWID; \
         CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT);",
    )
    .map_err(|e| e.to_string())?;

    // The cap also counts raw bytes, line breaks included. Go's total skips line
    // breaks (`ipgeo.go:297-298`, `readLine` at `ipgeo.go:357-371`), so blank lines
    // could use up `io.LimitReader(zr, ipgeoMaxTable+1)` (`ipgeo.go:232`) unseen and
    // the cut-off would read as a clean end of file. Here reaching the limit fails.
    let mut br = BufReader::with_capacity(64 << 10, reader.take(max_table.saturating_add(1)));
    let mut total: u64 = 0;
    let mut bad: usize = 0;
    let mut n: usize = 0;
    let mut batch: Vec<GeoRow> = Vec::with_capacity(IPGEO_BATCH_COUNT);

    let flush =
        |conn: &mut Connection, batch: &mut Vec<GeoRow>, n: &mut usize| -> Result<(), String> {
            if batch.is_empty() {
                return Ok(());
            }
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            {
                let mut stmt = tx
                    .prepare("INSERT OR REPLACE INTO ranges VALUES (?1, ?2, ?3, ?4, ?5)")
                    .map_err(|e| e.to_string())?;
                for row in batch.iter() {
                    stmt.execute(params![row.start, row.end, row.asn, row.cc, row.name])
                        .map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
            *n += batch.len();
            batch.clear();
            Ok(())
        };

    let mut line_buf: Vec<u8> = Vec::new();
    loop {
        line_buf.clear();
        let read_bytes = read_bounded_line(&mut br, &mut line_buf)?;
        if read_bytes == 0 {
            break;
        }
        total = total.saturating_add(line_buf.len() as u64);
        if total > max_table {
            return Err("the table unpacks to more than the real one".to_owned());
        }
        let line = String::from_utf8_lossy(&line_buf);
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        let parsed = if parts.len() >= 5 {
            let start = ip_key(parts[0]);
            let end = ip_key(parts[1]);
            let asn = parts[2].parse::<i64>().ok();
            match asn {
                Some(a) if !start.is_empty() && !end.is_empty() && a >= 0 => Some((start, end, a)),
                _ => None,
            }
        } else {
            None
        };
        let Some((start, end, asn)) = parsed else {
            bad += 1;
            if bad > IPGEO_MAX_BAD {
                return Err("too many lines that are not table rows".to_owned());
            }
            continue;
        };
        if asn == 0 {
            continue;
        }
        let cc_raw = parts[3].trim().to_ascii_uppercase();
        let cc = if cc_raw.len() == 2 && cc_raw.bytes().all(|b| b.is_ascii_uppercase()) {
            cc_raw
        } else {
            String::new()
        };
        let mut name = parts[4].trim().to_owned();
        if name.len() > 64 {
            let mut end_idx = 64;
            while end_idx > 0 && !name.is_char_boundary(end_idx) {
                end_idx -= 1;
            }
            name.truncate(end_idx);
        }
        if n + batch.len() >= max_rows {
            return Err("the table has more ranges than the real one".to_owned());
        }
        batch.push(GeoRow {
            start,
            end,
            asn,
            cc,
            name,
        });
        if batch.len() >= IPGEO_BATCH_COUNT {
            flush(conn, &mut batch, &mut n)?;
        }
    }

    if br.get_ref().limit() == 0 {
        return Err("the table unpacks to more than the real one".to_owned());
    }
    flush(conn, &mut batch, &mut n)?;
    if n < min_rows {
        return Err("the table is too small to be the real one".to_owned());
    }
    let built_at = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO meta VALUES ('rows', ?1), ('built_at', ?2)",
        params![n.to_string(), built_at],
    )
    .map_err(|e| e.to_string())?;
    Ok(n)
}

/// Read one line, stripping trailing `\r\n` or `\n` before checking `IPGEO_MAX_LINE`
/// and returning its stripped byte length (matching Go `bufio.ReadLine`, `ipgeo.go:357-371`).
fn read_bounded_line<R: BufRead>(br: &mut R, buf: &mut Vec<u8>) -> Result<usize, String> {
    let mut saw_any = false;
    loop {
        let available = br.fill_buf().map_err(|e| e.to_string())?;
        if available.is_empty() {
            if !saw_any {
                return Ok(0);
            }
            if buf.ends_with(b"\r") {
                buf.pop();
            }
            if buf.len() > IPGEO_MAX_LINE {
                return Err("a line is longer than any in the real table".to_owned());
            }
            return Ok(buf.len());
        }
        saw_any = true;
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            buf.extend_from_slice(&available[..pos]);
            br.consume(pos + 1);
            if buf.ends_with(b"\r") {
                buf.pop();
            }
            if buf.len() > IPGEO_MAX_LINE {
                return Err("a line is longer than any in the real table".to_owned());
            }
            // Return 1 on blank lines so the caller does not mistake an empty line for EOF.
            return Ok(buf.len().max(1));
        }
        let len = available.len();
        // Allow one extra byte for a trailing `\r` before `\n`; checked strictly once line ends.
        if buf.len() + len > IPGEO_MAX_LINE + 1 {
            return Err("a line is longer than any in the real table".to_owned());
        }
        buf.extend_from_slice(available);
        br.consume(len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The new table is gone before the step, so the step fails on every system.
    #[test]
    fn a_replace_that_fails_keeps_the_table() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(IPGEO_FILE_NAME);
        fs::write(&target, "old").unwrap();
        replace_file(&dir.path().join("missing.tmp"), &target).unwrap_err();
        let kept = fs::read_to_string(&target).ok();
        assert_eq!(kept.as_deref(), Some("old"));
    }
}
