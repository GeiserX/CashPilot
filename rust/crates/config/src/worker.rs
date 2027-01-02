use crate::{
    Common, Containers, Env, FenceExits, InvalidSetting, Loaded, Miners,
    addresses::public_ip,
    grammar::{self, Ctx, Level},
};
use std::{net::IpAddr, path::PathBuf};

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Isolation {
    Auto,
    On,
    Off,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum FenceBackend {
    Auto,
    Nft,
    Legacy,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum NetworkType {
    Unknown,
    Residential,
    Hosting,
}

pub enum Egress {
    Disabled,
    Fixed(IpAddr),
    /// A custom endpoint replaces all three defaults.
    Detect(Vec<String>),
}

impl Egress {
    fn parse(ctx: &mut Ctx<'_>) -> Self {
        if !ctx.boolean("CASHPILOT_EGRESS_DETECT") {
            return Self::Disabled;
        }
        if let Some(raw) = ctx.value("CASHPILOT_EGRESS_IP") {
            match public_ip(raw) {
                Some(ip) => return Self::Fixed(ip),
                None => {
                    ctx.invalid("CASHPILOT_EGRESS_IP", raw, "a public IP address");
                }
            }
        }
        Self::Detect(match ctx.url("CASHPILOT_EGRESS_IP_URL") {
            Some(custom) => vec![custom],
            None => vec![
                "https://api.ipify.org".into(),
                "https://ifconfig.me/ip".into(),
                "https://icanhazip.com".into(),
            ],
        })
    }
}

pub struct WorkerSettings {
    pub common: Common,
    pub name: String,
    pub ui_url: Option<String>,
    /// The pinned dashboard: its endpoint id, 64 lowercase hex characters.
    pub ui_key: Option<String>,
    /// The dashboard's fleet port, always an https address.
    pub ui_fleet_url: Option<String>,
    pub worker_url: Option<String>,
    /// Checked only; the compose port mapping uses it, the worker does not.
    pub bind_address: Option<IpAddr>,
    /// Only the legacy `CASHPILOT_PORT`, used while `CASHPILOT_WORKER_URL` is unset.
    pub legacy_port: Option<i64>,
    pub secure_vm_of: String,
    pub network: NetworkType,
    pub egress: Egress,
    /// Seconds between two own-address checks of the running tunnels.
    pub own_ip_check_seconds: u64,
    pub miners: Miners,
    pub isolation: Isolation,
    pub fence_backend: FenceBackend,
    pub fence_exits: FenceExits,
    pub proxied_only: bool,
    pub upgrade_locked: bool,
    pub file_secrets: bool,
    pub shim_binary: PathBuf,
    pub containers: Containers,
}

impl WorkerSettings {
    /// Read one snapshot. Every problem becomes a finding; refusals leave no settings.
    pub fn read(env: &Env, hostname: &str) -> Loaded<Self> {
        let mut ctx = Ctx::new(env);
        let settings = Self::parse_ctx(&mut ctx, hostname);
        ctx.record_rest(crate::check::Role::Worker);
        let refused = !ctx.refusals.is_empty();
        let (data_dir, fleet_dir) = (
            settings.common.data_dir.clone(),
            settings.common.fleet_dir.clone(),
        );
        Loaded {
            settings: (!refused).then_some(settings),
            findings: ctx.findings,
            refusals: ctx.refusals,
            consulted: ctx.consulted,
            resolved: Vec::new(),
            rejected: ctx.rejected,
            used: ctx.used,
            reads: ctx.reads,
            data_dir,
            fleet_dir,
        }
    }

    /// Read a lookup over names. Missing keys and empty values are unset.
    pub fn parse<'a>(
        hostname: &str,
        get: impl FnMut(&'static str) -> Option<&'a str>,
    ) -> Result<Self, InvalidSetting> {
        Self::read(&Env::from_lookup(get), hostname).into_result()
    }

    fn parse_ctx(ctx: &mut Ctx<'_>, hostname: &str) -> Self {
        let common = Common::parse(ctx);
        let name = ctx
            .value("CASHPILOT_WORKER_NAME")
            .map_or_else(|| hostname.to_owned(), |raw| raw.trim().to_owned());
        let ui_url = ctx.url("CASHPILOT_UI_URL");
        let ui_key = ctx.value("CASHPILOT_UI_KEY").and_then(|raw| {
            let id = raw.trim().to_ascii_lowercase();
            let valid = id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit());
            if !valid {
                ctx.invalid("CASHPILOT_UI_KEY", raw, "64 hex characters");
            }
            valid.then_some(id)
        });
        let ui_fleet_url = ctx.url("CASHPILOT_UI_FLEET_URL");
        let worker_url = ctx.url("CASHPILOT_WORKER_URL");
        let bind_address = ctx.value("CASHPILOT_WORKER_BIND_ADDR").and_then(|raw| {
            let parsed = raw.trim().parse::<IpAddr>().ok();
            if parsed.is_none() {
                ctx.invalid("CASHPILOT_WORKER_BIND_ADDR", raw, "an IP address");
            }
            parsed
        });
        // 3.x called int() at import, so a bad value still refuses (§3.4).
        let legacy_port = ctx.integer::<i64>("CASHPILOT_PORT", "a whole number");
        // Presence through the shared read, as check decides it too.
        if legacy_port.is_some() && !ctx.reads.set("CASHPILOT_WORKER_URL") {
            ctx.push(
                "CASHPILOT_PORT",
                Level::Warn,
                "CASHPILOT_PORT is no longer used and only goes into the advertised address while CASHPILOT_WORKER_URL is unset; set CASHPILOT_WORKER_URL instead".into(),
            );
        }
        let secure_vm_of = ctx
            .text("CASHPILOT_SECURE_VM_OF")
            .unwrap_or_default()
            .chars()
            .take(64)
            .collect();
        let network = match ctx.choice("CASHPILOT_WORKER_NETWORK") {
            Some("residential") => NetworkType::Residential,
            Some("hosting") => NetworkType::Hosting,
            _ => NetworkType::Unknown,
        };
        let egress = Egress::parse(ctx);
        let own_ip_check_seconds = match ctx.value("CASHPILOT_OWN_IP_CHECK_SECONDS") {
            None => crate::OWN_IP_CHECK_DEFAULT_SECONDS,
            Some(raw) => grammar::number::<u64>(raw)
                .filter(|seconds| (10..=3600).contains(seconds))
                .unwrap_or_else(|| {
                    ctx.invalid(
                        "CASHPILOT_OWN_IP_CHECK_SECONDS",
                        raw,
                        "a whole number from 10 through 3600",
                    );
                    crate::OWN_IP_CHECK_DEFAULT_SECONDS
                }),
        };
        let raw_miners = ctx.value("CASHPILOT_MINERS").unwrap_or_default();
        let miners = Miners::parse(raw_miners);
        let mut skipped = Vec::new();
        for error in &miners.errors {
            let message = match error {
                crate::MinerError::TooMany => {
                    "CASHPILOT_MINERS: more than 64 entries; none are used".into()
                }
                crate::MinerError::Malformed(i) => {
                    skipped.push(*i);
                    crate::shown!(
                        "CASHPILOT_MINERS: entry {} is not an axeos:// or cgminer:// address; it is skipped",
                        *i
                    )
                }
                crate::MinerError::AddressNotAllowed(i) => {
                    skipped.push(*i);
                    crate::shown!(
                        "CASHPILOT_MINERS: entry {} is not a private LAN address; it is skipped",
                        *i
                    )
                }
            };
            ctx.push("CASHPILOT_MINERS", Level::Warn, message);
        }
        if !miners.errors.is_empty() {
            // Entries count from 1; more than 64 entries keeps none.
            let kept: Vec<_> = raw_miners
                .split(',')
                .enumerate()
                .filter(|(i, _)| !skipped.contains(&(i + 1)) && !miners.targets.is_empty())
                .map(|(_, entry)| entry.trim())
                .collect();
            ctx.kept("CASHPILOT_MINERS", &kept, ",");
        }
        let isolation = match ctx.choice("CASHPILOT_ISOLATION") {
            Some("on") => Isolation::On,
            Some("off") => Isolation::Off,
            _ => Isolation::Auto,
        };
        let fence_backend = match ctx.choice("CASHPILOT_FENCE_BACKEND") {
            Some("nft") => FenceBackend::Nft,
            Some("legacy") => FenceBackend::Legacy,
            _ => FenceBackend::Auto,
        };
        let raw_exits = ctx.value("CASHPILOT_FENCE_EXITS").unwrap_or_default();
        let (fence_exits, skipped) = FenceExits::parse(raw_exits);
        for entry in &skipped {
            ctx.invalid(
                "CASHPILOT_FENCE_EXITS",
                entry,
                "a public IPv4 address or a DNS name",
            );
        }
        if !skipped.is_empty() {
            let kept: Vec<_> = grammar::csv(raw_exits)
                .filter(|entry| !skipped.contains(entry))
                .collect();
            ctx.kept("CASHPILOT_FENCE_EXITS", &kept, ",");
        }
        let proxied_only = ctx.boolean("CASHPILOT_PROXIED_ONLY");
        // Unset or empty unlocks, managed unlocks, anything else locks (orchestrator.py).
        let upgrade_locked = match ctx.value("CASHPILOT_UPGRADE_MODE") {
            None => false,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "managed" => false,
                // Spaces alone: a meaning finding says it stays locked (§3.4).
                "announce" | "" => true,
                _ => {
                    ctx.invalid("CASHPILOT_UPGRADE_MODE", raw, "managed or announce");
                    true
                }
            },
        };
        let file_secrets = ctx.choice("CASHPILOT_EARNER_SECRETS") == Some("file");
        let shim_binary = ctx.path("CASHPILOT_SHIM_BINARY");
        // Only the one-time owner migration uses these pairs; check them here
        // so a bad entry is reported instead of skipped without a word.
        if let Some(raw) = ctx.value("CASHPILOT_MIGRATE_COMPOSE_VOLUMES") {
            let mut kept = Vec::new();
            for entry in grammar::csv(raw) {
                let pair = entry.split_once('=');
                if pair.is_none_or(|(old, new)| old.is_empty() || new.is_empty()) {
                    ctx.invalid("CASHPILOT_MIGRATE_COMPOSE_VOLUMES", entry, "old=new pairs");
                } else {
                    kept.push(entry);
                }
            }
            if kept.len() < grammar::csv(raw).count() {
                ctx.kept("CASHPILOT_MIGRATE_COMPOSE_VOLUMES", &kept, ",");
            }
        }
        let containers = Containers::parse(ctx, &common.version);
        Self {
            common,
            name,
            ui_url,
            ui_key,
            ui_fleet_url,
            worker_url,
            bind_address,
            legacy_port,
            secure_vm_of,
            network,
            egress,
            own_ip_check_seconds,
            miners,
            isolation,
            fence_backend,
            fence_exits,
            proxied_only,
            upgrade_locked,
            file_secrets,
            shim_binary,
            containers,
        }
    }

    /// The port in the advertised address while `CASHPILOT_WORKER_URL` is
    /// unset: `CASHPILOT_PORT`, else 8081 (app/worker_api.py:114).
    pub fn advertised_port(&self) -> i64 {
        self.legacy_port
            .unwrap_or(i64::from(crate::WORKER_LISTEN_PORT))
    }

    /// The address the dashboard uses to reach this worker (§3.6).
    pub fn advertised_url(&self, local_ip: &str) -> String {
        if let Some(url) = &self.worker_url {
            return url.clone();
        }
        let port = self.advertised_port();
        // As app/worker_api.py:922: the bind address only feeds the compose
        // port mapping and is never advertised.
        format!("http://{local_ip}:{port}")
    }

    pub fn worker_id_path(&self) -> PathBuf {
        self.common.data_file(".worker_id")
    }

    pub fn helper_image(&self, own_image: Option<&str>, fallback: bool) -> Option<String> {
        own_image
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| self.containers.helper_image_override.clone())
            .or_else(|| {
                fallback.then(|| format!("drumsergio/cashpilot-worker:{}", self.common.version))
            })
    }
}

/// Only the one-shot owner migration consumes this variable.
pub fn migration_volumes<'a>(
    mut get: impl FnMut(&'static str) -> Option<&'a str>,
) -> Vec<(&'a str, &'a str)> {
    grammar::csv(get("CASHPILOT_MIGRATE_COMPOSE_VOLUMES").unwrap_or_default())
        .filter_map(|item| item.split_once('='))
        .filter(|(old, new)| !old.is_empty() && !new.is_empty())
        .collect()
}
