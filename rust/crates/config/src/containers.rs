use crate::{InvalidSetting, csv, endpoint, number};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

pub struct Containers {
    pub docker_host: String,
    pub proxy_policy: String,
    pub pids_limit: u64,
    pub network: String,
    pub runtime: String,
    pub runtime_overrides: Result<BTreeMap<String, String>, InvalidSetting>,
    dns: Result<Vec<String>, InvalidSetting>,
    pub mounts: Mounts,
    pub helper_image_override: Option<String>,
    pub tunnel_image: Result<String, InvalidSetting>,
}

impl Containers {
    pub(crate) fn parse<'a>(
        get: &mut impl FnMut(&'static str) -> Option<&'a str>,
        version: &str,
    ) -> Result<Self, InvalidSetting> {
        let dns = csv(get("CASHPILOT_CONTAINER_DNS").unwrap_or("1.1.1.1,9.9.9.9"))
            .map(|s| {
                s.parse::<IpAddr>()
                    .map(|_| s.to_owned())
                    .map_err(|_| InvalidSetting {
                        key: "CASHPILOT_CONTAINER_DNS",
                        expected: "comma-separated IP addresses",
                    })
            })
            .collect();
        let runtime_overrides =
            csv(get("CASHPILOT_CONTAINER_RUNTIME_OVERRIDES").unwrap_or_default())
                .map(|entry| {
                    entry
                        .split_once('=')
                        .map(|(slug, runtime)| (slug.trim(), runtime.trim()))
                        .filter(|(slug, runtime)| !slug.is_empty() && !runtime.is_empty())
                        .map(|(slug, runtime)| (slug.to_owned(), runtime.to_owned()))
                        .ok_or(InvalidSetting {
                            key: "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES",
                            expected: "slug=runtime pairs",
                        })
                })
                .collect();
        Ok(Self {
            docker_host: endpoint(get("DOCKER_HOST").unwrap_or_default().trim(), "DOCKER_HOST")?,
            proxy_policy: get("CASHPILOT_PROXY_POLICY")
                .unwrap_or_default()
                .trim()
                .into(),
            pids_limit: get("CASHPILOT_PIDS_LIMIT")
                .and_then(|s| number::<u64>(s, "CASHPILOT_PIDS_LIMIT", "a positive integer").ok())
                .filter(|&n| n > 0)
                .unwrap_or(512),
            network: get("CASHPILOT_CONTAINER_NETWORK")
                .unwrap_or_default()
                .trim()
                .into(),
            runtime: get("CASHPILOT_CONTAINER_RUNTIME")
                .unwrap_or_default()
                .trim()
                .into(),
            runtime_overrides,
            dns,
            mounts: Mounts::parse(
                get("CASHPILOT_COMPOSE_DIR").unwrap_or_default(),
                get("CASHPILOT_PROXY_BIND_MOUNTS").unwrap_or_default(),
                get("CASHPILOT_ALLOWED_VOLUME_ROOTS").unwrap_or_default(),
            ),
            helper_image_override: get("CASHPILOT_HELPER_IMAGE")
                .map(str::trim)
                .filter(|s| s.len() <= 255 && IMAGE_REF.is_match(s))
                .map(str::to_owned),
            tunnel_image: tunnel_image(
                get("CASHPILOT_TUNNEL_IMAGE").unwrap_or_default().trim(),
                version,
            ),
        })
    }

    /// The daemon supplies DNS outside the isolated bridge. Invalid overrides
    /// only affect deployments that would actually use those resolvers.
    pub fn dns(&self, network: Option<&str>) -> Result<Option<&[String]>, InvalidSetting> {
        if network.unwrap_or_default().is_empty() {
            return Ok(None);
        }
        let entries = self.dns.as_deref().map_err(|err| *err)?;
        Ok((!entries.is_empty()).then_some(entries))
    }

    pub fn proxied(&self) -> bool {
        self.docker_host
            .starts_with("unix:///run/cashpilot-docker/")
    }

    pub fn local_endpoint(&self) -> bool {
        let host = self.docker_host.to_ascii_lowercase();
        host.is_empty()
            || host.starts_with("unix://")
            || host
                .strip_prefix("npipe:")
                .is_some_and(|p| p.trim_start_matches('/').starts_with("./pipe/"))
    }
}

// app/custom_services.py::IMAGE_REF, used by orchestrator.helper_image.
static IMAGE_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\A(?:[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?(?::[0-9]{1,5})?/)?",
        r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*",
        r"(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*",
        r"(?::[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?",
        r"(?:@sha256:[a-f0-9]{64})?\z"
    ))
    .expect("constant image reference pattern")
});

fn floating(tag: &str) -> bool {
    matches!(tag, "" | "latest" | "stable" | "edge" | "main" | "master")
}

fn tunnel_image(raw: &str, version: &str) -> Result<String, InvalidSetting> {
    if !raw.is_empty() {
        let name = raw.rsplit('/').next().unwrap_or_default();
        let tag = name.rsplit_once(':').map_or("", |(_, tag)| tag);
        if !raw.contains("@sha256:") && floating(&tag.to_ascii_lowercase()) {
            return Err(InvalidSetting {
                key: "CASHPILOT_TUNNEL_IMAGE",
                expected: "a fixed tag or digest",
            });
        }
        return Ok(raw.to_owned());
    }
    let lower = version.to_ascii_lowercase();
    if version == "dev" || floating(lower.strip_prefix('v').unwrap_or(&lower)) {
        return Err(InvalidSetting {
            key: "CASHPILOT_VERSION",
            expected: "a release for the default tunnel image",
        });
    }
    Ok(format!(
        "drumsergio/cashpilot-tunnel:{}",
        version.strip_prefix('v').unwrap_or(version)
    ))
}

pub struct Mounts {
    pub compose_dir: String,
    pub proxy_bind_roots: Vec<String>,
    pub proxy_bind_mounts: Vec<String>,
    candidates: Vec<PathBuf>,
}

impl Mounts {
    fn parse(compose: &str, binds: &str, roots: &str) -> Self {
        fn bind(raw: &str) -> Option<String> {
            if !raw.starts_with('/') || raw.trim() != raw {
                return None;
            }
            let entry = raw.trim_end_matches('/');
            Some(if entry.is_empty() { "/" } else { entry }.into())
        }
        let proxy_bind_mounts: Vec<_> = binds.split(',').filter_map(bind).collect();
        Self {
            compose_dir: compose.trim().trim_end_matches('/').to_owned(),
            proxy_bind_roots: bind(compose)
                .into_iter()
                .chain(proxy_bind_mounts.iter().cloned())
                .collect(),
            proxy_bind_mounts,
            // worker_api.py merges the two sources, retaining different
            // whitespace rules from the socket proxy above.
            candidates: roots
                .split(':')
                .chain(binds.split([',', ':']))
                .map(str::trim)
                .filter(|s| s.starts_with('/'))
                .map(PathBuf::from)
                .collect(),
        }
    }

    /// Supply the worker's realpath mapping. An unresolved path grants nothing.
    /// Never assume a lexical spelling describes the actual mount destination.
    pub fn allowed_volume_roots(
        &self,
        mut resolve: impl FnMut(&Path) -> Option<PathBuf>,
    ) -> BTreeSet<PathBuf> {
        self.candidates
            .iter()
            .filter_map(|entry| {
                let real = resolve(entry)?;
                if !real.is_absolute()
                    || real.components().any(|c| c == Component::ParentDir)
                    || system_path(&lexical_path(entry))
                    || system_path(&real)
                {
                    return None;
                }
                let mut parts = real.components().skip(1);
                let root = parts.next()?.as_os_str().to_str()?;
                if matches!(
                    root,
                    "home" | "mnt" | "media" | "opt" | "srv" | "data" | "tmp"
                ) && parts.count() < 2
                {
                    return None;
                }
                Some(real)
            })
            .collect()
    }
}

fn lexical_path(entry: &Path) -> PathBuf {
    let mut path = PathBuf::from("/");
    for part in entry.components() {
        match part {
            Component::ParentDir => {
                path.pop();
            }
            Component::Normal(name) => path.push(name),
            _ => {}
        }
    }
    path
}

fn system_path(path: &Path) -> bool {
    [
        "/etc", "/root", "/proc", "/sys", "/dev", "/boot", "/usr", "/bin", "/sbin", "/lib",
        "/lib64", "/run", "/var",
    ]
    .iter()
    .any(|root| path.starts_with(root))
}
