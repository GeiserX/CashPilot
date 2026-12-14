use super::{Result, bad, conflict, invalid, message, model::*, unsupported};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const SHARED: [&str; 4] = ["rotating", "cap_gb", "cap_threshold_pct", "reset_day"];

fn allowed(v: &Value, fields: &[&str]) -> Result<()> {
    let obj = v
        .as_object()
        .ok_or_else(|| bad("api.send_proxy_json_object"))?;
    if obj
        .keys()
        .any(|k| !SHARED.contains(&k.as_str()) && !fields.contains(&k.as_str()))
    {
        return Err(unsupported());
    }
    Ok(())
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}
fn integer(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
}
fn empty(v: &Value) -> bool {
    v.is_null() || v == "" || v == "0" || v.as_f64() == Some(0.0)
}
fn text(v: &Value, max: usize) -> Result<String> {
    let s: String = v
        .as_str()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(max)
        .collect();
    if !s.is_empty() {
        Label::try_from(s.clone())?;
    }
    Ok(s)
}
pub(crate) fn synthetic_label(s: &str) -> bool {
    s.strip_prefix("label_").is_some_and(|tail| {
        !tail.is_empty()
            && tail.len() <= 54
            && tail.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    })
}

impl Settings {
    fn shared(&mut self, v: &Value) -> Result<()> {
        if let Some(rotating) = v.get("rotating") {
            self.rotating = rotating.as_bool().ok_or_else(|| invalid("rotating"))?;
        }
        if let Some(gb) = v.get("cap_gb") {
            self.cap_bytes = if empty(gb) {
                None
            } else {
                let n = number(gb).ok_or_else(|| bad("err.proxies.traffic_cap_number_gb_empty"))?;
                if !(0.001..=1_000_000.0).contains(&n) {
                    return Err(bad("err.proxies.traffic_cap_must_between_0"));
                }
                Some((n * 1_000_000_000.0) as u64)
            };
        }
        if let Some(pct) = v.get("cap_threshold_pct") {
            self.threshold_pct = if pct.is_null() || pct == "" || pct.as_f64() == Some(0.0) {
                90
            } else {
                integer(pct).ok_or_else(|| bad("err.proxies.stop_threshold_percentage"))?
            };
            if !(10..=100).contains(&self.threshold_pct) {
                return Err(bad("err.proxies.stop_threshold_must_between_10"));
            }
        }
        if let Some(reset) = v.get("reset_day") {
            self.reset_day = if empty(reset) {
                None
            } else {
                let day = integer(reset).ok_or_else(|| bad("err.proxies.reset_day_day_month"))?;
                if !(1..=28).contains(&day) {
                    return Err(bad("err.proxies.reset_day_must_between_1"));
                }
                Some(day)
            };
        }
        Ok(())
    }

    fn read(v: &Value, base: Option<&Self>) -> Result<Self> {
        allowed(v, &["name", "kind", "label"])?;
        let mut next = base.cloned().unwrap_or_else(|| Self {
            threshold_pct: 90,
            ..Self::default()
        });
        if let Some(name) = v.get("name") {
            next.name = text(name, 80)?;
        }
        if next.name.is_empty() {
            return Err(bad("err.proxies.give_proxy_name"));
        }
        if let Some(kind) = v.get("kind") {
            next.kind = kind
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
        }
        if !matches!(
            next.kind.as_str(),
            "http" | "socks5" | "tailscale" | "wireguard"
        ) {
            return Err(bad("err.proxies.type_must_socks5_http_tailscale"));
        }
        if let Some(label) = v.get("label") {
            let s = label
                .as_str()
                .filter(|s| synthetic_label(s))
                .ok_or_else(unsupported)?;
            next.label = Some(s.to_owned());
        }
        next.shared(v)?;
        Ok(next)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Seed {
    id: i64,
    definition: Value,
    #[serde(default)]
    state: Usage,
    #[serde(default)]
    copies: Vec<CopyState>,
}
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Usage {
    used_bytes: u64,
    period_start: Option<String>,
    capped_at: Option<String>,
    last_exit: Option<Label>,
    last_country: Option<Label>,
    last_checked_at: Option<String>,
}

impl Proxy {
    fn fresh(id: i64, settings: Settings, obs: &Observations) -> Self {
        Self {
            id,
            period_start: settings.reset_day.map(|_| obs.today.clone()),
            settings,
            ..Self::default()
        }
    }
    fn clear_usage(&mut self, obs: &Observations) {
        self.used_bytes = 0;
        self.capped_at = None;
        self.period_start = Some(obs.today.clone());
    }
    fn release(&mut self, obs: &Observations) -> Vec<String> {
        let mut started = Vec::new();
        for ((wid, slug), copy) in &mut self.copies {
            if copy.stopped_by_cap
                && !copy.removing
                && obs.worker(*wid).is_some_and(|w| w.supported)
                && obs
                    .outcome(self.id, *wid, Some(slug))
                    .is_some_and(|o| o.started)
            {
                copy.stopped_by_cap = false;
                started.push(format!("{} on worker {}", slug.0, wid));
            }
        }
        started
    }
    pub(crate) fn cap_reason(&self) -> Option<String> {
        let when = self.capped_at.as_deref()?;
        let s = &self.settings;
        let gb = s.cap_bytes? as f64 / 1_000_000_000.0;
        let suffix = s
            .reset_day
            .map(|day| format!("it resets on day {day} of the month"))
            .unwrap_or_else(|| "reset it by hand to start the copies again".into());
        Some(format!(
            "{} reached {}% of its {gb} GB cap on {when}; {suffix}",
            s.name, s.threshold_pct
        ))
    }
}

impl Directory {
    pub fn new(obs: &Observations) -> Result<Self> {
        let mut dir = Self::default();
        for value in &obs.proxies {
            let Seed {
                id,
                definition,
                state,
                copies,
            } = serde_json::from_value(value.clone()).map_err(|_| invalid("proxies"))?;
            if id <= 0 || dir.rows.contains_key(&id) {
                return Err(invalid("id"));
            }
            if state
                .last_exit
                .as_ref()
                .is_some_and(|l| !synthetic_label(&l.0))
            {
                return Err(invalid("last_exit"));
            }
            for day in [
                &state.period_start,
                &state.capped_at,
                &state.last_checked_at,
            ]
            .into_iter()
            .flatten()
            {
                date(day)?;
            }
            let mut row = Proxy {
                id,
                settings: Settings::read(&definition, None)?,
                used_bytes: state.used_bytes,
                capped_at: state.capped_at,
                period_start: state.period_start,
                last_exit: state.last_exit,
                last_country: state.last_country,
                last_checked_at: state.last_checked_at,
                ..Proxy::default()
            };
            for mut c in copies {
                c.acknowledged = super::copies::ordered(&c.acknowledged);
                row.copies.insert((c.worker_id, c.slug.clone()), c);
            }
            dir.last_id = dir.last_id.max(id);
            dir.rows.insert(id, row);
        }
        Ok(dir)
    }
    fn insert(&mut self, settings: Settings, obs: &Observations) -> Result<i64> {
        let id = self.last_id.checked_add(1).ok_or_else(unsupported)?;
        self.rows.insert(id, Proxy::fresh(id, settings, obs));
        self.last_id = id;
        Ok(id)
    }
    pub fn create(&mut self, v: &Value, obs: &Observations) -> Result<Value> {
        let id = self.insert(Settings::read(v, None)?, obs)?;
        Ok(self.get(id)?.view())
    }
    pub fn update(&mut self, id: i64, v: &Value, obs: &Observations) -> Result<Value> {
        let row = self.get_mut(id)?;
        let old = &row.settings;
        let next = Settings::read(v, Some(old))?;
        if !row.copies.is_empty()
            && old.kind == "wireguard"
            && (old.kind != next.kind || old.label != next.label)
        {
            return Err(conflict("api.wireguard_key_in_use"));
        }
        if !row.copies.is_empty() && old.kind != "wireguard" && next.kind == "wireguard" {
            return Err(unsupported());
        }
        let was_capped = row.capped_at.is_some();
        if old.cap_bytes.is_none() && next.cap_bytes.is_some() {
            row.clear_usage(obs);
        } else if was_capped
            && next
                .cap_bytes
                .is_none_or(|cap| row.used_bytes < cap * next.threshold_pct / 100)
        {
            row.capped_at = None;
        }
        row.settings = next;
        if was_capped && row.capped_at.is_none() {
            row.release(obs);
        }
        Ok(row.view())
    }
    pub fn remove(&mut self, id: i64) -> Result<Value> {
        let row = self.get(id)?;
        if !row.copies.is_empty() {
            return Err(conflict(if row.copies.values().all(|c| c.removing) {
                "api.copies_through_proxy_still_being"
            } else {
                "api.remove_copies_running_through_proxy"
            }));
        }
        self.rows.remove(&id);
        Ok(json!({"status":"deleted"}))
    }
    pub fn reset(&mut self, id: i64, obs: &Observations) -> Result<Value> {
        let row = self.get_mut(id)?;
        row.clear_usage(obs);
        Ok(json!({"status":"reset","started":row.release(obs)}))
    }

    /// Import a list of opaque synthetic labels. Preview is the default, even for numeric zero.
    pub fn import(&mut self, v: &Value, obs: &Observations) -> Result<Value> {
        let input = v["text"]
            .as_str()
            .ok_or_else(|| bad("api.proxy_import.send_text"))?;
        allowed(v, &["text", "dry_run", "default_kind", "name_prefix"])?;
        let kind = match v["default_kind"].as_str() {
            None if v["default_kind"].is_null() => "socks5",
            Some("") => "socks5",
            Some(k @ ("http" | "socks5")) => k,
            _ => return Err(bad("err.proxy_import.default_kind")),
        };
        if input.chars().count() > 100_000 {
            return Err(super::Error(
                super::StatusCode::BAD_REQUEST,
                json!(message("err.proxy_import.too_long", json!({"n":100000}))),
            ));
        }
        let mut settings = Settings {
            kind: kind.into(),
            threshold_pct: 90,
            ..Settings::default()
        };
        settings.shared(v)?;
        let prefix = text(&v["name_prefix"], 60)?;
        let mut taken: BTreeSet<_> = self
            .rows
            .values()
            .map(|r| r.settings.name.to_ascii_lowercase())
            .collect();
        let mut seen = BTreeMap::new();
        let mut lines = Vec::new();
        let mut ready = Vec::new();
        let mut duplicates = 0;
        let mut errors = 0;
        for (index, raw) in input.lines().enumerate() {
            let label = raw.trim().trim_start_matches('\u{feff}');
            if label.is_empty() || label.starts_with('#') {
                continue;
            }
            if lines.len() >= 500 {
                return Err(super::Error(
                    super::StatusCode::BAD_REQUEST,
                    json!(message("err.proxy_import.too_many", json!({"n":500}))),
                ));
            }
            let line = index + 1;
            let valid = synthetic_label(label);
            let mut duplicate_line = None;
            let mut duplicate_proxy = None;
            if valid {
                let first = seen.entry(label.to_ascii_lowercase()).or_insert(line);
                if *first != line {
                    duplicate_line = Some(*first);
                } else {
                    duplicate_proxy = self
                        .rows
                        .values()
                        .find(|row| {
                            row.settings
                                .label
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(label))
                        })
                        .map(|row| row.id);
                }
            }
            let ok = valid && duplicate_line.is_none() && duplicate_proxy.is_none();
            if ok {
                let mut item = settings.clone();
                item.label = Some(label.into());
                item.name = (1..)
                    .map(|n| {
                        if !prefix.is_empty() {
                            format!("{prefix} {n}")
                        } else if n == 1 {
                            label.into()
                        } else {
                            format!("{label} #{n}")
                        }
                    })
                    .find(|s| taken.insert(s.to_ascii_lowercase()))
                    .unwrap();
                ready.push((line, item));
            } else if valid {
                duplicates += 1;
            } else {
                errors += 1;
            }
            lines.push(json!({"line":line,"ok":ok,"kind":kind,"host":if valid{label}else{""},"port":0,
                "has_user":false,"has_password":false,"error":if valid{""}else{"Expected a synthetic label"},
                "duplicate_of_line":duplicate_line,"duplicate_of_proxy":duplicate_proxy}));
        }
        let ok = ready.len();
        let mut added = Vec::new();
        if v["dry_run"].as_bool() == Some(false) {
            self.last_id
                .checked_add(ok as i64)
                .ok_or_else(unsupported)?;
            for (line, item) in ready {
                let id = self.insert(item, obs)?;
                added.push(json!({"line":line,"id":id}));
            }
        }
        Ok(
            json!({"lines":lines,"added":added,"counts":{"added":added.len(),"ok":ok,"duplicate":duplicates,"error":errors}}),
        )
    }
}
