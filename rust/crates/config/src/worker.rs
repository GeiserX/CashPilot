use crate::{
    Common, Containers, FenceExits, InvalidSetting, Miners, addresses::public_ip, enabled,
    endpoint, normalized, number, opted_in, path,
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
    fn parse<'a>(
        get: &mut impl FnMut(&'static str) -> Option<&'a str>,
    ) -> Result<Self, InvalidSetting> {
        if !enabled(get("CASHPILOT_EGRESS_DETECT")) {
            return Ok(Self::Disabled);
        }
        if let Some(ip) = get("CASHPILOT_EGRESS_IP").and_then(public_ip) {
            return Ok(Self::Fixed(ip));
        }
        let custom = get("CASHPILOT_EGRESS_IP_URL").unwrap_or_default().trim();
        Ok(Self::Detect(if custom.is_empty() {
            vec![
                "https://api.ipify.org".into(),
                "https://ifconfig.me/ip".into(),
                "https://icanhazip.com".into(),
            ]
        } else {
            vec![endpoint(custom, "CASHPILOT_EGRESS_IP_URL")?]
        }))
    }
}

pub struct WorkerSettings {
    pub common: Common,
    pub name: String,
    pub ui_url: String,
    pub worker_url: String,
    pub advertised_port: i64,
    pub secure_vm_of: String,
    pub network: NetworkType,
    pub egress: Egress,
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
    pub fn parse<'a>(
        hostname: &str,
        mut get: impl FnMut(&'static str) -> Option<&'a str>,
    ) -> Result<Self, InvalidSetting> {
        let common = Common::parse(&mut get);
        let upgrade = get("CASHPILOT_UPGRADE_MODE").unwrap_or_default();
        Ok(Self {
            name: get("CASHPILOT_WORKER_NAME").unwrap_or(hostname).into(),
            ui_url: endpoint(
                get("CASHPILOT_UI_URL").unwrap_or_default(),
                "CASHPILOT_UI_URL",
            )?,
            worker_url: endpoint(
                get("CASHPILOT_WORKER_URL").unwrap_or_default(),
                "CASHPILOT_WORKER_URL",
            )?,
            // worker_api.py only calls int(). This port never binds a listener.
            advertised_port: number(
                get("CASHPILOT_PORT").unwrap_or("8081"),
                "CASHPILOT_PORT",
                "an integer",
            )?,
            secure_vm_of: get("CASHPILOT_SECURE_VM_OF")
                .unwrap_or_default()
                .trim()
                .chars()
                .take(64)
                .collect(),
            network: match normalized(get("CASHPILOT_WORKER_NETWORK")).as_str() {
                "residential" => NetworkType::Residential,
                "hosting" => NetworkType::Hosting,
                _ => NetworkType::Unknown,
            },
            egress: Egress::parse(&mut get)?,
            miners: Miners::parse(get("CASHPILOT_MINERS").unwrap_or_default()),
            isolation: match normalized(get("CASHPILOT_ISOLATION")).as_str() {
                "on" => Isolation::On,
                "off" => Isolation::Off,
                _ => Isolation::Auto,
            },
            fence_backend: match normalized(get("CASHPILOT_FENCE_BACKEND")).as_str() {
                "nft" => FenceBackend::Nft,
                "legacy" => FenceBackend::Legacy,
                _ => FenceBackend::Auto,
            },
            fence_exits: FenceExits::parse(get("CASHPILOT_FENCE_EXITS").unwrap_or_default()),
            proxied_only: opted_in(get("CASHPILOT_PROXIED_ONLY")),
            upgrade_locked: !upgrade.is_empty() && !upgrade.trim().eq_ignore_ascii_case("managed"),
            file_secrets: normalized(get("CASHPILOT_EARNER_SECRETS")) == "file",
            shim_binary: path(
                get("CASHPILOT_SHIM_BINARY").unwrap_or("/usr/local/lib/cashpilot/cashpilot-env"),
            ),
            containers: Containers::parse(&mut get, &common.version)?,
            common,
        })
    }

    pub fn advertised_url(&self, local_ip: &str) -> String {
        if self.worker_url.is_empty() {
            format!("http://{local_ip}:{}", self.advertised_port)
        } else {
            self.worker_url.clone()
        }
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
    crate::csv(get("CASHPILOT_MIGRATE_COMPOSE_VOLUMES").unwrap_or_default())
        .filter_map(|item| item.split_once('='))
        .filter(|(old, new)| !old.is_empty() && !new.is_empty())
        .collect()
}
