use super::{Catalog, Messages, integer, list, name, present, slug_of, text, worker};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

const FINE: &str = "looks_fine";
const CHECK: &str = "check_these";
const LESS: &str = "reduced_earnings";
const NONE: &str = "will_earn_nothing";
#[derive(Default)]
struct Findings(Vec<Value>);
impl Findings {
    fn add(&mut self, verdict: &str, message: String) {
        self.0.push(json!({"verdict":verdict,"message":message}));
    }
    fn worst(&self) -> &'static str {
        [NONE, LESS, CHECK]
            .into_iter()
            .find(|&v| self.0.iter().any(|f| f["verdict"] == v))
            .unwrap_or(FINE)
    }
}

fn containers(w: &Value) -> impl Iterator<Item = &str> {
    list(&w["containers"])
        .iter()
        .filter(|c| text(&c["status"]).eq_ignore_ascii_case("running"))
        .map(slug_of)
}
fn running(w: &Value) -> impl Iterator<Item = &str> {
    containers(w)
        .chain(
            list(&w["apps"])
                .iter()
                .filter(|a| a["running"] == true)
                .map(slug_of),
        )
        .filter(|s| !s.is_empty())
}

// Synthetic, already normalized public exits use the fleet-summary fixture convention.
fn exit_label(w: &Value) -> Option<&str> {
    let key = text(&w["system_info"]["egress_ip"]);
    let label = key.strip_prefix("exit-")?;
    (!label.is_empty()
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    .then_some(key)
}

/// The public exit a worker reports, as a fleet peer comparison key.
pub type Egress<'e> = &'e dyn Fn(&Value) -> Option<String>;

#[allow(clippy::too_many_arguments)]
fn fleet(
    s: &Value,
    f: &Value,
    w: &Value,
    planned: &str,
    replacing: bool,
    m: &Messages<'_>,
    egress: Egress<'_>,
    out: &mut Findings,
) {
    let slug = text(&s["slug"]);
    let req = &s["requirements"];
    let planned: HashSet<_> = planned
        .split(',')
        .map(str::trim)
        .filter(|p| p.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|p| p.parse::<i64>().ok())
        .collect();
    let exit = egress(w);
    let mut names = BTreeSet::new();
    let mut peers = 0;
    let mut total = 1;
    let mut online = false;
    for other in list(&f["workers"])
        .iter()
        .filter(|o| o["status"] == "online")
    {
        online = true;
        let target = other["id"] == w["id"];
        if target && replacing {
            continue;
        }
        if running(other).any(|x| x == slug)
            || (!target && other["id"].as_i64().is_some_and(|id| planned.contains(&id)))
        {
            total += 1;
            if !target && exit.is_some() && exit == egress(other) {
                peers += 1;
                names.insert(
                    ["name", "client_id"]
                        .iter()
                        .find_map(|&k| other[k].as_str().filter(|s| !s.is_empty()))
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("machine {}", other["id"])),
                );
            }
        }
    }
    if peers > 0 {
        let instances = peers + 1 + i64::from(!replacing && running(w).any(|x| x == slug));
        let limit = integer(&req["devices_per_ip"]).filter(|n| *n >= 0);
        let (v, key) = match limit {
            Some(1) => (NONE, "preflight.already_running_which_leaves_internet"),
            None => (CHECK, "preflight.already_running_behind_same_public"),
            Some(0) => (LESS, "preflight.already_running_behind_same_public_2"),
            Some(n) => (
                if instances > n { NONE } else { LESS },
                "preflight.already_running_behind_same_public_3",
            ),
        };
        out.add(v,m.t(key,&json!({"name":name(s),"where":names.into_iter().collect::<Vec<_>>().join(", "),"shared_ip":exit,"limit":limit,"instances":instances})));
    }
    if online && let Some(limit) = integer(&req["devices_per_account"]).filter(|n| *n > 0) {
        let params = json!({"name":name(s),"limit":limit,"total":total});
        if total > limit {
            out.add(NONE, m.t("preflight.account_limit_exceeded", &params))
        } else if total == limit || limit >= 5 && total >= limit - 1 {
            out.add(CHECK, m.t("preflight.account_limit_approaching", &params))
        }
    }
}

fn arch_label(family: &str) -> &'static str {
    match family {
        "amd64" => "x86-64",
        "arm64" => "64-bit ARM",
        _ => "32-bit ARM",
    }
}
fn cpu(d: &Value, machine: &str) -> Option<(&'static str, bool, String)> {
    let machine = machine.trim().to_ascii_lowercase();
    let family = match machine.as_str() {
        "amd64" | "x86_64" => "amd64",
        "aarch64" | "arm64" | "arm64-v8a" | "armv8l" => "arm64",
        "armv7l" | "armv6l" | "armhf" | "armeabi-v7a" | "arm" => "arm",
        _ => return None,
    };
    let mut builds = BTreeSet::new();
    let mut supported = false;
    for p in list(&d["platforms"]) {
        let p = text(p).trim().to_ascii_lowercase();
        let mut parts = p.split('/');
        if parts.next() != Some("linux") {
            continue;
        }
        match parts.next() {
            Some(kind @ ("arm64" | "amd64")) => {
                supported |= family == kind;
                builds.insert(arch_label(kind).to_owned());
            }
            Some("arm") => {
                let variant = parts
                    .next()
                    .unwrap_or_default()
                    .trim_start_matches('v')
                    .parse::<u32>()
                    .unwrap_or(7);
                builds.insert(format!("32-bit ARM v{variant}"));
                supported |= family == "arm" && variant <= if machine == "armv6l" { 6 } else { 7 };
            }
            _ => {}
        }
    }
    for kind in ["amd64", "arm64", "arm"] {
        if d["image_by_arch"].get(kind).is_some() {
            supported |= kind == family;
            builds.insert(arch_label(kind).to_owned());
        }
    }
    (!builds.is_empty()).then(|| {
        (
            arch_label(family),
            supported,
            builds.into_iter().collect::<Vec<_>>().join(", "),
        )
    })
}

const VENDORS: [(&str, &str); 3] = [("nvidia", "NVIDIA"), ("amd", "AMD"), ("intel", "Intel")];
fn gpu_problem(grant: &Value, vendors: &Value) -> Option<String> {
    let vendor = text(&grant["vendor"]);
    let (_, label) = VENDORS.into_iter().find(|(k, _)| *k == vendor)?;
    let Some(found) = vendors.get(vendor) else {
        let seen = VENDORS
            .iter()
            .filter_map(|&(k, n)| vendors.get(k).map(|_| n))
            .collect::<Vec<_>>()
            .join(", ");
        let seen = if seen.is_empty() { "no GPU" } else { &seen };
        return Some(format!(
            "This machine has no {label} GPU CashPilotClub can pass in (it sees: {seen})."
        ));
    };
    if vendor != "nvidia"
        && !(128..=135).any(|i| {
            list(&found["render_nodes"])
                .iter()
                .any(|n| text(n) == format!("/dev/dri/renderD{i}"))
        })
    {
        return Some(format!(
            "This machine's {label} GPU has no render node CashPilotClub can pass in (/dev/dri/renderD128 to renderD135): its driver is not loaded, or the machine has more GPUs than CashPilotClub passes in."
        ));
    }
    if grant["rocm"] == true && !present(&found["kfd"]) {
        return Some(format!(
            "This machine's {label} GPU has no /dev/kfd: the ROCm driver (amdgpu with KFD) is not loaded."
        ));
    }
    None
}
fn gpu(s: &Value, w: &Value, catalog: &Catalog, m: &Messages<'_>, out: &mut Findings) -> bool {
    let grant = &s["docker"]["gpu"];
    let vendor = text(&grant["vendor"]);
    if vendor.is_empty() {
        if present(&s["requirements"]["gpu"]) {
            out.add(CHECK, m.t("preflight.gpu_check_yourself", &Value::Null))
        }
        return false;
    }
    let report = &w["system_info"]["gpu"];
    let vendors = &report["vendors"];
    let valid = vendors.as_object().is_some_and(|obj| {
        obj.values()
            .all(|v| v.is_object() && v.get("render_nodes").is_none_or(Value::is_array))
    });
    let problem = if valid && report["available"].is_boolean() {
        gpu_problem(grant, vendors)
    } else {
        None
    };
    if let Some(reason) = &problem {
        out.add(
            NONE,
            m.t(
                "preflight.worker_refuses_deploy",
                &json!({"problem":reason}),
            ),
        )
    } else if !valid || vendors.get(vendor).is_none() {
        out.add(CHECK, m.t("preflight.gpu_check_yourself", &Value::Null))
    } else if vendor == "nvidia" && report["nvidia_toolkit"] != true {
        out.add(CHECK,m.t("preflight.machine_has_nvidia_gpu_reaches",&json!({"name":name(s),"toolkit_url":"https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html"})))
    }
    let mut sharing: Vec<_> = running(w)
        .collect::<HashSet<_>>()
        .into_iter()
        .filter(|&slug| s["slug"] != slug)
        .filter_map(|slug| catalog.get(slug))
        .map(|svc| svc.data())
        .filter(|other| other["docker"]["gpu"]["vendor"] == vendor)
        .map(name)
        .collect();
    sharing.sort_unstable();
    if !sharing.is_empty() {
        out.add(
            LESS,
            m.t(
                "preflight.shares_gpu_already_running_machine",
                &json!({"name":name(s),"sharing":sharing.join(", ")}),
            ),
        )
    }
    problem.is_some()
}

/// Advisory only. The effective count is the requested count or the recorded count.
pub fn assess(
    s: &Value,
    catalog: &Catalog,
    m: &Messages<'_>,
    f: &Value,
    id: Option<i64>,
    planned: &str,
    instances: Option<i64>,
) -> Value {
    assess_with(s, catalog, m, f, id, planned, instances, &|w| {
        exit_label(w).map(str::to_owned)
    })
}

/// [`assess`] with the caller's own reading of a worker's public exit (the
/// live server passes `egress.egress_of`; the fixture routes use `exit-` labels).
#[allow(clippy::too_many_arguments)]
pub fn assess_with(
    s: &Value,
    catalog: &Catalog,
    m: &Messages<'_>,
    f: &Value,
    id: Option<i64>,
    planned: &str,
    instances: Option<i64>,
    egress: Egress<'_>,
) -> Value {
    let slug = text(&s["slug"]);
    let w = id.map(|i| worker(f, i)).unwrap_or(&Value::Null);
    let info = &w["system_info"];
    let req = &s["requirements"];
    let d = &s["docker"];
    let args = json!({"name":name(s),"min_storage":req["min_storage"],"min_bandwidth":req["min_bandwidth"]});
    let mut out = Findings::default();
    let here = containers(w).filter(|&x| x == slug).count() as i64;
    let replacing = here > 0 && instances.unwrap_or(1) <= here;
    let deployed = if id.is_some() {
        running(w).any(|x| x == slug)
    } else {
        list(&f["deployments"]).iter().any(|d| d["slug"] == slug)
    };
    if deployed && !replacing {
        let (v, key) = if req["devices_per_ip"] == 1 {
            (NONE, "preflight.already_running_machine_allows_only")
        } else if present(&s["mining"]) {
            (
                LESS,
                if req["gpu"] == true {
                    "preflight.already_running_gpu"
                } else {
                    "preflight.already_running_cpu"
                },
            )
        } else {
            (LESS, "preflight.already_running_machine_second_instance")
        };
        out.add(v, m.t(key, &args));
    }
    let prohibited = present(&req["container_prohibited"]);
    if prohibited {
        out.add(
            NONE,
            m.t("preflight.provider_forbids_running_software_docker", &args),
        )
    }
    let refused = gpu(s, w, catalog, m, &mut out);
    if present(&req["min_storage"]) {
        out.add(CHECK, m.t("preflight.needs_least_disk_you_can", &args))
    }
    let network = text(&info["egress_network_type"])
        .trim()
        .to_ascii_lowercase();
    if present(&req["residential_ip"]) && !present(&req["vps_ip"]) {
        if network == "hosting" {
            out.add(
                NONE,
                m.t("preflight.machine_identifies_itself_hosted_vps", &args),
            )
        } else {
            out.add(
                CHECK,
                m.t("preflight.needs_residential_ip_vps_datacentre", &args),
            )
        }
    }
    if network == "hosting" && present(&req["hosting_note"]) {
        out.0
            .push(json!({"verdict":CHECK,"message":req["hosting_note"],"kind":"hosting_note"}))
    }
    if present(&req["min_bandwidth"]) {
        out.add(CHECK, m.t("preflight.wants_least_below_still_runs", &args))
    }
    if present(&req["note"]) {
        out.add(CHECK, text(&req["note"]).to_owned())
    }
    let mut unchecked = vec!["connection speed", "available disk"];
    if !matches!(network.as_str(), "hosting" | "residential") {
        unchecked.insert(0, "egress IP type")
    }
    if present(&d["image"]) {
        match cpu(d, text(&info["arch"])) {
            None => unchecked.push("whether the image has a build for this CPU"),
            Some((fam, false, have)) => out.add(
                NONE,
                m.t(
                    "preflight.machine_publishes_no_build_only",
                    &json!({"name":name(s),"fam":fam,"machine":info["arch"],"have":have}),
                ),
            ),
            _ => {}
        }
    }
    if id.is_some() {
        fleet(s, f, w, planned, replacing, m, egress, &mut out)
    }
    let verdict = out.worst();
    let summary = if refused {
        "The worker will refuse this deploy because it cannot provide the required GPU.".into()
    } else {
        m.t(
            match verdict {
                _ if prohibited => "preflight.forbids_being_run_way_risk",
                NONE => "preflight.will_most_likely_earn_nothing",
                LESS => "preflight.will_probably_earn_less_here",
                CHECK => "preflight.should_work_provided_points_below",
                _ => "preflight.nothing_stands_out_should_work",
            },
            &args,
        )
    };
    json!({"slug":slug,"verdict":verdict,"summary":summary,"findings":out.0,"not_checked":unchecked,"worker_arch":info["arch"],"blocking":false})
}
