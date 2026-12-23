mod assessment;
mod heat;

use super::{Snapshot, Worker, array, flag, number, round, t, text, timestamp};
use assessment::{Machine, totals};
use chrono::{DateTime, NaiveDate, Utc};
use heat::Heat;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    net::{Ipv4Addr, Ipv6Addr},
};

fn money(v: f64) -> f64 {
    round(v, 4)
}

struct Tariff {
    currency: String,
    local: Option<f64>,
    rate: Option<f64>,
    today: NaiveDate,
}

fn tariff_currency(raw: &str) -> String {
    match raw.trim() {
        "" => "EUR".to_owned(),
        "€" => "EUR".to_owned(),
        "£" => "GBP".to_owned(),
        other => other.to_ascii_uppercase(),
    }
}

impl Tariff {
    fn price(&self) -> Option<f64> {
        self.local
            .zip(self.rate)
            .map(|(n, r)| n * r)
            .filter(|p| p.is_finite() && *p > 0.0)
    }
    fn price_unpriced(&self) -> bool {
        self.local.is_some() && self.rate.is_none()
    }
    fn local_price(&self, usd: &Value) -> Value {
        let Some(price) = usd.as_f64() else {
            return Value::Null;
        };
        if let Some(rate) = self.rate {
            json!({"currency":self.currency,"price_per_kwh":money(price/rate)})
        } else {
            json!({"currency":"USD","price_per_kwh":price})
        }
    }
    fn assess(
        &self,
        machine: Machine,
        cfg: &Value,
        prefix: &str,
        locale: &str,
        tr: &dyn Fn(&str, &Value) -> String,
    ) -> Value {
        let heat = Heat::read(cfg, prefix, self.rate, self.today);
        let mut row = machine.assess(self.price(), self.price_unpriced(), &heat, locale, tr);
        row["heat_settings"] = heat.settings;
        row["heat_prefix"] = json!(prefix);
        row["break_even_tariff"] = self.local_price(&row["break_even_price_per_kwh"]);
        row["break_even_tariff_heating"] =
            self.local_price(&row["break_even_price_per_kwh_heating"]);
        row
    }
}

fn configured(v: &Value) -> bool {
    v.is_boolean() || v.is_number() || !text(v).trim().is_empty()
}

fn complete(w: &Worker) -> bool {
    let info = w.info();
    (w.phone || info["device_type"] == "desktop" || flag(&info["docker_available"]))
        && ["containers_listed", "proxied_listed", "routes_read"]
            .iter()
            .all(|&k| info[k] != false)
        && !info.get("proxied").is_some_and(Value::is_null)
}

fn is_lan_v4(addr: Ipv4Addr) -> bool {
    let [a, b, _, _] = addr.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

fn is_lan_v6(addr: Ipv6Addr) -> bool {
    const AWS_META_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
    addr != AWS_META_V6 && (addr.segments()[0] & 0xfe00) == 0xfc00
}

fn valid_dns_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

/// Port of `app/miner_read.py:_target`: accepts `axeos://host[:port]` and
/// `cgminer://host[:port]` for LAN IPs or DNS hostnames, rejecting credentials,
/// paths, queries, fragments, non-LAN IPs, and AWS IPv6 metadata.
fn sanitize_miner_target(raw: &str) -> Option<(&'static str, String)> {
    if raw.len() > 200
        || !raw.bytes().all(|b| (0x21..=0x7e).contains(&b))
        || raw.contains('?')
        || raw.contains('#')
    {
        return None;
    }
    let (scheme_raw, authority) = raw.split_once("://")?;
    if authority.is_empty() || authority.contains('/') || authority.contains('@') {
        return None;
    }
    let protocol = match scheme_raw.to_ascii_lowercase().as_str() {
        "axeos" => "axeos",
        "cgminer" => "cgminer",
        _ => return None,
    };

    let (host_raw, port_raw, bracketed) = if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            None
        } else {
            Some(after.strip_prefix(':')?)
        };
        (host, port, true)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host, Some(port), false)
    } else {
        (authority, None, false)
    };

    let port = match port_raw {
        None => None,
        Some(p) if (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()) => {
            let parsed = p.parse::<u16>().ok()?;
            if parsed == 0 {
                return None;
            }
            Some(parsed)
        }
        Some(_) => return None,
    };

    let canonical_host = if bracketed {
        if host_raw.is_empty()
            || !host_raw
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return None;
        }
        let v6 = host_raw.parse::<Ipv6Addr>().ok()?;
        if let Some(v4) = v6.to_ipv4_mapped() {
            if !is_lan_v4(v4) {
                return None;
            }
            v4.to_string()
        } else {
            if !is_lan_v6(v6) {
                return None;
            }
            v6.to_string()
        }
    } else {
        if host_raw.is_empty()
            || !host_raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return None;
        }
        if let Ok(v4) = host_raw.parse::<Ipv4Addr>() {
            if !is_lan_v4(v4) {
                return None;
            }
            v4.to_string()
        } else {
            let lower = host_raw.to_ascii_lowercase();
            let dns_name = lower.strip_suffix('.').unwrap_or(&lower);
            if dns_name.is_empty()
                || dns_name.len() > 253
                || !dns_name.split('.').all(valid_dns_label)
            {
                return None;
            }
            lower
        }
    };

    let host_disp = if canonical_host.contains(':') {
        format!("[{canonical_host}]")
    } else {
        canonical_host
    };
    let url = match port {
        Some(p) => format!("{protocol}://{host_disp}:{p}"),
        None => format!("{protocol}://{host_disp}"),
    };
    Some((protocol, url))
}

impl Snapshot {
    fn usd_rate(&self, cur: &str) -> Option<f64> {
        if cur == "USD" {
            Some(1.0)
        } else {
            number(&self.raw["rates_usd"][cur]).filter(|n| *n > 0.0)
        }
    }

    fn tariff(&self) -> Tariff {
        let cfg = &self.raw["config"];
        let currency = tariff_currency(text(&cfg["power_currency"]));
        let canonical = &cfg["power_price_per_kwh"];
        let local = number(
            if configured(canonical) && canonical.as_f64() != Some(0.0) {
                canonical
            } else {
                &cfg["electricity_price_per_kwh"]
            },
        )
        .filter(|n| *n > 0.0);
        let today = text(&self.raw["today"]).parse().unwrap_or_else(|_| {
            DateTime::<Utc>::from_timestamp(self.now, 0)
                .unwrap()
                .date_naive()
        });
        let rate = self.usd_rate(&currency);
        Tariff {
            currency,
            local,
            rate,
            today,
        }
    }

    fn measured(&self, slug: &str) -> bool {
        self.raw["measured"].as_array().map_or_else(
            || number(&self.raw["earned"][slug]).is_some(),
            |slugs| slugs.iter().any(|s| s == slug),
        )
    }

    fn expected(&self, slug: &str, svc: &Value, measured: bool) -> Value {
        let observation = &self.raw["pool_hashrate"][slug];
        let Some(hashrate) = number(&observation["hashrate_hs"]).filter(|n| *n >= 0.0) else {
            return Value::Null;
        };
        if !text(&svc["payment"]["currency"]).eq_ignore_ascii_case("BTC") {
            return Value::Null;
        }
        let stats = &self.raw["network_stats"];
        let mut out = json!({"estimate":true,"currency":"BTC","hashrate_hs":hashrate,"measured_at":observation["measured_at"]});
        let btc_rate = self.usd_rate("BTC");
        let covered_days = if measured {
            self.raw["covered_days"][slug].as_u64().filter(|&d| d > 0)
        } else {
            None
        };
        let inputs = number(&stats["difficulty"])
            .filter(|n| *n > 0.0)
            .zip(number(&stats["reward_btc_per_block"]).filter(|n| *n >= 0.0))
            .and_then(|(difficulty, reward)| {
                let denom = difficulty * 4294967296.0;
                let daily = hashrate * 86400.0 / denom * reward;
                let monthly = daily * 30.0;
                let monthly_usd_ok = btc_rate.is_none_or(|rate| (monthly * rate).is_finite());
                let credit_ok = covered_days.is_none_or(|days| {
                    let credit = daily * days as f64;
                    credit.is_finite() && btc_rate.is_none_or(|rate| (credit * rate).is_finite())
                });
                (denom.is_finite()
                    && denom > 0.0
                    && daily.is_finite()
                    && monthly.is_finite()
                    && monthly_usd_ok
                    && credit_ok)
                    .then_some(daily)
            });
        if let Some(daily) = inputs
            && stats["state"] == "known"
        {
            let usd = |coin: f64| btc_rate.map(|rate| money(coin * rate));
            out["state"] = json!("known");
            out["source"] = stats["source"].clone();
            out["monthly_coin"] = json!(round(daily * 30.0, 8));
            out["monthly_usd"] = json!(usd(daily * 30.0));
            out["credited_days"] = Value::Null;
            if let Some(days) = covered_days {
                let credit = daily * days as f64;
                out["credited_days"] = json!(days);
                out["credited_days_coin"] = json!(round(credit, 8));
                out["credited_days_usd"] = json!(usd(credit));
            }
        } else {
            out["state"] = match stats["state"].as_str() {
                None | Some("known") => json!("unreachable"),
                Some(s) => json!(s),
            };
            out["detail"] = stats["detail"].clone();
        }
        out
    }

    fn miners(&self, price: Option<f64>) -> Vec<Value> {
        let mut estimates = Vec::new();
        for worker in self.workers.iter().filter(|w| w.online()) {
            let mut seen = HashSet::new();
            for d in array(&worker.info()["miners"]["devices"]).iter().take(64) {
                let Some((protocol, target)) = sanitize_miner_target(text(&d["target"])) else {
                    continue;
                };
                if d["protocol"].as_str() != Some(protocol) {
                    continue;
                }
                let Some(read_at) = timestamp(&d["read_at"]) else {
                    continue;
                };
                if !seen.insert(target.clone())
                    || d["ok"] != true
                    || !(0..=180).contains(&self.now.saturating_sub(read_at))
                {
                    continue;
                }
                let Some(watts) = d["watts"].as_f64().filter(|n| (0.0..=20000.0).contains(n))
                else {
                    continue;
                };
                estimates.push(json!({"worker":worker.name(),"target":target,"watts":watts,
                    "monthly_cost":price.map(|p|watts/1000.0*730.0*p),"quality":"device-reported"}));
            }
        }
        estimates
    }

    fn worker_row(
        &self,
        w: &Worker,
        tariff: &Tariff,
        gross: f64,
        measured: bool,
        locale: &str,
        tr: &dyn Fn(&str, &Value) -> String,
    ) -> Value {
        let cfg = &self.raw["config"];
        let client = w.row["client_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| w.id.to_string());
        let prefix = format!("worker_{client}");
        let setting = |key: &str| &cfg[format!("{prefix}_{key}")];
        let legacy = |key: &str| {
            let current = setting(key);
            if configured(current) {
                current
            } else {
                &cfg[format!("worker_{}_{key}", w.id)]
            }
        };
        let metered = if configured(setting("unmetered")) {
            !flag(setting("unmetered"))
        } else {
            w.info()["metered"].as_bool().unwrap_or(true)
        };
        let local = number(setting("rent")).filter(|n| *n > 0.0);
        let currency = text(setting("rent_currency")).trim().to_uppercase();
        let rent = local
            .zip(self.usd_rate(if currency.is_empty() {
                tariff.currency.as_str()
            } else {
                &currency
            }))
            .map(|(r, fx)| r * fx);
        let machine = Machine {
            name: w.name(),
            gross: w.online().then_some(gross),
            measured,
            watts: number(legacy("watts")),
            metered,
            dedicated: flag(legacy("dedicated")),
            rent,
            rent_unpriced: local.is_some() && rent.is_none(),
        };
        let mut row = tariff.assess(machine, cfg, &prefix, locale, tr);
        row["kind"] = json!("machine");
        row["client_id"] = json!(client);
        row
    }

    pub fn economics(&self) -> Value {
        self.economics_in("en", &t)
    }

    pub fn economics_in(&self, locale: &str, tr: &dyn Fn(&str, &Value) -> String) -> Value {
        let tariff = self.tariff();
        let cfg = &self.raw["config"];
        // Count copies, including routed ones, in heartbeat order. A stopped
        // copy still hosts a share of the service's 30-day gross.
        let mut copies = Vec::new();
        let mut counts = HashMap::<&str, usize>::new();
        for w in self.workers.iter().filter(|w| w.online()) {
            let routed = array(&w.info()["proxied"])
                .iter()
                .filter(|e| !w.phone && e["routed"] == true);
            for item in w.items().iter().chain(routed) {
                let slug = text(&item["slug"]);
                if !slug.is_empty() {
                    *counts.entry(slug).or_default() += 1;
                    copies.push((slug, w.id));
                }
            }
        }
        let earned = |slug: &str| number(&self.raw["earned"][slug]).unwrap_or_default();
        let mut attributed = HashMap::<i64, (f64, bool)>::new();
        for (slug, id) in copies {
            let data = attributed.entry(id).or_default();
            data.0 += earned(slug) / counts[slug] as f64;
            data.1 |= self.measured(slug);
        }
        let mut rows: Vec<_> = self
            .workers
            .iter()
            .map(|w| {
                let (gross, measured) = attributed
                    .get(&w.id)
                    .copied()
                    .unwrap_or_else(|| (0.0, complete(w)));
                self.worker_row(w, &tariff, gross, measured, locale, tr)
            })
            .collect();
        let mut seen = HashSet::new();
        for deployment in array(&self.raw["deployments"]) {
            let slug = text(&deployment["slug"]);
            if deployment["status"] != "external" || counts.contains_key(slug) || !seen.insert(slug)
            {
                continue;
            }
            let Some(service) = self.service(slug) else {
                continue;
            };
            if service["category"] != "mining" && service["requirements"]["gpu"] != true {
                continue;
            }
            let prefix = format!("power_device_{slug}");
            let watts = number(&cfg[format!("{prefix}_watts")]).filter(|w| *w >= 1.0);
            let measured = self.measured(slug);
            let machine = Machine {
                name: service["name"].as_str().unwrap_or(slug).to_owned(),
                gross: measured.then(|| earned(slug)),
                measured,
                watts,
                metered: true,
                dedicated: true,
                rent: None,
                rent_unpriced: false,
            };
            let mut row = tariff.assess(machine, cfg, &prefix, locale, tr);
            let accrued = service["collector"]["accrual"] == "pool";
            if accrued && measured {
                row["summary"] = json!(format!(
                    "{} Earnings accrued at the pool during this period.",
                    text(&row["summary"])
                ))
            }
            row["kind"] = json!("device");
            row["slug"] = json!(slug);
            row["watts"] = json!(watts);
            row["gross_basis"] = json!(if accrued { "accrued" } else { "earned" });
            row["expected"] = self.expected(slug, service, measured);
            rows.push(row);
        }
        let mut result = totals(rows, locale, tr);
        let miners = self.miners(tariff.price());
        let mut costs = miners.iter().filter_map(|m| m["monthly_cost"].as_f64());
        result["lan_miners_monthly_cost"] = json!(
            costs
                .next()
                .map(|first| money(costs.fold(first, |a, b| a + b)))
        );
        result["lan_miners"] = Value::Array(miners);
        result["currency"] = json!("USD");
        result["tariff_currency"] = json!(tariff.currency);
        result["tariff_price_per_kwh"] = json!(tariff.local);
        if tariff.local.is_some() && tariff.rate.is_none() {
            result["fx_unavailable"] = json!(true);
            result["cost_unavailable_reason"] = json!(format!(
                "Your electricity tariff is in {0} and earnings are recorded in USD. No {0}-to-USD rate is available right now, so a running cost would be two different currencies subtracted from each other.",
                tariff.currency
            ));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// N12 (#53 regression) + F6 (audit-23 P2): extreme difficulty/hashrate/rate/covered_days
    /// values that overflow `difficulty * 2^32`, `daily * 30`, `monthly * rate`, or
    /// `daily * covered_days` to infinity must not emit NaN/Inf or a bogus `"known"` estimate.
    #[test]
    fn btc_mining_estimate_overflow_does_not_emit_non_finite_estimate() {
        let svc = json!({ "payment": { "currency": "BTC" } });

        // 1. Denominator overflow: difficulty * 2^32 -> Inf
        let raw_denom = json!({
            "config": {},
            "workers": [],
            "deployments": [],
            "earned": {},
            "rates_usd": { "BTC": 60000.0 },
            "pool_hashrate": {
                "btcminer": {
                    "hashrate_hs": 1.0e14,
                    "measured_at": "2026-12-14T00:00:00Z"
                }
            },
            "network_stats": {
                "state": "known",
                "source": "test",
                "difficulty": 1.0e305,
                "reward_btc_per_block": 3.125
            }
        });
        let est_denom = Snapshot::new(raw_denom).expected("btcminer", &svc, false);
        assert_eq!(est_denom["state"], json!("unreachable"));
        assert!(est_denom.get("monthly_usd").is_none());

        // 2. USD rate product overflow: daily * 30 finite, but daily * 30 * rate -> Inf
        let raw_usd = json!({
            "config": {},
            "workers": [],
            "deployments": [],
            "earned": {},
            "rates_usd": { "BTC": 1.0e200 },
            "pool_hashrate": {
                "btcminer": {
                    "hashrate_hs": 1.0e150,
                    "measured_at": "2026-12-14T00:00:00Z"
                }
            },
            "network_stats": {
                "state": "known",
                "source": "test",
                "difficulty": 1.0,
                "reward_btc_per_block": 1.0
            }
        });
        let est_usd = Snapshot::new(raw_usd).expected("btcminer", &svc, false);
        assert_eq!(est_usd["state"], json!("unreachable"));
        assert!(est_usd.get("monthly_usd").is_none());

        // 3. Covered days product overflow: daily * 30 finite, but daily * covered_days -> Inf
        let raw_days = json!({
            "config": {},
            "workers": [],
            "deployments": [],
            "earned": { "btcminer": 1.0 },
            "covered_days": { "btcminer": 1000000 },
            "rates_usd": { "BTC": 1.0 },
            "pool_hashrate": {
                "btcminer": {
                    "hashrate_hs": 1.0e300,
                    "measured_at": "2026-12-14T00:00:00Z"
                }
            },
            "network_stats": {
                "state": "known",
                "source": "test",
                "difficulty": 1.0,
                "reward_btc_per_block": 1.0e10
            }
        });
        // Control: the same rates over one covered day stay finite and known.
        let mut raw_one_day = raw_days.clone();
        raw_one_day["covered_days"]["btcminer"] = json!(1);
        let est_one_day = Snapshot::new(raw_one_day).expected("btcminer", &svc, true);
        assert_eq!(est_one_day["state"], json!("known"));
        let est_days = Snapshot::new(raw_days).expected("btcminer", &svc, true);
        assert_eq!(est_days["state"], json!("unreachable"));
        assert!(est_days.get("credited_days_usd").is_none());
    }
}
