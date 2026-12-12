use super::{Messages, list, name, present, text};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeSet, net::IpAddr, sync::LazyLock};

const FIELDS: [&str; 5] = [
    "sells",
    "third_party_traffic",
    "data_collected",
    "isp_risk",
    "account_rules",
];

pub fn parse_verdict(v: &Value) -> Option<bool> {
    static VERDICT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(yes|no|true|false)\s*(?:[.,:;!?]|[—–-]\s|$)").unwrap());
    if let Some(b) = v.as_bool() {
        return Some(b);
    }
    VERDICT
        .captures(text(v).trim())
        .map(|c| matches!(c[1].to_ascii_lowercase().as_str(), "yes" | "true"))
}
fn answer(v: &Value) -> String {
    match v {
        Value::Bool(true) => "yes".into(),
        Value::Bool(false) => "no".into(),
        Value::String(s) => s.trim().to_owned(),
        _ if present(v) => v.to_string(),
        _ => String::new(),
    }
}
pub fn disclosure(s: &Value, m: &Messages<'_>) -> Value {
    let raw = &s["disclosure"];
    let mut answers = json!({});
    let mut questions = json!({});
    let mut missing = Vec::new();
    let mut unknown = Vec::new();
    for field in FIELDS {
        questions[field] = m
            .t(&format!("disclosure.field.{field}"), &Value::Null)
            .into();
        let a = answer(&raw[field]);
        let lower = a.to_lowercase();
        if a.is_empty() {
            missing.push(field);
            continue;
        }
        if lower.starts_with("unknown") {
            unknown.push(field)
        }
        answers[field] = match lower.as_str() {
            "yes" | "no" => m.t(&format!("disclosure.{lower}"), &Value::Null),
            _ => a,
        }
        .into();
    }
    let total = FIELDS.len();
    let documented = missing.len() != total;
    let mut params = json!({"name":name(s),"total":total});
    let key = if !present(s) {
        "disclosure.no_disclosure_service"
    } else if !documented {
        "disclosure.summary.not_documented"
    } else if unknown.len() == total {
        "disclosure.summary.all_unknown"
    } else if missing.is_empty() && unknown.is_empty() {
        "disclosure.summary.documented"
    } else {
        let first = m.t(
            "disclosure.summary.part.unanswered",
            &json!({"count":missing.len()}),
        );
        let last = m.t(
            "disclosure.summary.part.unknown",
            &json!({"count":unknown.len()}),
        );
        params["parts"] = if missing.is_empty() {
            last
        } else if unknown.is_empty() {
            first
        } else {
            m.t(
                "disclosure.summary.parts_and",
                &json!({"first":first,"last":last}),
            )
        }
        .into();
        "disclosure.summary.partly"
    };
    json!({"slug":s["slug"],"documented":documented,"answers":answers,"unanswered":missing,"unknown":unknown,
        "answered_count":total-missing.len(),"total_questions":total,"routes_third_party_traffic":parse_verdict(&raw["third_party_traffic"]),
        "critical_unanswered":missing.contains(&"third_party_traffic"),"questions":questions,"summary":m.t(key,&params)})
}

pub fn coverage<'a>(services: impl IntoIterator<Item = &'a Value>) -> Value {
    let (mut total, mut documented) = (0, 0);
    let mut missing = BTreeSet::new();
    for s in services {
        total += 1;
        if FIELDS
            .iter()
            .any(|&field| !answer(&s["disclosure"][field]).is_empty())
        {
            documented += 1
        } else {
            missing.insert(text(&s["slug"]));
        }
    }
    json!({"total":total,"documented":documented,"undocumented":missing.len(),"undocumented_slugs":missing})
}

fn attribution(s: &Value) -> Value {
    let name = name(s);
    match parse_verdict(&s["disclosure"]["third_party_traffic"]) {
        Some(false) => Value::Null,
        None => json!({"slug":s["slug"],"documented":false,
            "headline":format!("Nobody has documented what {name} does with your connection."),
            "body":"That is not the same as it being safe. Most services in this category resell access to your internet connection, which means other people's traffic leaves under your IP and is attributed to you. Until somebody writes down what this one does, assume it might and check the provider's terms — and your ISP's — yourself.",
            "lateral_note":"Consider putting these containers on a network that cannot reach the rest of your LAN.",
            "source":"No disclosure entry exists for this service in the catalog."}),
        Some(true) => json!({"slug":s["slug"],"documented":true,
            "headline":format!("{name} sells access to your internet connection."),
            "body":"Other people's traffic will leave your connection under your IP address, and anything they do with it looks like you to the outside world — to your ISP, to sites that block the address, and to law enforcement. You cannot see or filter what they send. Check your ISP's terms before running this: many consumer contracts prohibit resharing the connection, and the account that gets suspended is yours.",
            "lateral_note":"Consider putting these containers on a network that cannot reach the rest of your LAN. A hostile image's realistic prize is your NAS, your Home Assistant, or your password manager — not the bandwidth.",
            "source":"This service's own disclosure entry in the catalog."}),
    }
}
fn loopback(s: &str) -> bool {
    matches!(s.trim(), "" | "localhost")
        || s.trim().parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}
fn ports(d: &Value) -> Vec<String> {
    // The catalog loader has already validated each static mapping.
    let mut result: Vec<_> = list(&d["ports"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|p| {
            p.matches(':').count() != 2 || !loopback(p.split(':').next().unwrap_or_default())
        })
        .map(str::to_owned)
        .collect();
    for key in ["ui_port", "udp_port_range"] {
        let port = &d[key];
        if !port.is_object() {
            continue;
        }
        let default = list(&d["env"])
            .iter()
            .find(|e| e["key"] == port["env"])
            .map_or("", |e| text(&e["default"]));
        if key == "ui_port" && !default.split(',').all(loopback) {
            let number = &port["port"];
            result.push(format!(
                "{default}:{}",
                number
                    .as_str()
                    .map_or_else(|| number.to_string(), str::to_owned)
            ));
        } else if key == "udp_port_range" && !default.is_empty() {
            result.push(format!("{default}/udp"))
        }
    }
    result
}
fn isolation(s: &Value, m: &Messages<'_>) -> Value {
    let d = &s["docker"];
    let host = text(&d["network_mode"]).trim().eq_ignore_ascii_case("host");
    let mut exceptions = Vec::new();
    if host {
        exceptions.push(json!({"kind":"host_network","detail":m.t("lan_isolation.service_runs_host_network_container",&Value::Null)}))
    }
    for p in ports(d) {
        exceptions.push(json!({"kind":"inbound_port","detail":m.t("lan_isolation.port_must_accept_inbound_connections",&json!({"port":p}))}));
    }
    // Only Storj has a URL argument in the pinned collector registry.
    if s["slug"] == "storj" {
        exceptions.push(json!({"kind":"collector_reachability","detail":m.t("lan_isolation.cashpilot_reads_service_s_earnings",&json!({"url_args":"api_url"}))}));
    }
    let name = name(s);
    let (verdict, summary) = if host {
        (
            "not_isolatable",
            format!(
                "{name} runs on the host network, so it shares the host's interfaces directly and a container bridge cannot contain it. Isolating it means a VLAN or a separate machine."
            ),
        )
    } else if !exceptions.is_empty() {
        (
            "needs_exceptions",
            format!(
                "{name} can run on an isolated bridge, but {} exception(s) must be allowed through or it will stop working.",
                exceptions.len()
            ),
        )
    } else {
        (
            "isolatable",
            format!(
                "{name} needs no inbound access and can be confined to an isolated bridge as-is."
            ),
        )
    };
    json!({"slug":s["slug"],"verdict":verdict,"exceptions":exceptions,"blocked_destinations":["10.0.0.0/8","172.16.0.0/12","192.168.0.0/16","169.254.0.0/16"],"network_name":"cashpilot-isolated","bridge_interface":"cp-isolated","summary":summary})
}
fn domain(v: &Value) -> Option<String> {
    let s = v.as_str()?.strip_prefix("https://")?;
    let url = url::Url::parse(&format!("https://{s}")).ok()?;
    let mut labels = url.host_str()?.rsplit('.').filter(|x| !x.is_empty());
    let (tld, second) = (labels.next()?, labels.next()?);
    if tld.len() == 2
        && matches!(
            second,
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
    Some(format!("{second}.{tld}"))
}
fn mining(s: &Value) -> Value {
    let Some(mut facts) = s["mining"].as_object().cloned() else {
        return Value::Null;
    };
    if present(&s["referral"]["code"])
        && let Some(source) = domain(&s["mining"]["dev_fee_source"])
        && [&s["referral"]["signup_url"], &s["website"]]
            .into_iter()
            .filter_map(domain)
            .any(|d| d == source)
    {
        facts.remove("dev_fee_source");
    }
    if present(&s["payout"]["model"]) {
        facts.insert("payout_model".into(), s["payout"]["model"].clone());
    }
    Value::Object(facts)
}
pub fn deploy_risk(s: &Value, m: &Messages<'_>) -> Value {
    json!({"slug":s["slug"],"attribution":attribution(s),"isolation":isolation(s,m),"mining":mining(s)})
}
