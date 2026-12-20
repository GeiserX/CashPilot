//! Go internal/ipquality/lists.go. Store merged inclusive 128-bit ranges so
//! a single predecessor lookup also finds overlapping IPv4 and IPv6 entries.
use super::Asn;
use rusqlite::{Connection, OptionalExtension, params};
use std::{collections::BTreeSet, net::IpAddr, path::Path};

pub(super) const MAX_BYTES: usize = 16 << 20;
const MAX_ROWS: usize = 2_000_000;

#[derive(Clone, Copy)]
pub(super) struct Spec {
    pub id: &'static str,
    pub source: &'static str,
    pub urls: &'static [&'static str],
    pub min: usize,
    pub hours: u64,
}

macro_rules! x4b {
    ($path:literal) => {
        concat!(
            "https://raw.githubusercontent.com/X4BNet/lists_vpn/main/",
            $path
        )
    };
}
pub(super) const LISTS: &[Spec] = &[
    Spec {
        id: "dc",
        source: "dc_list",
        urls: &[
            x4b!("output/datacenter/ipv4.txt"),
            x4b!("output/datacenter/ipv6.txt"),
        ],
        min: 1000,
        hours: 24,
    },
    Spec {
        id: "dc_asn",
        source: "dc_list",
        urls: &[x4b!("input/datacenter/ASN.txt")],
        min: 100,
        hours: 24,
    },
    Spec {
        id: "vpn",
        source: "dc_list",
        urls: &[x4b!("output/vpn/ipv4.txt"), x4b!("output/vpn/ipv6.txt")],
        min: 100,
        hours: 24,
    },
    Spec {
        id: "vpn_asn",
        source: "dc_list",
        urls: &[x4b!("input/vpn/ASN.txt")],
        min: 5,
        hours: 24,
    },
    Spec {
        id: "tor",
        source: "tor_list",
        urls: &["https://check.torproject.org/torbulkexitlist"],
        min: 100,
        hours: 6,
    },
    Spec {
        id: "drop",
        source: "drop_list",
        urls: &[
            "https://www.spamhaus.org/drop/drop_v4.json",
            "https://www.spamhaus.org/drop/drop_v6.json",
        ],
        min: 100,
        hours: 24,
    },
    Spec {
        id: "drop_asn",
        source: "drop_list",
        urls: &["https://www.spamhaus.org/drop/asndrop.json"],
        min: 50,
        hours: 24,
    },
    Spec {
        id: "ipsum",
        source: "ipsum",
        urls: &["https://raw.githubusercontent.com/stamparm/ipsum/master/levels/3.txt"],
        min: 100,
        hours: 24,
    },
];

fn address(ip: IpAddr) -> u128 {
    match ip {
        IpAddr::V4(a) => a.to_ipv6_mapped().into(),
        IpAddr::V6(a) => a.into(),
    }
}

fn span(item: &str) -> Option<(u128, u128)> {
    let (ip, prefix) = match item.split_once('/') {
        Some((ip, bits)) => {
            let n = bits.parse::<u32>().ok()?;
            if n.to_string() != bits {
                return None;
            }
            (ip, Some(n))
        }
        None => (item, None),
    };
    let ip = ip.parse::<IpAddr>().ok()?;
    let n = match ip {
        IpAddr::V4(_) => 96u32.checked_add(prefix.unwrap_or(32))?,
        IpAddr::V6(_) => prefix.unwrap_or(128),
    };
    if !(16..=128).contains(&n) {
        return None;
    }
    let mask = u128::MAX << (128 - n);
    let lo = address(ip) & mask;
    let hi = lo | !mask;
    // Mapped IPv4 must obey the /8 floor too. Refuse broader IPv6
    // prefixes that would silently include every IPv4 address.
    if n < 104 && lo <= 0xffff_ffff_ffff && hi >= 0xffff_0000_0000 {
        return None;
    }
    Some((lo, hi))
}

fn collapse(spans: &mut Vec<(u128, u128)>) {
    spans.sort_unstable();
    let mut used = 0;
    for i in 0..spans.len() {
        let (lo, hi) = spans[i];
        if used > 0 && lo <= spans[used - 1].1.saturating_add(1) {
            spans[used - 1].1 = spans[used - 1].1.max(hi)
        } else {
            spans[used] = (lo, hi);
            used += 1
        }
    }
    spans.truncate(used)
}

#[derive(Default)]
struct Rows {
    nets: Vec<(u128, u128)>,
    asns: BTreeSet<u32>,
}

impl Rows {
    fn add(&mut self, spec: Spec, line: &str) -> bool {
        let line = line.trim();
        if line.is_empty() {
            return true;
        }
        if spec.id == "drop_asn" || spec.id == "drop" {
            match serde_json::from_str::<serde_json::Value>(line) {
                Ok(serde_json::Value::Object(row)) => {
                    if spec.id == "drop_asn" {
                        let Some(value) = row.get("asn") else {
                            return true;
                        };
                        return self.add_asn(value.as_u64().and_then(|n| u32::try_from(n).ok()));
                    }
                    return match row.get("cidr").and_then(|c| c.as_str()) {
                        None | Some("") => true,
                        Some(cidr) => self.add_net(cidr),
                    };
                }
                Ok(serde_json::Value::Null) => return true,
                _ => return spec.id == "drop" && self.add_net(line),
            }
        }
        let plain = line.split('#').next().unwrap_or_default().trim();
        if plain.is_empty() {
            return true;
        }
        if spec.is_asn() {
            let word = plain
                .split_whitespace()
                .next()
                .unwrap()
                .to_ascii_uppercase();
            let token = word.strip_prefix("AS").unwrap_or(&word);
            token.bytes().all(|b| b.is_ascii_digit()) && self.add_asn(token.parse().ok())
        } else {
            self.add_net(plain)
        }
    }

    fn add_net(&mut self, s: &str) -> bool {
        let Some(range) = span(s) else { return false };
        self.nets.push(range);
        true
    }

    fn add_asn(&mut self, n: Option<u32>) -> bool {
        let Some(n @ 1..) = n else { return false };
        self.asns.insert(n);
        true
    }

    fn parse(spec: Spec, texts: &[String]) -> Result<Self, String> {
        let mut out = Self::default();
        let mut bad = 0;
        for text in texts {
            if text.len() > MAX_BYTES {
                return Err("the list is larger than any real one".into());
            }
            for line in text.split('\n') {
                if line.len() > 2048 {
                    return Err("a list line is longer than any real one".into());
                }
                if !out.add(spec, line) {
                    bad += 1;
                    if bad > 1000 {
                        return Err("too many lines that are not list entries".into());
                    }
                }
                if out.nets.len() + out.asns.len() > MAX_ROWS {
                    return Err("more rows than any real list".into());
                }
            }
        }
        collapse(&mut out.nets);
        let count = out.nets.len() + out.asns.len();
        if count < spec.min {
            return Err(format!(
                "{}: {count} rows, fewer than any real list",
                spec.id
            ));
        }
        Ok(out)
    }

    fn write(&self, db: &mut Connection, asn: bool) -> rusqlite::Result<()> {
        let tx = db.transaction()?;
        if asn {
            tx.execute_batch("CREATE TABLE asns (asn INTEGER PRIMARY KEY)")?;
            let mut insert = tx.prepare("INSERT INTO asns VALUES (?)")?;
            for n in &self.asns {
                insert.execute([n])?;
            }
        } else {
            tx.execute_batch(
                "CREATE TABLE nets (start TEXT PRIMARY KEY, end TEXT NOT NULL) WITHOUT ROWID",
            )?;
            let mut insert = tx.prepare("INSERT INTO nets VALUES (?, ?)")?;
            for (lo, hi) in &self.nets {
                insert.execute(params![format!("{lo:032x}"), format!("{hi:032x}")])?;
            }
        }
        tx.execute_batch("CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT)")?;
        tx.execute(
            "INSERT INTO meta VALUES ('rows', ?), ('built_at', ?)",
            params![
                (self.asns.len() + self.nets.len()).to_string(),
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ],
        )?;
        tx.commit()
    }
}

impl Spec {
    fn is_asn(self) -> bool {
        self.id.ends_with("_asn")
    }
    pub fn build(self, target: &Path, texts: &[String]) -> Result<(), String> {
        let rows = Rows::parse(self, texts)?;
        let parent = target.parent().ok_or("invalid list path")?;
        let mut dirs = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dirs.mode(0o700);
        }
        dirs.recursive(true)
            .create(parent)
            .map_err(|e| e.to_string())?;
        let tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        let mut db = Connection::open(tmp.path()).map_err(|e| e.to_string())?;
        rows.write(&mut db, self.is_asn())
            .map_err(|e| e.to_string())?;
        db.close().map_err(|(_, e)| e.to_string())?;
        tmp.persist(target).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn contains(self, db: &Connection, ip: &str, asn: Option<&Asn>) -> rusqlite::Result<bool> {
        if self.is_asn() {
            let Some(asn) = asn else { return Ok(false) };
            return db.query_row(
                "SELECT EXISTS(SELECT 1 FROM asns WHERE asn=?)",
                [asn.number],
                |r| r.get(0),
            );
        }
        let Ok(ip) = ip.trim().parse::<IpAddr>() else {
            return Ok(false);
        };
        let key = format!("{:032x}", address(ip));
        let end: Option<String> = db
            .query_row(
                "SELECT end FROM nets WHERE start <= ? ORDER BY start DESC LIMIT 1",
                [&key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(end.is_some_and(|end| key <= end))
    }
}
