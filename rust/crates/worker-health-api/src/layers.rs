//! Pure projection of public layer facts. No clock or host lookups.
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

pub(crate) fn decoded(value: &Value) -> Value {
    match value.as_str() {
        Some(text) => serde_json::from_str(text).unwrap_or_default(),
        None => value.clone(),
    }
}

fn has_feature(info: &Value, name: &str) -> bool {
    rows(&info["features"]).iter().any(|f| f == name)
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

fn by_name(runtime: &str) -> &'static str {
    if runtime.starts_with("runsc") {
        "gvisor"
    } else {
        "runc"
    }
}

pub fn kind(runtime: &Value, report: &Value) -> Option<&'static str> {
    let name = nonempty(runtime)?;
    Some(
        match rows(&report["runtimes"]).iter().find(|f| f["name"] == name) {
            Some(fact) if fact["gvisor"] == true => "gvisor",
            Some(_) => "runc",
            None => by_name(name),
        },
    )
}

pub fn gvisor_ready(report: &Value, needs_raw: bool) -> bool {
    let allowed = report["proxy_runtimes"].as_array();
    rows(&report["runtimes"]).iter().any(|f| {
        f["gvisor"] == true
            && f["hostnet"] == true
            && (!needs_raw || f["net_raw"] == true)
            && allowed.is_none_or(|names| names.contains(&f["name"]))
    })
}

pub fn gvisor_state(info: &Value) -> (&'static str, &'static str) {
    let os = info["os"].as_str().unwrap_or_default().to_ascii_lowercase();
    let report = &info["layers"];
    if os.contains("unraid") {
        (
            "unsupported",
            "Unraid cannot run gVisor: it boots from a RAM filesystem that gVisor cannot leave. Run the earners in a VM instead.",
        )
    } else if !os.is_empty() && !os.starts_with("linux") {
        ("unsupported", "gVisor runs on Linux hosts only.")
    } else if !report.is_object() || !has_feature(info, "runtime_choice") {
        (
            "unknown",
            "This worker is older than security layers. Update it to choose a runtime here.",
        )
    } else if report["runtimes"].is_null() {
        (
            "unknown",
            "The worker could not ask Docker which runtimes it has.",
        )
    } else if gvisor_ready(report, false) {
        ("installed", "")
    } else {
        ("missing", "gVisor is not installed on this host.")
    }
}

pub fn fence(container: &Value, info: &Value) -> Option<bool> {
    let network = container["network"].as_str()?;
    let isolation = &info["isolation"];
    let mode = isolation["mode"].as_str()?;
    if network != "cashpilot-isolated" {
        return Some(mode == "operator" && isolation["network"] == network);
    }
    if mode != "on" {
        return Some(false);
    }
    match isolation["fence"]["state"].as_str() {
        None | Some("n/a") => None,
        Some(state) => Some(state == "applied"),
    }
}

pub fn secure_vm(info: &Value, now: f64) -> Value {
    let vm = &info["secure_vm"];
    if !has_feature(info, "secure_vm") || !vm.is_object() {
        return Value::Null;
    }
    let fence = &vm["fence"];
    let age = fence["checked_at"].as_f64().map(|t| now - t);
    let state = match (fence["state"].as_str(), age) {
        (Some("failed"), _) => "failed",
        (Some("ok"), Some(age)) if (0.0..=600.0).contains(&age) => "ok",
        (Some("ok"), Some(age)) if age > 600.0 => "stale",
        _ => "unknown",
    };
    let reason: String = fence["reason"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    json!({"host":vm["host"].as_str().unwrap_or_default(),"state":state,"reason":reason})
}

#[derive(Clone, Default)]
pub struct Choices {
    pub default: Option<String>,
    pub earners: HashMap<String, Option<String>>,
}

fn stored(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| matches!(*s, "runc" | "gvisor"))
        .map(str::to_owned)
}

pub struct Worker<'a> {
    row: &'a Value,
    input: &'a Value,
    info: Value,
    containers: Value,
}

impl<'a> Worker<'a> {
    pub fn new(row: &'a Value, input: &'a Value) -> Self {
        Self {
            row,
            input,
            info: decoded(&row["system_info"]),
            containers: decoded(&row["containers"]),
        }
    }

    pub fn eligible(&self) -> bool {
        !matches!(
            self.info["device_type"].as_str(),
            Some("desktop" | "android")
        ) && !self.info["os"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("android")
    }

    pub fn key(&self) -> String {
        let id = nonempty(&self.row["client_id"])
            .map(str::to_owned)
            .unwrap_or_else(|| match self.row["id"].as_i64() {
                Some(id) if id != 0 => id.to_string(),
                _ => String::new(),
            });
        format!("worker_{id}_runtime_choice")
    }

    pub fn seed(&self) -> Choices {
        let data = decoded(&self.input["config"][self.key()]);
        let mut choices = Choices {
            default: stored(&data["default"]),
            ..Choices::default()
        };
        if let Some(earners) = data["earners"].as_object() {
            for (slug, value) in earners {
                let choice = stored(value);
                if choice.is_some() || value.is_null() {
                    choices.earners.insert(slug.clone(), choice);
                }
            }
        }
        choices
    }

    fn earners(&self) -> impl Iterator<Item = (&str, &Value)> {
        let mut seen = HashSet::new();
        rows(&self.containers).iter().filter_map(move |c| {
            let slug = nonempty(&c["slug"])?;
            (c["deployed_by"] != "external" && seen.insert(slug)).then_some((slug, c))
        })
    }

    pub fn save(&self, choices: &mut Choices, slug: Option<&str>, choice: Option<&str>) {
        if let Some(slug) = slug {
            choices
                .earners
                .insert(slug.to_owned(), choice.map(str::to_owned));
        } else {
            // Freeze the existing inventory on its observed runtime, including
            // unknown and explicit resets, before changing the new-earner default.
            for (slug, c) in self.earners() {
                choices.earners.entry(slug.to_owned()).or_insert_with(|| {
                    kind(&c["runtime"], &self.info["layers"]).map(str::to_owned)
                });
            }
            choices.default = choice.map(str::to_owned);
        }
    }

    pub fn known_service(&self, slug: &str) -> bool {
        self.input["catalog"][slug].is_object()
            || (slug.starts_with("custom-")
                && rows(&self.input["custom_services"])
                    .iter()
                    .any(|s| s == slug))
    }

    fn name<'b>(&'b self, slug: &'b str) -> &'b str {
        nonempty(&self.input["catalog"][slug]["name"]).unwrap_or(slug)
    }

    pub fn locked(&self, slug: &str, choice: &str) -> Option<String> {
        let docker = &self.input["catalog"][slug]["docker"];
        let report = &self.info["layers"];
        if let Some(required) = docker["runtime"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && by_name(required) != choice
        {
            let reason = docker["runtime_reason"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("its catalog entry says so.");
            return Some(format!(
                "{} must run under {required}: {reason}",
                self.name(slug)
            ));
        }
        if matches!(
            nonempty(&docker["network_mode"]),
            None | Some("bridge" | "default")
        ) {
            let pins = &report["pins"];
            if let Some(runtime) = pins["overrides"][slug].as_str() {
                return Some(format!(
                    "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES on this worker sets {slug}={runtime}. The variable wins over this page."
                ));
            }
            if let Some(runtime) = nonempty(&pins["default"]) {
                return Some(format!(
                    "CASHPILOT_CONTAINER_RUNTIME on this worker is {runtime}. The variable wins over this page."
                ));
            }
        }
        let (state, why) = gvisor_state(&self.info);
        if matches!(state, "unknown" | "unsupported") {
            return Some(why.to_owned());
        }
        if choice == "gvisor" {
            if state != "installed" {
                return Some("Install gVisor on this host first.".to_owned());
            }
            if !slug.is_empty()
                && rows(&docker["cap_add"])
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|cap| {
                        cap.eq_ignore_ascii_case("NET_RAW")
                            || cap.eq_ignore_ascii_case("CAP_NET_RAW")
                    })
                && !gvisor_ready(report, true)
            {
                return Some(format!(
                    "{} needs raw sockets, and this worker has no gVisor runtime registered with --net-raw. The install command registers one.",
                    self.name(slug)
                ));
            }
        }
        None
    }

    pub fn view(&self, choices: &Choices) -> Value {
        let report = &self.info["layers"];
        let vm = secure_vm(&self.info, self.input["now"].as_f64().unwrap_or_default());
        let vm_ok = match vm["state"].as_str() {
            Some("ok") => Some(true),
            Some("failed") => Some(false),
            _ => None,
        };
        let mut earners = Vec::new();
        for (slug, c) in self.earners() {
            let runtime = kind(&c["runtime"], report);
            let choice = choices.earners.get(slug).and_then(Option::as_deref);
            let other = if choice.or(runtime) == Some("gvisor") {
                "runc"
            } else {
                "gvisor"
            };
            earners.push(json!({
                "slug":slug, "service":self.name(slug), "status":c["status"].as_str(),
                "runtime":runtime, "runtime_name":c["runtime"].as_str(),
                "fence":fence(c, &self.info), "vm":vm_ok, "choice":choice,
                "locked":self.locked(slug,other)
            }));
        }
        let (state, why) = gvisor_state(&self.info);
        let mut locks = json!({});
        for choice in ["runc", "gvisor"] {
            locks[choice] = if choices.default.as_deref() == Some(choice) {
                Value::Null
            } else {
                json!(self.locked("", choice))
            };
        }
        json!({
            "known":report.is_object(), "gvisor":{"state":state,"why":why},
            "check":check_view(&report["gvisor_check"]), "can_check":has_feature(&self.info,"gvisor_check"),
            "kvm":report["kvm"].as_bool(), "secure_vm":vm, "pins":pin_view(&report["pins"]),
            "default":choices.default, "default_locks":locks, "earners":earners
        })
    }
}

// Keep only fields belonging to the public heartbeat projections.
fn pin_view(pins: &Value) -> Value {
    if !pins.is_object() {
        return Value::Null;
    }
    let mut out = json!({});
    if pins.get("default").is_some() {
        out["default"] = json!(pins["default"].as_str());
    }
    if let Some(map) = pins["overrides"].as_object() {
        let mut overrides = json!({});
        for (slug, runtime) in map {
            if runtime.is_string() {
                overrides[slug] = runtime.clone();
            }
        }
        out["overrides"] = overrides;
    }
    out
}

/// A full container ID as Docker writes it: 64 lowercase hex characters.
fn is_container_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn check_view(check: &Value) -> Value {
    if !check.is_object() {
        return Value::Null;
    }
    let mut out = json!({});
    for key in ["state", "message", "checked_at", "network"] {
        if check[key].is_string() {
            out[key] = check[key].clone();
        }
    }
    if let Some(runtimes) = check["runtimes"].as_array() {
        let mut results = Vec::new();
        for row in runtimes.iter().filter(|r| r.is_object()) {
            let mut result = json!({});
            for key in ["name", "kernel", "dns", "kernel_why", "dns_why", "error"] {
                if row[key].is_string() || row[key].is_boolean() {
                    result[key] = row[key].clone();
                }
            }
            results.push(result);
        }
        out["runtimes"] = Value::Array(results);
    }
    if let Some(leftovers) = check["removable_leftovers"].as_array() {
        let probes: Vec<Value> = leftovers
            .iter()
            .filter(|p| p["name"].is_string() && p["id"].as_str().is_some_and(is_container_id))
            .map(|p| json!({"name": p["name"], "id": p["id"]}))
            .collect();
        if !probes.is_empty() {
            out["removable_leftovers"] = Value::Array(probes);
        }
    }
    out
}
