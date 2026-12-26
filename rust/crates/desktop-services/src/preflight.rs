//! Pre-deploy preflight assessment (S03).
//!
//! Mirrors Go `internal/preflight/preflight.go`:
//! - Informed consent, not a nanny: findings never block; only `runtime_gap` sets `blocking: true`.
//! - Never implies a check that was not run: speed, disk, unsettled connection, unknown arch, and
//!   shared-line fleet assumptions are listed in `notChecked`.
//! - Counts fleet machines separately from deduplicated display names so two machines sharing a
//!   hostname never under-warn on `devices_per_ip`.

use crate::catalog_ops::ServiceRecord;
use cashpilot_desktop_app::i18n::say;
use cashpilot_docker_engine::normalize_arch_family;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const VERDICT_EARNS_NOTHING: &str = "will_earn_nothing";
pub const VERDICT_REDUCED: &str = "reduced_earnings";
pub const VERDICT_CHECK_YOURSELF: &str = "check_these";
pub const VERDICT_LOOKS_FINE: &str = "looks_fine";

fn severity(verdict: &str) -> u8 {
    match verdict {
        VERDICT_EARNS_NOTHING => 3,
        VERDICT_REDUCED => 2,
        VERDICT_CHECK_YOURSELF => 1,
        _ => 0,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightFinding {
    pub verdict: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetPeer {
    pub name: String,
    pub services: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineScore {
    pub ip: String,
    pub verdict: String,
    pub ip_type: String,
    pub reasons: Vec<String>,
}

impl LineScore {
    pub fn is_scored(&self) -> bool {
        !matches!(self.verdict.as_str(), "" | "unknown")
    }
}

#[derive(Debug, Clone)]
pub struct PreflightInput {
    pub service: ServiceRecord,
    pub fleet: Vec<FleetPeer>,
    pub daemon_arch: String,
    pub runtime_gap: String,
    pub line: Option<LineScore>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightReport {
    pub slug: String,
    pub name: String,
    pub verdict: String,
    pub summary: String,
    pub findings: Vec<PreflightFinding>,
    pub not_checked: Vec<String>,
    pub machine_arch: String,
    pub blocking: bool,
}

/// Assess what will realistically happen when deploying `input.service` on this machine.
pub fn assess(input: PreflightInput) -> PreflightReport {
    let svc = &input.service;
    let reqs = &svc.raw["requirements"];
    let name = if !svc.name.trim().is_empty() {
        svc.name.trim().to_owned()
    } else if !svc.slug.trim().is_empty() {
        svc.slug.trim().to_owned()
    } else {
        say("go.preflight.thisService", &[])
    };

    let mut findings = Vec::new();
    let container_prohibited = reqs["container_prohibited"].as_bool().unwrap_or(false);
    if container_prohibited {
        findings.push(PreflightFinding {
            verdict: VERDICT_EARNS_NOTHING.to_owned(),
            message: say("go.preflight.prohibited", &[]),
        });
    }

    if reqs["gpu"].as_bool().unwrap_or(false) {
        let key = if svc.docker.gpu.is_some() {
            "go.preflight.gpuPassed"
        } else {
            "go.preflight.gpu"
        };
        findings.push(PreflightFinding {
            verdict: VERDICT_CHECK_YOURSELF.to_owned(),
            message: say(key, &[]),
        });
    }

    if let Some(storage) = reqs["min_storage"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        findings.push(PreflightFinding {
            verdict: VERDICT_CHECK_YOURSELF.to_owned(),
            message: say("go.preflight.storage", &[("storage", storage)]),
        });
    }

    let line_settled = line_settles_connection(input.line.as_ref());
    let residential = reqs["residential_ip"].as_bool().unwrap_or(false);
    let vps_ip = reqs["vps_ip"].as_bool().unwrap_or(false);
    if residential && !vps_ip {
        findings.push(residential_finding(input.line.as_ref()));
    }

    if let Some(bw) = reqs["min_bandwidth"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        findings.push(PreflightFinding {
            verdict: VERDICT_CHECK_YOURSELF.to_owned(),
            message: say("go.preflight.bandwidth", &[("bandwidth", bw)]),
        });
    }

    if let Some(note) = reqs["note"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        findings.push(PreflightFinding {
            verdict: VERDICT_CHECK_YOURSELF.to_owned(),
            message: note.to_owned(),
        });
    }

    // Architecture check against catalog platforms & image_by_arch.
    let mut arch_checked = false;
    if !svc.docker.image.trim().is_empty() {
        let family = normalize_arch_family(&input.daemon_arch);
        let platforms: Vec<(&str, &str)> = svc.raw["docker"]["platforms"]
            .as_array()
            .into_iter()
            .flatten()
            // An OCI platform is `os/arch[/variant]` (`linux/arm/v7`): its architecture is
            // the second part. A bare name is the architecture.
            .filter_map(|v| v.as_str())
            .map(|s| {
                let mut parts = s.split('/').skip(1);
                let arch = normalize_arch_family(parts.next().unwrap_or(s));
                (arch, parts.next().unwrap_or_default())
            })
            .filter(|(arch, _)| !arch.is_empty())
            .collect();
        if !family.is_empty() && (!platforms.is_empty() || !svc.docker.image_by_arch.is_empty()) {
            arch_checked = true;
            let supported = platforms.iter().any(|(arch, _)| *arch == family)
                || svc.docker.image_by_arch.contains_key(family);
            if !supported {
                findings.push(PreflightFinding {
                    verdict: VERDICT_EARNS_NOTHING.to_owned(),
                    message: say(
                        "go.preflight.arch.noBuild",
                        &[
                            ("family", &arch_label(family)),
                            ("arch", input.daemon_arch.trim()),
                            ("name", &name),
                            ("builds", &builds(&platforms, &svc.docker.image_by_arch)),
                        ],
                    ),
                });
            }
        }
    }

    // Fleet peer check: separate deduplicated display names from raw machine count.
    let (peer_names, peer_count) = peers_running(&input.fleet, &svc.slug);
    let devices_per_ip = reqs["devices_per_ip"].as_i64();
    let (fleet_findings, shared_line_loss) =
        fleet_findings(&name, devices_per_ip, &peer_names, peer_count);
    findings.extend(fleet_findings);

    // Worst verdict first, stable order within each severity.
    findings.sort_by_key(|a| std::cmp::Reverse(severity(&a.verdict)));

    let mut verdict = VERDICT_LOOKS_FINE.to_owned();
    for f in &findings {
        if severity(&f.verdict) > severity(&verdict) {
            verdict = f.verdict.clone();
        }
    }

    let mut not_checked = Vec::new();
    if !line_settled {
        not_checked.push(say("go.preflight.notChecked.connection", &[]));
    }
    not_checked.push(say("go.preflight.notChecked.speed", &[]));
    not_checked.push(say("go.preflight.notChecked.disk", &[]));
    if !svc.docker.image.trim().is_empty() && !arch_checked {
        not_checked.push(say("go.preflight.notChecked.arch", &[]));
    }
    if !peer_names.is_empty() {
        not_checked.push(say("go.preflight.notChecked.sharedLine", &[]));
    }

    let mut report = PreflightReport {
        slug: svc.slug.clone(),
        name: name.clone(),
        summary: build_summary(&verdict, &name, container_prohibited, shared_line_loss),
        verdict,
        findings,
        not_checked,
        machine_arch: input.daemon_arch.trim().to_owned(),
        blocking: false,
    };

    let gap = input.runtime_gap.trim();
    if !gap.is_empty() {
        report.verdict = VERDICT_EARNS_NOTHING.to_owned();
        report.summary = gap.to_owned();
        report.blocking = true;
    }

    report
}

fn line_settles_connection(line: Option<&LineScore>) -> bool {
    let Some(line) = line else {
        return false;
    };
    if !line.is_scored() || line.ip_type.is_empty() || line.ip_type == "unknown" {
        return false;
    }
    line.verdict == "poor" || line.verdict == "good"
}

fn residential_finding(line: Option<&LineScore>) -> PreflightFinding {
    let Some(line) = line.filter(|l| l.is_scored()) else {
        return PreflightFinding {
            verdict: VERDICT_CHECK_YOURSELF.to_owned(),
            message: say("go.preflight.residential", &[]),
        };
    };
    let (verdict, key) = match line.verdict.as_str() {
        "poor" => (VERDICT_REDUCED, "go.preflight.residentialPoor"),
        "good" => (VERDICT_CHECK_YOURSELF, "go.preflight.residentialGood"),
        _ => (VERDICT_CHECK_YOURSELF, "go.preflight.residentialFair"),
    };
    let reasons: Vec<_> = line.reasons.iter().filter_map(|r| reason_text(r)).collect();
    PreflightFinding {
        verdict: verdict.to_owned(),
        message: say(key, &[("ip", &line.ip), ("reasons", &reasons.join("; "))]),
    }
}

/// A reason of the IP checks in the words of the user, with the keys that the window uses too
/// (`render/ipquality.ts`). A code that this build does not know is left out.
fn reason_text(code: &str) -> Option<String> {
    let key = match code {
        "tor_exit" => "ipq.reason.torExit",
        "vpn" => "ipq.reason.vpn",
        "hosting_list" => "ipq.reason.hostingList",
        "worker_says_hosting" => "ipq.reason.saysHosting",
        "worker_says_residential" => "ipq.reason.saysResidential",
        "hosting_guess" => "ipq.reason.hostingGuess",
        "residential_asn" => "ipq.reason.residentialAsn",
        "drop_listed" => "ipq.reason.dropListed",
        "ipsum_listed" => "ipq.reason.ipsumListed",
        "no_data" => "ipq.reason.noData",
        _ => return None,
    };
    Some(say(key, &[]))
}

fn arch_label(family: &str) -> String {
    match family {
        "arm64" => say("go.preflight.arch.arm64", &[]),
        "arm" => say("go.preflight.arch.arm", &[]),
        "amd64" => "x86-64".to_owned(),
        _ => say("go.preflight.arch.unknown", &[]),
    }
}

/// The builds of an entry: "32-bit ARM v7, x86-64". 32-bit ARM without a variant is v7 for Docker.
fn builds(platforms: &[(&str, &str)], own_images: &BTreeMap<String, String>) -> String {
    let listed = platforms.iter().map(|&(arch, variant)| match arch {
        "arm" if variant.is_empty() => format!("{} v7", arch_label(arch)),
        "arm" => format!("{} {variant}", arch_label(arch)),
        _ => arch_label(arch),
    });
    let own = own_images.keys().map(|arch| normalize_arch_family(arch));
    let own = own.filter(|arch| !arch.is_empty()).map(arch_label);
    let all: BTreeSet<String> = listed.chain(own).collect();
    all.into_iter().collect::<Vec<_>>().join(", ")
}

fn peers_running(fleet: &[FleetPeer], slug: &str) -> (Vec<String>, usize) {
    let slug = slug.trim();
    if slug.is_empty() {
        return (Vec::new(), 0);
    }
    let mut names = BTreeSet::new();
    let mut count = 0usize;
    for device in fleet {
        if device.services.iter().any(|s| s.trim() == slug) {
            count += 1;
            let label = device.name.trim();
            names.insert(if label.is_empty() {
                say("go.preflight.unnamedMachine", &[])
            } else {
                label.to_owned()
            });
        }
    }
    (names.into_iter().collect(), count)
}

fn fleet_findings(
    name: &str,
    devices_per_ip: Option<i64>,
    peers: &[String],
    peer_count: usize,
) -> (Vec<PreflightFinding>, bool) {
    if peers.is_empty() {
        return (Vec::new(), false);
    }
    let where_list = peers.join(", ");
    let about = |key: &str| PreflightFinding {
        verdict: VERDICT_CHECK_YOURSELF.to_owned(),
        message: say(key, &[("name", name), ("machines", &where_list)]),
    };
    match devices_per_ip {
        None => (vec![about("go.preflight.fleet.undocumented")], false),
        Some(1) => (vec![about("go.preflight.fleet.onePerIP")], true),
        Some(0) => (vec![about("go.preflight.fleet.noLimit")], false),
        Some(limit) => {
            let instances = (peer_count + 1) as i64;
            if instances <= limit {
                (Vec::new(), false)
            } else {
                (
                    vec![PreflightFinding {
                        verdict: VERDICT_CHECK_YOURSELF.to_owned(),
                        message: say(
                            "go.preflight.fleet.overLimit",
                            &[
                                ("name", name),
                                ("machines", &where_list),
                                ("limit", &limit.to_string()),
                                ("n", &instances.to_string()),
                            ],
                        ),
                    }],
                    true,
                )
            }
        }
    }
}

fn build_summary(verdict: &str, name: &str, prohibited: bool, shared_line_loss: bool) -> String {
    let key = match verdict {
        _ if prohibited => "go.preflight.summary.prohibited",
        VERDICT_EARNS_NOTHING => "go.preflight.summary.nothing",
        VERDICT_REDUCED => "go.preflight.summary.reduced",
        VERDICT_CHECK_YOURSELF if shared_line_loss => "go.preflight.summary.sharedLine",
        VERDICT_CHECK_YOURSELF => "go.preflight.summary.check",
        _ => "go.preflight.summary.fine",
    };
    say(key, &[("name", name)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_docker_engine::CatalogDockerSpec;
    use serde_json::json;

    #[test]
    fn duplicate_fleet_hostnames_count_distinct_machines_against_devices_per_ip() {
        let svc = ServiceRecord {
            slug: "pawns".to_owned(),
            name: "Pawns.app".to_owned(),
            category: "bandwidth".to_owned(),
            status: "active".to_owned(),
            description: String::new(),
            short_description: String::new(),
            custom: false,
            docker: CatalogDockerSpec {
                image: "iproyal/pawns-cli:latest".to_owned(),
                ..CatalogDockerSpec::default()
            },
            raw: json!({
                "requirements": { "devices_per_ip": 2 }
            }),
        };
        // Two Raspberry Pis sharing the same hostname "raspberrypi": count is 2, +1 = 3 > limit 2
        let report = assess(PreflightInput {
            service: svc,
            fleet: vec![
                FleetPeer {
                    name: "raspberrypi".to_owned(),
                    services: vec!["pawns".to_owned()],
                },
                FleetPeer {
                    name: "raspberrypi".to_owned(),
                    services: vec!["pawns".to_owned()],
                },
            ],
            daemon_arch: "amd64".to_owned(),
            runtime_gap: String::new(),
            line: None,
        });
        assert!(!report.blocking);
        assert_eq!(report.verdict, VERDICT_CHECK_YOURSELF);
        assert_eq!(report.findings.len(), 1);
        assert!(report.findings[0].message.contains("number 3,"));
        assert!(report.findings[0].message.contains("raspberrypi"));
    }

    /// Catalog platforms are OCI `os/arch[/variant]` names: each counts by its
    /// architecture, so a listed build is found and a missing one is reported.
    #[test]
    fn oci_platforms_count_by_their_architecture() {
        let report_for = |daemon_arch: &str| {
            assess(PreflightInput {
                service: ServiceRecord {
                    slug: "onocoy".to_owned(),
                    name: "Onocoy".to_owned(),
                    category: "depin".to_owned(),
                    status: "active".to_owned(),
                    description: String::new(),
                    short_description: String::new(),
                    custom: false,
                    docker: CatalogDockerSpec {
                        image: "example/receiver:1".to_owned(),
                        ..CatalogDockerSpec::default()
                    },
                    raw: json!({ "docker": { "platforms": ["linux/amd64", "linux/arm/v7"] } }),
                },
                fleet: Vec::new(),
                daemon_arch: daemon_arch.to_owned(),
                runtime_gap: String::new(),
                line: None,
            })
        };
        let no_build = |r: &PreflightReport| {
            r.findings
                .iter()
                .any(|f| f.message.contains("publishes no build"))
        };
        assert!(!no_build(&report_for("x86_64")));
        assert!(!no_build(&report_for("armv7l")));
        assert!(no_build(&report_for("aarch64")));
    }

    #[test]
    fn runtime_gap_is_the_only_blocking_condition() {
        let svc = ServiceRecord {
            slug: "pawns".to_owned(),
            name: "Pawns.app".to_owned(),
            category: "bandwidth".to_owned(),
            status: "active".to_owned(),
            description: String::new(),
            short_description: String::new(),
            custom: false,
            docker: CatalogDockerSpec::default(),
            raw: json!({ "requirements": { "container_prohibited": true } }),
        };
        let non_blocking = assess(PreflightInput {
            service: svc.clone(),
            fleet: vec![],
            daemon_arch: String::new(),
            runtime_gap: String::new(),
            line: None,
        });
        assert_eq!(non_blocking.verdict, VERDICT_EARNS_NOTHING);
        assert!(!non_blocking.blocking);

        let blocking = assess(PreflightInput {
            service: svc,
            fleet: vec![],
            daemon_arch: String::new(),
            runtime_gap: "Docker Engine is not running.".to_owned(),
            line: None,
        });
        assert!(blocking.blocking);
        assert_eq!(blocking.summary, "Docker Engine is not running.");
    }
}
