//! Docker Compose export for Desktop services (B11).
//!
//! Mirrors Go `internal/compose/compose.go` (`9aeb83bc`):
//! - Refuses retired, `fence_gated`, `ui_port`/`udp_port_range`, and custom services (M12).
//! - Refuses host devices outside `is_allowed_device` (`/dev/net/tun`).
//! - Never writes literal secret values: secret env vars always emit `${KEY}` even if defaulted.
//! - Applies `{hostname}` substitution on non-secret defaults, `pids_limit: 512`, `init: true`,
//!   NVIDIA `count: 1` (or `all`), `mem_limit`, `command`, and `cashpilot.deployed-by: compose`.

use crate::catalog_ops::{ServiceRecord, is_custom_slug};
use cashpilot_docker_engine::{
    DEFAULT_PIDS_LIMIT, GpuGrant, LABEL_DEPLOYED_BY, LABEL_MANAGED, LABEL_SERVICE, LABEL_VERSION,
    brings_own_init, image_for_arch, is_allowed_device, normalize_arch_family,
};
use std::path::Path;

/// Return the host architecture family (`"amd64"`, `"arm64"`, or `"arm"`).
pub fn host_arch_family() -> &'static str {
    normalize_arch_family(std::env::consts::ARCH)
}

/// Options controlling Compose YAML generation.
#[derive(Debug, Clone)]
pub struct ComposeOptions {
    pub arch: String,
    pub hostname: String,
}

impl Default for ComposeOptions {
    fn default() -> Self {
        Self {
            arch: host_arch_family().to_owned(),
            hostname: cashpilot_desktop_app::device_hostname(),
        }
    }
}

/// Generate a `docker-compose.yml` document for `services` matching Go `compose.Generate`.
pub fn generate_compose<F>(
    services: &[ServiceRecord],
    opts: &ComposeOptions,
    mut gpu_devices: F,
) -> Result<String, String>
where
    F: FnMut(&GpuGrant) -> Result<Vec<String>, String>,
{
    if services.is_empty() {
        return Err("select at least one service to export".to_owned());
    }
    let arch = if opts.arch.trim().is_empty() {
        host_arch_family()
    } else {
        opts.arch.trim()
    };
    let hostname = opts.hostname.trim();

    let mut out = String::from("services:\n");
    let mut named_volumes = Vec::new();
    let mut seed_notes = Vec::new();

    for svc in services {
        // m-a: match Go catalog.go:1056 retired status set (dead | broken | dropped).
        if matches!(svc.status.as_str(), "dead" | "broken" | "dropped") {
            return Err(format!(
                "{} is {} and cannot be exported to Compose",
                svc.name, svc.status
            ));
        }
        if svc.docker.fence_gated {
            return Err(format!(
                "{} is fence-gated and cannot be exported to Compose (no LAN fence on default bridge)",
                svc.name
            ));
        }
        if svc.docker.ui_port.is_some() || svc.docker.udp_port_range.is_some() {
            return Err(format!(
                "{} publishes dynamic settings-driven ports and cannot be exported to Compose",
                svc.name
            ));
        }
        if svc.custom || is_custom_slug(&svc.slug) {
            return Err(format!(
                "{} is a custom service and cannot be exported to Compose",
                svc.name
            ));
        }

        let image = image_for_arch(&svc.docker, arch);
        if image.trim().is_empty() {
            return Err(format!("service {} has no container image", svc.slug));
        }

        // Validate declared devices against the runtime allowlist before emitting YAML.
        let mut devices = Vec::new();
        for raw_dev in &svc.docker.devices {
            let entry = raw_dev.trim();
            if entry.is_empty() {
                continue;
            }
            let host_dev = entry.split(':').next().unwrap_or("").trim();
            if !is_allowed_device(host_dev) {
                return Err(format!(
                    "{} declares disallowed host device {host_dev:?}",
                    svc.name
                ));
            }
            devices.push(entry.to_owned());
        }

        out.push_str(&format!("  cashpilot-{}:\n", svc.slug));
        out.push_str(&format!("    image: {}\n", yaml_quote(&image)));
        out.push_str(&format!(
            "    container_name: {}\n",
            yaml_quote(&format!("cashpilot-{}", svc.slug))
        ));
        out.push_str("    restart: unless-stopped\n");
        if !hostname.is_empty() {
            out.push_str(&format!(
                "    hostname: {}\n",
                yaml_quote(&format!("{hostname}-{}", svc.slug))
            ));
        }
        out.push_str("    security_opt:\n");
        out.push_str("      - no-new-privileges:true\n");
        out.push_str("    cap_drop:\n");
        out.push_str("      - ALL\n");
        if !svc.docker.cap_add.is_empty() {
            out.push_str("    cap_add:\n");
            for cap in &svc.docker.cap_add {
                out.push_str(&format!("      - {}\n", yaml_quote(cap)));
            }
        }
        out.push_str(&format!("    pids_limit: {DEFAULT_PIDS_LIMIT}\n"));
        // M12 / N4: omit init: true when catalog sets init: false (proxylite) or brings its own init.
        let cmd_tokens: Vec<String> = svc
            .docker
            .command
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if !svc.docker.disables_init()
            && !brings_own_init(&[], &[], &svc.docker.entrypoint, &cmd_tokens)
        {
            out.push_str("    init: true\n");
        }
        if svc.docker.stop_timeout > 0 {
            out.push_str(&format!(
                "    stop_grace_period: {}s\n",
                svc.docker.stop_timeout
            ));
        }
        if !svc.docker.entrypoint.is_empty() {
            out.push_str("    entrypoint:\n");
            for ep in &svc.docker.entrypoint {
                out.push_str(&format!("      - {}\n", yaml_quote(&ep.replace('$', "$$"))));
            }
        }
        if !svc.docker.mem_limit.is_empty() {
            out.push_str(&format!(
                "    mem_limit: {}\n",
                yaml_quote(&svc.docker.mem_limit)
            ));
        }
        if !svc.docker.mem_reservation.is_empty() {
            out.push_str(&format!(
                "    mem_reservation: {}\n",
                yaml_quote(&svc.docker.mem_reservation)
            ));
        }
        if let Some(oom) = svc.docker.oom_score_adj {
            out.push_str(&format!("    oom_score_adj: {oom}\n"));
        }
        if svc.docker.cpu_shares > 0 {
            out.push_str(&format!("    cpu_shares: {}\n", svc.docker.cpu_shares));
        }
        if !svc.docker.command.is_empty() {
            let cmd = if hostname.is_empty() {
                svc.docker.command.clone()
            } else {
                svc.docker.command.replace("{hostname}", hostname)
            };
            out.push_str(&format!("    command: {}\n", yaml_quote(&cmd)));
        }
        if !svc.docker.network_mode.is_empty() {
            out.push_str(&format!(
                "    network_mode: {}\n",
                yaml_quote(&svc.docker.network_mode)
            ));
        }
        if !svc.docker.ports.is_empty() && svc.docker.network_mode != "host" {
            out.push_str("    ports:\n");
            for p in &svc.docker.ports {
                out.push_str(&format!("      - {}\n", yaml_quote(p)));
            }
        }
        if !svc.docker.volumes.is_empty() {
            out.push_str("    volumes:\n");
            for v in &svc.docker.volumes {
                out.push_str(&format!("      - {}\n", yaml_quote(v)));
                // M12: do not treat env-var host paths like `${IDENTITY_DIR}:/app/identity` (Storj) as named volumes.
                if let Some((src, _)) = v.split_once(':')
                    && !src.is_empty()
                    && !src.starts_with('/')
                    && !src.starts_with('.')
                    && !src.starts_with('~')
                    && !src.starts_with('$')
                    && !named_volumes.iter().any(|n| n == src)
                {
                    named_volumes.push(src.to_owned());
                }
            }
        }

        if let Some(grant) = &svc.docker.gpu {
            if grant.vendor == "nvidia" {
                let count_yaml = if grant.is_all() {
                    "all".to_owned()
                } else {
                    grant.nvidia_count().to_string()
                };
                out.push_str("    deploy:\n");
                out.push_str("      resources:\n");
                out.push_str("        reservations:\n");
                out.push_str("          devices:\n");
                out.push_str("            - driver: nvidia\n");
                out.push_str(&format!("              count: {count_yaml}\n"));
                out.push_str("              capabilities: [gpu]\n");
            } else {
                // Go compose.go:266-277: the vendor's own render node on this computer,
                // or no export when it cannot be known; never a guess.
                let paths = gpu_devices(grant).map_err(|err| {
                    let vendor = match grant.vendor.as_str() {
                        "amd" => "AMD",
                        "intel" => "Intel",
                        _ => "",
                    };
                    format!(
                        "{} needs an {vendor} GPU, which a compose file passes in by this computer's render node, and CashPilotClub could not tell which one ({err}). So it has no compose export. Deploy it from the dashboard",
                        svc.name
                    )
                })?;
                devices.extend(paths.iter().map(|p| format!("{p}:{p}")));
            }
        }
        if !devices.is_empty() {
            out.push_str("    devices:\n");
            for d in &devices {
                out.push_str(&format!("      - {}\n", yaml_quote(d)));
            }
        }

        if let Some(note) = seed_note(svc, &image) {
            seed_notes.push(note);
        }
        // R3-5: a wallet seed is never a variable; the header says where it goes
        // (Go compose.go:450-456).
        let env_items: Vec<_> = svc.docker.env.iter().filter(|e| !e.has_seed_file).collect();
        if !env_items.is_empty() {
            out.push_str("    environment:\n");
            for env in env_items {
                // Never emit real secrets or secret defaults in exported Compose files.
                let val = if env.secret || env.default.is_empty() {
                    format!("${{{}}}", env.key)
                } else {
                    let sub = if hostname.is_empty() {
                        env.default.clone()
                    } else {
                        env.default.replace("{hostname}", hostname)
                    };
                    format!("${{{}:-{}}}", env.key, sub.replace('$', "$$"))
                };
                out.push_str(&format!("      {}: {}\n", env.key, yaml_quote(&val)));
            }
        }

        out.push_str("    labels:\n");
        out.push_str(&format!("      {LABEL_MANAGED}: \"true\"\n"));
        out.push_str(&format!(
            "      {LABEL_SERVICE}: {}\n",
            yaml_quote(&svc.slug)
        ));
        out.push_str(&format!("      {LABEL_VERSION}: \"1\"\n"));
        out.push_str(&format!("      {LABEL_DEPLOYED_BY}: \"compose\"\n"));
    }

    if !named_volumes.is_empty() {
        out.push_str("\nvolumes:\n");
        for vol in named_volumes {
            out.push_str(&format!("  {vol}:\n"));
        }
    }

    let mut header = String::from("# Generated by CashPilotClub Desktop\n");
    if !seed_notes.is_empty() {
        header.push_str("#\n");
        for note in seed_notes {
            header.push_str(&note);
            header.push_str("#\n");
        }
    }
    Ok(header + &out)
}

/// What the header says about a service that keeps its wallet seed in a file: the phrase
/// goes into that file in the service's volume, never into this file or the `.env` file
/// beside it (Go `seedNote`, `compose.go:169-187`). `None` for a service with no seed file.
fn seed_note(svc: &ServiceRecord, image: &str) -> Option<String> {
    let item = svc.raw["docker"]["env"]
        .as_array()?
        .iter()
        .find(|item| item["seed_file"].is_object())?;
    let spec = &item["seed_file"];
    let path = spec["path"].as_str().unwrap_or("");
    let key = spec["key"].as_str().unwrap_or("");
    let generate: Vec<&str> = spec["generate"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let base = path.rsplit('/').next().unwrap_or(path);
    let mut out = String::new();
    out.push_str(&format!(
        "# cashpilot-{} reads its wallet seed phrase from {path}, in its\n",
        svc.slug
    ));
    out.push_str("# data volume, never from this file or the .env file. Before the first start,\n");
    out.push_str("# make a wallet offline and write the phrase down (it IS the wallet):\n");
    out.push_str(&format!(
        "#   docker run --rm --network none --log-driver none {image} {}\n",
        generate.join(" ")
    ));
    out.push_str(&format!(
        "# then put the line `{key}: <the words>` in {base} in that\n"
    ));
    out.push_str("# volume, readable by root only. To use a wallet you have, write its phrase.\n");
    Some(out)
}

/// Write a generated Compose YAML to `path` (used by `ExportCompose` save path).
pub fn write_compose_file(path: &Path, body: &str) -> Result<String, String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    }
    std::fs::write(path, body.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    Ok(path.to_string_lossy().into_owned())
}

/// A YAML double-quoted scalar that reads back as exactly `s`: backslash, quote, and
/// every line break or control character are escaped, so a multiline entrypoint script
/// keeps its bytes, as Go's `yaml.v3` encoder keeps them (`internal/compose/compose.go`).
fn yaml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' || c == '\u{feff}' => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_docker_engine::{CatalogDockerSpec, CatalogEnvField};
    use serde_json::json;
    use std::collections::BTreeMap;

    /// Line breaks and control characters are escaped, so a multiline script survives
    /// YAML's line folding byte for byte.
    #[test]
    fn yaml_quote_escapes_line_breaks_and_controls() {
        let script = "set -e\n# comment\r\n\tdo \"x\" \\ y\u{7}\u{2028}";
        assert_eq!(
            yaml_quote(script),
            r#""set -e\n# comment\r\n\tdo \"x\" \\ y\u0007\u2028""#
        );
        assert!(!yaml_quote(script).contains('\n'));
    }

    #[test]
    fn generates_compose_with_arch_override_hardening_and_secret_masking() {
        let mut by_arch = BTreeMap::new();
        by_arch.insert("arm64".to_owned(), "example/app:arm64-1.0".to_owned());
        let svc = ServiceRecord {
            slug: "pawns".to_owned(),
            name: "Pawns".to_owned(),
            category: "bandwidth".to_owned(),
            status: "active".to_owned(),
            description: String::new(),
            short_description: String::new(),
            custom: false,
            docker: CatalogDockerSpec {
                image: "example/app:amd64-1.0".to_owned(),
                image_by_arch: by_arch,
                volumes: vec!["pawns-data:/data".to_owned()],
                env: vec![
                    CatalogEnvField {
                        key: "PAWNS_EMAIL".to_owned(),
                        required: true,
                        default: String::new(),
                        secret: false,
                        ..Default::default()
                    },
                    CatalogEnvField {
                        key: "PAWNS_PASS".to_owned(),
                        required: true,
                        default: "never-leak-this".to_owned(),
                        secret: true,
                        ..Default::default()
                    },
                    CatalogEnvField {
                        key: "DEVICE_NAME".to_owned(),
                        required: false,
                        default: "cashpilot-{hostname}".to_owned(),
                        secret: false,
                        ..Default::default()
                    },
                ],
                ..CatalogDockerSpec::default()
            },
            raw: json!({}),
        };

        let yaml = generate_compose(
            &[svc],
            &ComposeOptions {
                arch: "arm64".to_owned(),
                hostname: "macmini".to_owned(),
            },
            |_| Ok(vec![]),
        )
        .unwrap();
        assert!(yaml.contains("example/app:arm64-1.0"));
        assert!(yaml.contains("cashpilot.deployed-by: \"compose\""));
        assert!(yaml.contains("pids_limit: 512"));
        assert!(yaml.contains("init: true"));
        assert!(yaml.contains("PAWNS_EMAIL: \"${PAWNS_EMAIL}\""));
        assert!(yaml.contains("PAWNS_PASS: \"${PAWNS_PASS}\""));
        assert!(!yaml.contains("never-leak-this"));
        assert!(yaml.contains("DEVICE_NAME: \"${DEVICE_NAME:-cashpilot-macmini}\""));
        assert!(yaml.contains("volumes:\n  pawns-data:"));
    }

    #[test]
    fn refuses_fence_gated_retired_custom_and_disallowed_device() {
        let base = ServiceRecord {
            slug: "mysterium".to_owned(),
            name: "Mysterium".to_owned(),
            category: "bandwidth".to_owned(),
            status: "active".to_owned(),
            description: String::new(),
            short_description: String::new(),
            custom: false,
            docker: CatalogDockerSpec {
                image: "mysteriumnetwork/myst:latest".to_owned(),
                fence_gated: true,
                ..CatalogDockerSpec::default()
            },
            raw: json!({}),
        };
        assert!(
            generate_compose(
                std::slice::from_ref(&base),
                &ComposeOptions::default(),
                |_| Ok(vec![])
            )
            .is_err()
        );

        for st in ["dead", "broken", "dropped"] {
            let mut retired = base.clone();
            retired.docker.fence_gated = false;
            retired.status = st.to_owned();
            assert!(
                generate_compose(&[retired], &ComposeOptions::default(), |_| Ok(vec![])).is_err(),
                "expected status {st} to be refused"
            );
        }

        let mut custom = base.clone();
        custom.docker.fence_gated = false;
        custom.custom = true;
        assert!(generate_compose(&[custom], &ComposeOptions::default(), |_| Ok(vec![])).is_err());

        let mut bad_dev = base;
        bad_dev.docker.fence_gated = false;
        bad_dev.docker.devices = vec!["/dev/sda:/dev/sda".to_owned()];
        assert!(generate_compose(&[bad_dev], &ComposeOptions::default(), |_| Ok(vec![])).is_err());
    }
}
