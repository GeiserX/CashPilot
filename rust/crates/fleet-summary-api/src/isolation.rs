use super::{Snapshot, array, t, text};
use core::net::{IpAddr, Ipv4Addr};
use serde_json::{Value, json};

// These are reserved policy ranges in the guide, never worker observations.
const BLOCKED: [&str; 4] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
];
const NETWORK: &str = "cashpilot-isolated";
const BRIDGE: &str = "cp-isolated";

fn snippet() -> String {
    let blocked = BLOCKED.map(|net| format!("#   {net}")).join("\n");
    format!(
        r#"networks:
  {NETWORK}:
    name: {NETWORK}
    driver: bridge
    driver_opts:
      com.docker.network.bridge.name: "{BRIDGE}"

# Docker alone does NOT stop a container reaching your LAN. Add host firewall
# rules on the {BRIDGE} interface denying these destinations:
{blocked}
# ...while still allowing the exceptions listed for each service, or the
# services that need inbound ports will silently stop earning.
"#
    )
}

fn public_mapping(mapping: &str) -> bool {
    let raw = mapping.trim();
    let pair = raw
        .strip_suffix("/tcp")
        .or_else(|| raw.strip_suffix("/udp"))
        .unwrap_or(raw);
    let parts: Vec<_> = pair.split(':').collect();
    let port =
        |s: &str| s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u16>().is_ok_and(|p| p > 0);
    match parts.as_slice() {
        [host, container] => port(host) && port(container),
        [addr, host, container] => {
            addr.parse::<Ipv4Addr>().is_ok_and(|a| !a.is_loopback())
                && port(host)
                && port(container)
        }
        _ => false,
    }
}

fn published(docker: &Value) -> Vec<String> {
    let mut ports: Vec<_> = array(&docker["ports"])
        .iter()
        .filter_map(Value::as_str)
        .filter(|m| public_mapping(m))
        .map(str::to_owned)
        .collect();
    for key in ["ui_port", "udp_port_range"] {
        let spec = &docker[key];
        if !spec.is_object() {
            continue;
        }
        let default = array(&docker["env"])
            .iter()
            .find(|entry| entry["key"] == spec["env"])
            .map(|entry| text(&entry["default"]))
            .unwrap_or_default();
        if key == "udp_port_range" {
            if !default.is_empty() {
                ports.push(format!("{default}/udp"))
            }
        } else if default.split(',').map(str::trim).any(|s| {
            !matches!(s, "" | "localhost") && !s.parse::<IpAddr>().is_ok_and(|a| a.is_loopback())
        }) {
            let port = &spec["port"];
            let label = port
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| port.to_string());
            ports.push(format!("{default}:{label}"));
        }
    }
    ports
}

impl Snapshot {
    pub fn isolation_guide(&self) -> Value {
        let mut guide = json!({"network_name":NETWORK,"blocked_destinations":BLOCKED,"compose_snippet":snippet(),
            "isolatable":[],"needs_exceptions":[],"not_isolatable":[]});
        for service in array(&self.raw["services"]) {
            let slug = &service["slug"];
            let name = service["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| slug.as_str())
                .unwrap_or("This service");
            let docker = &service["docker"];
            // No image means no container, so a bridge says nothing about the service.
            if text(&docker["image"]).is_empty() {
                continue;
            }
            let host = text(&docker["network_mode"])
                .trim()
                .eq_ignore_ascii_case("host");
            let mut exceptions = Vec::new();
            if host {
                exceptions.push(json!({"kind":"host_network","detail":t("lan_isolation.service_runs_host_network_container",&Value::Null)}));
            }
            for port in published(docker) {
                exceptions.push(json!({"kind":"inbound_port","detail":t("lan_isolation.port_must_accept_inbound_connections",&json!({"port":port}))}));
            }
            let args = array(&self.raw["collector_args"][text(slug)])
                .iter()
                .filter_map(Value::as_str)
                .filter(|a| a.to_ascii_lowercase().contains("url"))
                .map(|a| a.trim_start_matches('?'))
                .collect::<Vec<_>>()
                .join(", ");
            if !args.is_empty() {
                exceptions.push(json!({"kind":"collector_reachability","detail":t("lan_isolation.cashpilot_reads_service_s_earnings",&json!({"url_args":args}))}));
            }
            let (bucket, row) = if host {
                (
                    "not_isolatable",
                    json!(format!(
                        "{name} runs on the host network, so it shares the host's interfaces directly and a container bridge cannot contain it. Isolating it means a VLAN or a separate machine."
                    )),
                )
            } else if !exceptions.is_empty() {
                (
                    "needs_exceptions",
                    json!(format!(
                        "{name} can run on an isolated bridge, but {} exception(s) must be allowed through or it will stop working.",
                        exceptions.len()
                    )),
                )
            } else {
                ("isolatable", Value::Null)
            };
            let result = if row.is_null() {
                slug.clone()
            } else {
                json!({"slug":slug,"verdict":bucket,"exceptions":exceptions,"blocked_destinations":BLOCKED,"network_name":NETWORK,"bridge_interface":BRIDGE,"summary":row})
            };
            guide[bucket]
                .as_array_mut()
                .expect("guide bucket")
                .push(result);
        }
        guide
    }
}
