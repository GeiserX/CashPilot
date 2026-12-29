//! How many copies of a service this computer may run, and why not more (Go
//! `internal/services/instances.go`). The sentences are those of Go, in English.

use crate::catalog_ops::ServiceRecord;
use serde::Serialize;

/// A ceiling against a typing error, not an advice: on one connection most providers pay for one.
pub const MAX_INSTANCES: u32 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScalingLimit {
    pub max: u32,
    /// Empty when more than one is allowed.
    pub reason: String,
}

/// The limit of `svc`. Go has one reason more, for a service that runs as a program of this
/// computer; this app runs none.
pub fn scaling_limit(svc: &ServiceRecord) -> ScalingLimit {
    let why = why_only_one(svc);
    let name = [&svc.name, &svc.slug].into_iter().find(|n| !n.is_empty());
    let name = name.map_or("", String::as_str);
    match why {
        Some(why) => ScalingLimit {
            max: 1,
            reason: format!("{name} {why}"),
        },
        None => ScalingLimit {
            max: MAX_INSTANCES,
            reason: String::new(),
        },
    }
}

fn why_only_one(svc: &ServiceRecord) -> Option<String> {
    let docker = &svc.docker;
    let per_ip = svc.raw["requirements"]["devices_per_ip"].as_f64();
    let why = if per_ip == Some(1.0) {
        "allows one device per IP address, so a second copy on one machine earns nothing."
    } else if docker.gpu.is_some() {
        "uses this computer's GPU, which two copies would share."
    } else if docker.serial_devices {
        "reads this computer's USB receiver, whose data two copies would split between them."
    } else if !docker.volumes.is_empty() && !docker.per_copy_volumes() {
        let source = |v: &String| v.split(':').next().unwrap_or("").to_owned();
        if docker.volumes.iter().any(|v| host_folder(&source(v))) {
            "keeps data in a host directory, which two copies would share."
        } else {
            "keeps data in a named volume, which two copies would share."
        }
    } else if docker.publishes_ports() {
        "publishes a port on the host, which two copies cannot share."
    } else {
        // Copies get the same settings, so all would report one device ID.
        let id = svc.raw["device_link"]["id_env"].as_str();
        let id = id.filter(|id| !id.is_empty())?;
        let env = svc.raw["docker"]["env"].as_array();
        let of_id = |e: &&serde_json::Value| e["key"] == id;
        let label = env.into_iter().flatten().find(of_id);
        let label = label.and_then(|e| e["label"].as_str());
        let label = label.filter(|l| !l.is_empty()).unwrap_or(id);
        return Some(format!(
            "knows each device by its {label}, which two copies would share."
        ));
    };
    Some(why.to_owned())
}

/// Whether the first part of a volume is a folder of this computer, not a named volume (Go
/// `proxies.HostFolder`).
fn host_folder(source: &str) -> bool {
    source.starts_with(['/', '.', '~', '$'])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn limit(docker: Value, raw: Value) -> ScalingLimit {
        let mut spec = json!({"image": "example/one:1"});
        for (key, value) in docker.as_object().unwrap() {
            spec[key] = value.clone();
        }
        let service = json!({
            "slug": "one", "name": "One", "category": "", "status": "active", "description": "",
            "shortDescription": "", "custom": false, "docker": spec, "raw": raw,
        });
        scaling_limit(&serde_json::from_value(service).unwrap())
    }

    /// The order counts too: a service with two reasons has the first one.
    #[test]
    fn each_reason_for_only_one_copy_is_told() {
        let more = [
            limit(json!({}), json!({})),
            limit(json!({}), json!({"requirements": {"devices_per_ip": 2}})),
            limit(
                json!({"volumes": ["one-data:/data"], "volume_per_copy": true}),
                json!({}),
            ),
            limit(json!({}), json!({"device_link": {"id_env": ""}})),
        ];
        for limit in more {
            assert_eq!((limit.max, limit.reason.as_str()), (10, ""));
        }
        let port = json!({"port": 80});
        let id = json!({"device_link": {"id_env": "ID"}});
        let named = json!({
            "device_link": {"id_env": "ID"},
            "docker": {"env": [{"key": "OTHER", "label": "no"}, {"key": "ID", "label": "Device ID"}]},
        });
        for (docker, raw, why) in [
            (
                json!({"serial_devices": true}),
                json!({"requirements": {"devices_per_ip": 1}}),
                "One allows one device per IP address, so a second copy on one machine earns nothing.",
            ),
            (
                json!({"serial_devices": true, "volumes": ["a:/a"]}),
                json!({}),
                "One reads this computer's USB receiver, whose data two copies would split between them.",
            ),
            (
                json!({"volumes": ["a:/a"], "ui_port": port}),
                json!({}),
                "One keeps data in a named volume, which two copies would share.",
            ),
            (
                json!({"volumes": ["a:/a", "~/b:/b"], "volume_per_copy": true}),
                json!({}),
                "One keeps data in a host directory, which two copies would share.",
            ),
            (
                json!({"ui_port": port}),
                id.clone(),
                "One publishes a port on the host, which two copies cannot share.",
            ),
            (
                json!({}),
                id,
                "One knows each device by its ID, which two copies would share.",
            ),
            (
                json!({}),
                named,
                "One knows each device by its Device ID, which two copies would share.",
            ),
        ] {
            let got = limit(docker, raw);
            assert_eq!((got.max, got.reason.as_str()), (1, why));
        }
    }
}
