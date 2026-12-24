//! Reads a pasted list of proxies, shows a preview and adds what the user confirms.
//! The parser keeps credentials separate from serializable preview rows.
use crate::{
    bindings::Values,
    ledger::{Definition, HOST_RE, clean, truncate},
};
use cashpilot_desktop_native::i18n::{Arg, t, ts};
use percent_encoding::percent_decode_str;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
    sync::LazyLock,
};

#[derive(Default, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportView {
    pub line: usize,
    pub ok: bool,
    pub kind: String,
    pub host: String,
    pub port: i64,
    pub has_user: bool,
    pub has_password: bool,
    pub error: String,
    pub duplicate_of_line: usize,
    pub duplicate_of_proxy: i64,
}
#[derive(Default, Debug, Serialize)]
pub struct ProxyImportCounts {
    pub ok: usize,
    pub duplicate: usize,
    pub error: usize,
    pub added: usize,
}
#[derive(Debug, Serialize)]
pub struct ProxyImportAdded {
    pub line: usize,
    pub id: i64,
}
#[derive(Debug, Default, Serialize)]
pub struct ProxyImportResult {
    pub lines: Vec<ImportView>,
    pub added: Vec<ProxyImportAdded>,
    pub counts: ProxyImportCounts,
}

fn msg(key: &str) -> String {
    ts(&format!("go.proxies.import.{key}"), &[])
}
fn port(s: &str) -> Option<i64> {
    if s.len() > 5 || !s.bytes().all(|x| x.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok().filter(|n| *n > 0).map(i64::from)
}
fn host_error(host: &str) -> Option<&'static str> {
    if host.starts_with('[') || host.matches(':').count() >= 2 {
        return Some("ipv6Host");
    }
    if !HOST_RE.is_match(host)
        || (host.parse::<Ipv4Addr>().is_err()
            && host.bytes().all(|c| c.is_ascii_digit() || c == b'.'))
    {
        return Some("badHost");
    }
    None
}
fn strong(host: &str) -> bool {
    host.contains('.') && host_error(host).is_none()
}

#[derive(Default)]
struct Reading {
    host: String,
    port: i64,
    user: String,
    pass: String,
}
impl Reading {
    fn new(host: &str, port: i64, user: &str, pass: &str) -> Self {
        Self {
            host: host.into(),
            port,
            user: user.into(),
            pass: pass.into(),
        }
    }
}
fn split_auth(s: &str) -> (&str, &str) {
    s.split_once(':').unwrap_or((s, ""))
}
fn parse_url(scheme: &str, rest: &str, kind: &mut String) -> Result<Reading, &'static str> {
    *kind = match scheme.to_ascii_lowercase().as_str() {
        "socks5" | "socks5h" | "socks" => "socks5",
        "http" => "http",
        "https" => return Err("httpsProxy"),
        "socks4" | "socks4a" => return Err("socks4"),
        _ => return Err("unknownScheme"),
    }
    .into();
    let rest = rest.trim_end_matches('/');
    if rest.contains(['/', '?', '#']) {
        return Err("pathInUrl");
    }
    let (auth, hp) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (host, p) = hp.rsplit_once(':').ok_or("noPort")?;
    let (user, pass) = split_auth(auth);
    let decode = |s: &str| percent_decode_str(s).decode_utf8_lossy().into_owned();
    Ok(Reading::new(
        host,
        port(p).ok_or("noPort")?,
        &decode(user),
        &decode(pass),
    ))
}

fn delimited(text: &str) -> Option<Reading> {
    for sep in [',', '\t', ' '] {
        if !text.contains(sep) {
            continue;
        }
        let fields: Vec<_> = if sep == ' ' {
            let mut rest = text;
            let mut parts = vec![];
            while parts.len() < 3 {
                let Some((first, tail)) = rest.split_once(char::is_whitespace) else {
                    break;
                };
                parts.push(first);
                rest = tail.trim_start();
            }
            if !rest.is_empty() {
                parts.push(rest)
            }
            parts
        } else {
            text.splitn(4, sep).map(str::trim).collect()
        };
        if !matches!(fields.len(), 2 | 4) || host_error(fields[0]).is_some() {
            continue;
        }
        let Some(p) = port(fields[1]) else { continue };
        if fields.len() == 2 {
            return Some(Reading::new(fields[0], p, "", ""));
        }
        if strong(fields[0]) {
            return Some(Reading::new(fields[0], p, fields[2], fields[3]));
        }
    }
    None
}

fn plain(text: &str) -> Result<Reading, &'static str> {
    if text.starts_with('[') {
        return Err("ipv6Host");
    }
    if let Some(r) = delimited(text) {
        return Ok(r);
    }
    let parts: Vec<_> = text.split(':').collect();
    if parts.len() == 2 {
        return Ok(Reading::new(
            parts[0],
            port(parts[1]).ok_or("noPort")?,
            "",
            "",
        ));
    }
    let mut readings = vec![];
    if parts.len() >= 4
        && strong(parts[0])
        && let Some(p) = port(parts[1])
    {
        readings.push(Reading::new(parts[0], p, parts[2], &parts[3..].join(":")))
    }
    let prefer_ipv4 = !readings.is_empty() && parts[0].parse::<Ipv4Addr>().is_ok();
    if parts.len() == 4
        && strong(parts[2])
        && let Some(p) = port(parts[3])
    {
        readings.push(Reading::new(parts[2], p, parts[0], parts[1]))
    }
    if !prefer_ipv4
        && let Some((auth, hp)) = text.rsplit_once('@')
        && let Some((host, p)) = hp.rsplit_once(':')
        && let Some(n) = port(p)
        && host_error(host).is_none()
    {
        let (u, v) = split_auth(auth);
        readings.push(Reading::new(host, n, u, v))
    }
    match readings.len() {
        0 => Err("unknownShape"),
        1 => Ok(readings.pop().unwrap()),
        _ => Err("ambiguousShape"),
    }
}

struct Line {
    view: ImportView,
    reading: Reading,
}
pub(crate) struct Paste {
    lines: Vec<Line>,
    shared: Values,
    prefix: String,
}
fn fields(shared: &Values, kind: &str, name: &str, r: &Reading) -> Values {
    let mut v = shared.clone();
    for (k, s) in [
        ("name", name),
        ("kind", kind),
        ("host", &r.host),
        ("port", &r.port.to_string()),
        ("username", &r.user),
        ("password", &r.pass),
    ] {
        v.insert(k.into(), s.into());
    }
    v
}
type Key = (String, i64, String, String);
fn key(host: &str, port: i64, user: &str, pass: &str) -> Key {
    (host.to_lowercase(), port, user.into(), pass.into())
}

impl Paste {
    pub fn parse(text: &str, settings: &Values) -> Result<Self, String> {
        static URL: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"^([A-Za-z][A-Za-z0-9+.-]*)://(.*)$").unwrap());
        let default = settings
            .get("default_kind")
            .map(String::as_str)
            .filter(|k| !k.is_empty())
            .unwrap_or("socks5");
        if !matches!(default, "socks5" | "http") {
            return Err(msg("defaultKind"));
        }
        if text.chars().count() > 100_000 {
            return Err(t("go.proxies.import.tooLong", &[("n", Arg::N(100_000))]));
        }
        let mut lines = vec![];
        let mut seen = BTreeMap::new();
        for (i, raw) in text
            .replace("\r\n", "\n")
            .split([
                '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}',
                '\u{2029}',
            ])
            .enumerate()
        {
            let s = raw.trim().trim_start_matches('\u{feff}').trim();
            if s.is_empty() || s.starts_with('#') {
                continue;
            }
            if lines.len() >= 500 {
                return Err(t("go.proxies.import.tooMany", &[("n", Arg::N(500))]));
            }
            let mut view = ImportView {
                line: i + 1,
                ..Default::default()
            };
            let parsed = if let Some(c) = URL.captures(s) {
                parse_url(&c[1], &c[2], &mut view.kind)
            } else {
                view.kind = default.into();
                plain(s)
            };
            let reading = match parsed.and_then(|r| {
                if let Some(k) = host_error(&r.host) {
                    return Err(k);
                }
                if !r.pass.is_empty() && r.user.is_empty() {
                    return Err("passwordWithoutUser");
                }
                Ok(r)
            }) {
                Err(k) => {
                    view.error = msg(k);
                    Reading::default()
                }
                Ok(r) => {
                    let first = *seen
                        .entry(key(&r.host, r.port, &r.user, &r.pass))
                        .or_insert(view.line);
                    if first != view.line {
                        view.duplicate_of_line = first
                    }
                    r
                }
            };
            lines.push(Line { view, reading });
        }
        let shared = settings
            .iter()
            .filter(|(k, _)| {
                matches!(
                    k.as_str(),
                    "rotating" | "cap_gb" | "cap_threshold_pct" | "reset_day"
                )
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        clean(
            &fields(
                &shared,
                "socks5",
                "x",
                &Reading::new("example.net", 1, "", ""),
            ),
            None,
        )
        .map_err(|e| e.0)?;
        let prefix = truncate(settings.get("name_prefix").map_or("", |v| v.trim()), 60);
        Ok(Self {
            lines,
            shared,
            prefix,
        })
    }

    pub fn prepare(
        &self,
        stored: &[(i64, Definition)],
    ) -> (ProxyImportResult, Vec<(usize, Definition)>) {
        let mut used = BTreeSet::new();
        let mut keys = BTreeMap::new();
        for (id, d) in stored {
            used.insert(d.name.to_lowercase());
            if matches!(d.kind.as_str(), "socks5" | "http") {
                keys.entry(key(&d.host, d.port, &d.username, &d.password))
                    .or_insert(*id);
            }
        }
        let mut out = ProxyImportResult::default();
        let mut ready = vec![];
        for Line { view, reading: r } in &self.lines {
            let mut row = ImportView {
                line: view.line,
                kind: view.kind.clone(),
                error: view.error.clone(),
                duplicate_of_line: view.duplicate_of_line,
                ..Default::default()
            };
            if row.error.is_empty() {
                if row.duplicate_of_line == 0 {
                    row.duplicate_of_proxy = keys
                        .get(&key(&r.host, r.port, &r.user, &r.pass))
                        .copied()
                        .unwrap_or(0)
                }
                if row.duplicate_of_line != 0 || row.duplicate_of_proxy != 0 {
                    out.counts.duplicate += 1
                } else {
                    let name = first_free(&mut used, &self.prefix, r);
                    match clean(&fields(&self.shared, &row.kind, &name, r), None) {
                        Ok(d) => {
                            ready.push((row.line, d));
                            row.ok = true;
                        }
                        Err(e) => row.error = e.0,
                    }
                }
            }
            if row.error.is_empty() {
                row.host = r.host.clone();
                row.port = r.port;
                row.has_user = !r.user.is_empty();
                row.has_password = !r.pass.is_empty();
            } else {
                out.counts.error += 1
            }
            out.lines.push(row);
        }
        out.counts.ok = ready.len();
        (out, ready)
    }
}

fn first_free(used: &mut BTreeSet<String>, prefix: &str, r: &Reading) -> String {
    let base = if prefix.is_empty() {
        format!("{}:{}", r.host, r.port)
    } else {
        prefix.into()
    };
    let mut n = 1;
    loop {
        let suffix = if !prefix.is_empty() {
            format!(" {n}")
        } else if n > 1 {
            format!(" #{n}")
        } else {
            String::new()
        };
        let name = truncate(&base, 80 - suffix.len()) + &suffix;
        if used.insert(name.to_lowercase()) {
            return name;
        }
        n += 1;
    }
}
