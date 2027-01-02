use chrono::NaiveDate;
use serde_json::Value;
use std::collections::HashSet;
use url::Url;

pub(crate) type Check = Result<(), &'static str>;

pub(crate) fn text(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

pub(crate) fn only(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|m| m.keys().all(|k| keys.contains(&k.as_str())))
}

pub(crate) fn date(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == 10
            && !s.starts_with("0000")
            && s.bytes().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            })
            && s.parse::<NaiveDate>().is_ok()
    })
}

pub(crate) fn flags(v: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|k| v.get(k).is_none_or(Value::is_boolean))
}

pub(crate) fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

pub(crate) fn positive(v: &Value) -> bool {
    v.as_u64().is_some_and(|n| n > 0)
}

pub(crate) fn https(v: &Value) -> Option<Url> {
    let s = v.as_str()?.strip_prefix("https://")?;
    if s.starts_with('/') {
        return None;
    }
    Url::parse(v.as_str()?).ok().filter(Url::has_host)
}

pub(crate) fn service(data: &mut Value, warn: &mut impl FnMut(&'static str)) -> Check {
    if ![
        "name",
        "slug",
        "category",
        "status",
        "description",
        "docker",
    ]
    .iter()
    .all(|key| data.get(key).is_some())
    {
        return Err("missing required field");
    }
    let slug = data["slug"].as_str().ok_or("invalid slug")?;
    if slug.is_empty()
        || slug.starts_with("custom-")
        || slug == "tunnel"
        || slug.starts_with("tunnel-")
        || matches!(slug.rsplit('-').next(), Some("next" | "moving"))
    {
        return Err("empty or reserved slug");
    }
    if !matches!(
        data["category"].as_str(),
        Some("bandwidth" | "depin" | "storage" | "compute" | "mining" | "sensors")
    ) {
        return Err("invalid category");
    }
    if !matches!(
        data["status"].as_str(),
        Some("active" | "beta" | "broken" | "dead" | "dropped")
    ) {
        return Err("invalid status");
    }
    if !data["priority"].is_null() && !positive(&data["priority"]) {
        return Err("invalid priority");
    }
    if !data["campaign_ends"].is_null() && !date(&data["campaign_ends"]) {
        return Err("invalid campaign_ends");
    }
    if !data["disclosure"].is_null() && !data["disclosure"].is_object() {
        return Err("invalid disclosure");
    }
    if !data["support_url"].is_null()
        && !data["support_url"]
            .as_str()
            .is_some_and(|s| s.starts_with("https://"))
    {
        return Err("invalid support_url");
    }
    let incidents = &data["incidents"];
    if !incidents.is_null()
        && !incidents.as_array().is_some_and(|a| {
            a.iter().all(|i| {
                only(i, &["date", "title", "source_url", "summary"])
                    && date(&i["date"])
                    && text(&i["title"])
                    && text(&i["summary"])
                    && https(&i["source_url"]).is_some()
            })
        })
    {
        return Err("invalid incidents");
    }
    let req = &data["requirements"];
    if !flags(req, &["residential_ip", "vps_ip", "gpu"])
        || ["devices_per_account", "devices_per_ip"]
            .iter()
            .any(|k| !req[k].is_null() && !req[k].is_u64())
        || req.get("hosting_note").is_some_and(|v| !v.is_string())
    {
        return Err("invalid requirements");
    }
    for k in ["proxy_prohibited", "proxy_risk"] {
        let value = &req[k];
        if !value.is_null()
            && !value.is_boolean()
            && !(value.is_object()
                && (value["source"].is_null()
                    || value["source"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("https://"))))
        {
            return Err("invalid proxy requirements");
        }
    }
    if !flags(&data["collector"], &["account_setting_optional"]) {
        return Err("collector.account_setting_optional must be a boolean");
    }
    payouts(data)?;
    crate::docker::validate(data)?;
    if data.get("obligations").is_some() {
        let mut seen = HashSet::new();
        let rules = data["obligations"].take();
        let mut kept = Vec::new();
        if !rules.is_array() {
            warn("invalid obligations dropped");
        }
        for rule in list(&rules) {
            if obligation(rule, data) && seen.insert(rule["id"].as_str().unwrap()) {
                // A newer service file must not take a reminder away.
                let mut rule = rule.clone();
                if !only(&rule, OBLIGATION) || !only(&rule["when"], WHEN) {
                    warn("unknown name in an obligation ignored");
                    known(&mut rule, OBLIGATION);
                    known(&mut rule["when"], WHEN);
                }
                kept.push(rule);
            } else {
                warn("invalid obligation dropped");
            }
        }
        data["obligations"] = Value::Array(kept);
    }
    if let Some(reward) = data.get("daily_reward")
        && !daily_reward(reward, data)
    {
        warn("invalid daily_reward dropped");
        data.as_object_mut().unwrap().shift_remove("daily_reward");
    }
    // A bad link must not take the service away: only the link goes.
    if !drop_other_link(Some(data), "website")
        | !drop_other_link(data.get_mut("referral"), "signup_url")
        | !drop_other_link(data.get_mut("cashout"), "dashboard_url")
    {
        warn("link that is not a web address dropped");
    }
    Ok(())
}

/// Keep a link only when it opens a web page. Plain http stays: some dashboards run on the
/// user's own network. True when nothing had to go.
fn drop_other_link(owner: Option<&mut Value>, key: &str) -> bool {
    let Some(map) = owner.and_then(Value::as_object_mut) else {
        return true;
    };
    let bad = map.get(key).and_then(Value::as_str).is_some_and(|link| {
        let link = link.trim().to_ascii_lowercase();
        !link.is_empty() && !link.starts_with("https://") && !link.starts_with("http://")
    });
    if bad {
        map.shift_remove(key);
    }
    !bad
}

fn payouts(data: &Value) -> Check {
    let c = &data["cashout"];
    let min = c["min_amount"].as_f64().unwrap_or_default();
    let currency = text(&c["currency"]);
    if !flags(c, &["min_fixed", "min_exclusive", "prefer_payout_currency"])
        || (c["min_fixed"] == true && (c["method"] != "auto" || min <= 0.0 || !currency))
        || (!c["min_after_first"].is_null()
            && (c["min_fixed"] == true
                || !c["min_after_first"]
                    .as_f64()
                    .is_some_and(|a| a > 0.0 && a < min)))
        || (c["prefer_payout_currency"] == true && !currency)
    {
        return Err("invalid cashout minimum or currency");
    }
    let aliases = &c["currency_aliases"];
    if !aliases.is_null()
        && (!currency
            || !aliases.as_array().is_some_and(|a| {
                a.iter().all(|v| {
                    v.as_str().is_some_and(|s| {
                        (1..=12).contains(&s.len())
                            && s.bytes()
                                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                    })
                })
            }))
    {
        return Err("invalid cashout.currency_aliases");
    }
    if !flags(data, &["payout_unverified"])
        || !data["collector"]["accrual"].is_null() && data["collector"]["accrual"] != "pool"
    {
        return Err("invalid payout marker or collector.accrual");
    }
    if let Some(v) = data.get("payout_verified") {
        let q = v["quarter"].as_str().unwrap_or_default().as_bytes();
        if !only(v, &["quarter", "method"])
            || !matches!(v["method"].as_str(), Some("crypto" | "fiat"))
            || q.len() != 7
            || !q[..4].iter().all(u8::is_ascii_digit)
            || &q[4..6] != b"-Q"
            || !(b'1'..=b'4').contains(&q[6])
        {
            return Err("invalid payout_verified");
        }
    }
    Ok(())
}

fn plain(v: &Value, limit: usize) -> bool {
    text(v)
        && v.as_str()
            .is_some_and(|s| !s.contains(['{', '<']) && s.chars().count() <= limit)
}

fn domain(v: &Value) -> Option<String> {
    let url = https(v)?;
    // Only DNS names have a registrable suffix. The URL parser has
    // already canonicalized IPv4 and IPv6 addresses.
    let host = url.host_str()?;
    if url.domain().is_none() {
        return Some(host.to_owned());
    }
    let mut parts = host.split('.').rev().filter(|p| !p.is_empty());
    let tld = parts.next()?;
    let label = parts.next()?;
    if tld.len() == 2
        && matches!(
            label,
            "ac" | "co"
                | "com"
                | "edu"
                | "gob"
                | "go"
                | "gov"
                | "ne"
                | "net"
                | "nom"
                | "or"
                | "org"
        )
    {
        return None;
    }
    Some(format!("{label}.{tld}"))
}

fn own_link(v: &Value, service: &Value) -> bool {
    let Some(target) = domain(v) else {
        return false;
    };
    [
        &service["website"],
        &service["cashout"]["dashboard_url"],
        &service["referral"]["signup_url"],
    ]
    .into_iter()
    .filter_map(domain)
    .any(|d| d == target)
}

const OBLIGATION: &[&str] = &[
    "id",
    "action",
    "title",
    "loss",
    "how",
    "url",
    "when",
    "warn_days",
    "source",
    "checked",
];
const WHEN: &[&str] = &["date", "every", "on", "due_days", "since", "days"];

/// Leave out the names that are not in `keys`.
fn known(object: &mut Value, keys: &[&str]) {
    if let Some(object) = object.as_object_mut() {
        object.retain(|name, _| keys.contains(&name.as_str()));
    }
}

/// Whether `when` holds none of the other forms. A name that is unknown here does not count.
fn form(when: &Value, keys: &[&str]) -> bool {
    WHEN.iter()
        .all(|k| keys.contains(k) || when.get(k).is_none())
}

fn obligation(rule: &Value, service: &Value) -> bool {
    let when = &rule["when"];
    let valid_when = if when.get("date").is_some() {
        form(when, &["date"]) && date(&when["date"])
    } else if when.get("every").is_some() {
        form(when, &["every", "on", "due_days"])
            && when["every"] == "month"
            && matches!(when["on"].as_u64(), Some(1..=28))
            && positive(&when["due_days"])
    } else {
        form(when, &["since", "days"])
            && matches!(
                when["since"].as_str(),
                Some("over_minimum" | "last_activity" | "last_increase" | "last_payout")
            )
            && positive(&when["days"])
    };
    valid_when
        && rule["id"].as_str().is_some_and(|s| {
            s.split('-').all(|p| {
                !p.is_empty()
                    && p.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
        })
        && matches!(
            rule["action"].as_str(),
            Some("claim" | "withdraw" | "keep-active")
        )
        && plain(&rule["title"], 80)
        && plain(&rule["loss"], usize::MAX)
        && rule.get("how").is_none_or(|v| plain(v, usize::MAX))
        && rule.get("url").is_none_or(|v| own_link(v, service))
        && domain(&rule["source"]).is_some()
        && date(&rule["checked"])
        && rule.get("warn_days").is_none_or(|v| {
            v.as_array().is_some_and(|a| {
                !a.is_empty()
                    && a.iter().all(Value::is_u64)
                    && a.windows(2).all(|p| p[0].as_u64() > p[1].as_u64())
            })
        })
}

fn daily_reward(r: &Value, service: &Value) -> bool {
    if !date(&r["checked"]) || r.get("source").is_some_and(|s| https(s).is_none()) {
        return false;
    }
    if r["exists"] == false {
        return only(r, &["exists", "source", "checked"]);
    }
    let auto = &r["auto_claim"];
    r["exists"] == true
        && only(
            r,
            &[
                "exists",
                "what",
                "how",
                "window",
                "hours",
                "claim",
                "url",
                "source",
                "checked",
                "auto_claim",
            ],
        )
        && plain(&r["what"], 160)
        && r.get("how").is_none_or(|s| plain(s, 240))
        && match r["window"].as_str() {
            Some("rolling") => matches!(r["hours"].as_u64(), Some(1..=744)),
            Some("day" | "month") => r.get("hours").is_none(),
            _ => false,
        }
        && matches!(r["claim"].as_str(), Some("dashboard" | "app" | "extension"))
        && (r["claim"] != "dashboard" || r.get("url").is_some())
        && r.get("url").is_none_or(|v| own_link(v, service))
        && only(auto, &["verdict", "source", "clause", "checked"])
        && matches!(
            auto["verdict"].as_str(),
            Some("allowed" | "forbidden" | "unknown")
        )
        && https(&auto["source"]).is_some()
        && date(&auto["checked"])
        && ((auto["verdict"] != "forbidden" && auto["clause"].is_null())
            || plain(&auto["clause"], 400))
}

#[cfg(test)]
mod tests {
    use super::{own_link, service};
    use serde_json::json;

    #[test]
    fn action_links_use_the_complete_ip_or_the_dns_suffix() {
        for (site, target, allowed) in [
            ("192.0.2.1", "198.51.2.1", false),
            ("192.0.2.1", "192.0.2.1", true),
            ("[2001:db8::1]", "[2001:db8::2]", false),
            ("[2001:db8::1]", "[2001:db8:0::1]", true),
            ("www.example.org", "rewards.example.org", true),
        ] {
            let service = json!({"website":format!("https://{site}")});
            assert_eq!(
                own_link(&json!(format!("https://{target}/claim")), &service),
                allowed
            );
        }
    }

    #[test]
    fn catalog_refuses_slugs_that_name_a_tunnel() {
        for (slug, refused) in [("tunnel", true), ("tunnel-x", true), ("tunnelbear", false)] {
            let mut data = json!({
                "name": "X",
                "slug": slug,
                "category": "bandwidth",
                "status": "active",
                "description": "x",
                "docker": {"image": "x/x:1"}
            });
            let mut warn = |_: &'static str| {};
            let res = service(&mut data, &mut warn);
            assert_eq!(res.is_err(), refused, "slug={slug:?} res={res:?}");
        }
    }
}
