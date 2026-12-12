use crate::{collectors, list, present, string};
use cashpilot_i18n::Catalog as Messages;
use serde_json::{Value, json};
use std::collections::HashSet;

/// Enrich an already localized service. Detail and wizard share the route and
/// deployment rules, while only detail exposes image choices and scaling limits.
pub fn enrich(
    mut svc: Value,
    rating: &Value,
    fixture: &Value,
    messages: &Messages<'_>,
    detail: bool,
) -> Value {
    let slug = string(&svc["slug"]);
    let docker = &svc["docker"];
    let nodes: HashSet<_> = list(&fixture["containers"])
        .iter()
        .filter(|c| c["slug"] == slug)
        .map(|c| c["_node"].as_str().unwrap_or("unknown"))
        .collect();
    let deployed = !nodes.is_empty()
        || list(&fixture["deployments"])
            .iter()
            .any(|d| d["slug"] == slug);
    let has_image = present(&docker["image"]);
    let third_party = has_image && docker["official"] == false;
    let needs_ack = third_party
        && list(&docker["env"]).iter().any(|e| {
            e["secret"] == true || string(&e["key"]).to_ascii_lowercase().contains("password")
        });
    let mut grade = rating.clone();
    if grade["rated"] == true {
        for field in ["cons", "pros"] {
            grade[field] = Value::Array(list(&svc["rating"][field]).to_vec());
        }
        grade["top_cons"] = Value::Array(list(&grade["cons"]).iter().take(3).cloned().collect());
    }
    let mut extra = route_fields(&svc, fixture, messages);
    extra["deployed"] = deployed.into();
    extra["node_count"] = nodes.len().into();
    extra["third_party_image"] = third_party.into();
    extra["requires_third_party_secret_ack"] = needs_ack.into();
    extra["has_collector"] = collectors::args(slug).is_some().into();
    extra["rating_result"] = grade;
    if detail {
        let reason = scaling_reason(&svc, messages);
        extra["max_instances"] = if reason.is_empty() {
            10.into()
        } else {
            1.into()
        };
        extra["max_instances_reason"] = reason.into();
        extra["copies_need_volumes"] = (docker["volume_per_copy"] == true).into();
        extra["custom_images"] = Value::Object(
            fixture["custom_images"][slug]
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
    } else {
        extra["manual_only"] = (!has_image).into();
    }
    if let (Some(record), Value::Object(fields)) = (svc.as_object_mut(), extra) {
        record.extend(fields);
    }
    svc
}

fn scaling_reason(svc: &Value, messages: &Messages<'_>) -> String {
    let docker = &svc["docker"];
    let limit = &svc["requirements"]["devices_per_ip"];
    let mut params = json!({"name":svc["name"]});
    let key = if limit == 1 || string(limit).trim().parse::<i64>() == Ok(1) {
        "api.allows_one_device_per_ip"
    } else if docker["gpu"].is_object() {
        "api.uses_machine_s_gpu_which"
    } else if docker["serial_devices"] == true {
        "api.reads_machine_s_receiver_which"
    } else if present(&docker["volumes"]) && docker["volume_per_copy"] != true {
        "api.keeps_data_volume_host_directory"
    } else if present(&docker["ports"]) {
        "api.publishes_port_host_which_two"
    } else if let Some(id) = svc["device_link"]["id_env"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        params["label"] = list(&docker["env"])
            .iter()
            .find(|e| e["key"] == id)
            .and_then(|e| e["label"].as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .into();
        "api.knows_each_device_which_two"
    } else {
        return String::new();
    };
    messages.t(key, &params)
}

fn route_fields(svc: &Value, fixture: &Value, messages: &Messages<'_>) -> Value {
    let docker = &svc["docker"];
    let caps: HashSet<_> = list(&docker["cap_add"])
        .iter()
        .filter_map(Value::as_str)
        .map(|cap| cap.to_ascii_uppercase())
        .map(|cap| cap.strip_prefix("CAP_").unwrap_or(&cap).to_owned())
        .collect();
    let devices: HashSet<_> = list(&docker["devices"])
        .iter()
        .filter_map(Value::as_str)
        .map(|d| {
            d.split(':')
                .next()
                .unwrap_or_default()
                .trim_end_matches('/')
        })
        .collect();
    let udp = present(&docker["udp_port_range"]);
    let needs: Vec<_> = [
        ("net_admin", caps.contains("NET_ADMIN")),
        ("net_raw", caps.contains("NET_RAW")),
        ("tun_device", devices.contains("/dev/net/tun")),
        ("no_inbound", udp),
        ("account_risk", present(&svc["requirements"]["proxy_risk"])),
    ]
    .into_iter()
    .filter_map(|(key, needed)| needed.then_some(key))
    .collect();
    let mut routes = json!({});
    let mut missing = json!({});
    for row in list(&fixture["worker_specs"])
        .iter()
        .filter(|row| row["slug"] == svc["slug"])
    {
        let route = &row["spec"]["route"];
        let Some(proxy) = route["proxy_id"].as_u64().filter(|&id| id > 0) else {
            continue;
        };
        let worker = row["worker_id"].to_string();
        routes[&worker] = proxy.into();
        let given = list(&route["acknowledged"]);
        let absent: Vec<_> = needs
            .iter()
            .copied()
            .filter(|key| !given.iter().any(|v| v == *key))
            .collect();
        if !absent.is_empty() {
            missing[&worker] = json!(absent);
        }
    }
    let host_device =
        devices.iter().any(|&d| d != "/dev/net/tun") || docker["serial_devices"] == true;
    let risky = ["ALL", "SYS_ADMIN"]
        .into_iter()
        .filter(|&c| caps.contains(c))
        .collect::<Vec<_>>()
        .join(", ");
    json!({
        "route_refusal": refusal(svc, messages, host_device, &risky),
        "route_needs": needs, "route_udp": udp, "routes": routes, "route_acks_missing": missing,
    })
}

fn refusal(svc: &Value, messages: &Messages<'_>, host_device: bool, risky: &str) -> Option<String> {
    let docker = &svc["docker"];
    let reqs = &svc["requirements"];
    let mut params = json!({"name":svc["name"]});
    for kind in ["container", "proxy"] {
        let prohibited = &reqs[format!("{kind}_prohibited")];
        if present(prohibited) {
            let mut key = format!("api.terms_forbid_{kind}");
            if present(&prohibited["source"]) {
                params["source"] = prohibited["source"].clone();
                key.push_str("_source");
            }
            return Some(messages.t(&key, &params));
        }
    }
    let key = if docker["network_mode"] == "host" {
        "api.uses_host_s_network_cannot"
    } else if present(&docker["ports"]) {
        "api.publishes_port_host_which_proxied"
    } else if docker["gpu"].is_object() {
        "api.needs_machine_s_gpu_which"
    } else if host_device {
        "api.needs_device_host_which_proxied"
    } else if !risky.is_empty() {
        params["risky"] = risky.into();
        "api.asks_reaches_past_namespace"
    } else {
        return None;
    };
    Some(messages.t(key, &params))
}
