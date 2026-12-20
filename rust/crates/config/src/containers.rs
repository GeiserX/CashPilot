use crate::{
    InvalidSetting,
    grammar::{self, Ctx, Shown, csv},
    schema,
};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    sync::LazyLock,
};

pub struct Containers {
    pub docker_host: String,
    pub docker_tls_verify: Option<String>,
    pub docker_cert_path: Option<String>,
    /// The variable was present but could not be decoded as UTF-8. Keep this
    /// separate from `None`, because a TCP/HTTP endpoint must fail closed in
    /// that case instead of treating the variable as absent.
    pub docker_tls_verify_unreadable: bool,
    pub docker_cert_path_unreadable: bool,
    pub pids_limit: u64,
    pub network: String,
    pub runtime: String,
    pub runtime_overrides: Result<BTreeMap<String, String>, InvalidSetting>,
    dns: Result<Vec<String>, InvalidSetting>,
    pub mounts: Mounts,
    pub helper_image_override: Option<String>,
    pub tunnel_image: Result<String, InvalidSetting>,
}

fn deferred(ctx: &mut Ctx<'_>, key: &'static str, raw: &str, expected: Shown) -> InvalidSetting {
    ctx.invalid(key, raw, &expected)
}

impl Containers {
    pub(crate) fn parse(ctx: &mut Ctx<'_>, version: &str) -> Self {
        let dns = match ctx.value("CASHPILOT_CONTAINER_DNS") {
            None => Ok(vec!["1.1.1.1".to_owned(), "9.9.9.9".to_owned()]),
            Some(raw) => match csv(raw).find(|s| s.parse::<IpAddr>().is_err()) {
                Some(_) => Err(deferred(
                    ctx,
                    "CASHPILOT_CONTAINER_DNS",
                    raw,
                    "comma-separated IP addresses".into(),
                )),
                None => Ok(csv(raw).map(str::to_owned).collect()),
            },
        };
        let runtime_overrides = match ctx.value("CASHPILOT_CONTAINER_RUNTIME_OVERRIDES") {
            None => Ok(BTreeMap::new()),
            Some(raw) => csv(raw)
                .map(|entry| {
                    entry
                        .split_once('=')
                        .map(|(slug, runtime)| (slug.trim(), runtime.trim()))
                        .filter(|(slug, runtime)| !slug.is_empty() && !runtime.is_empty())
                        .map(|(slug, runtime)| (slug.to_owned(), runtime.to_owned()))
                })
                .collect::<Option<BTreeMap<_, _>>>()
                .ok_or_else(|| {
                    deferred(
                        ctx,
                        "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES",
                        raw,
                        "service=runtime pairs".into(),
                    )
                }),
        };
        let docker_host = ctx.url("DOCKER_HOST").unwrap_or_default();
        let docker_tls_verify_unreadable = ctx.unreadable("DOCKER_TLS_VERIFY");
        let docker_cert_path_unreadable = ctx.unreadable("DOCKER_CERT_PATH");
        let docker_tls_verify = ctx.text("DOCKER_TLS_VERIFY");
        let docker_cert_path = ctx.text("DOCKER_CERT_PATH");
        ctx.consult("DOCKER_CONFIG");
        let pids_limit = match ctx.value("CASHPILOT_PIDS_LIMIT") {
            None => 512,
            Some(raw) => match grammar::number::<u64>(raw).filter(|&n| n > 0) {
                Some(limit) => limit,
                None => {
                    ctx.invalid("CASHPILOT_PIDS_LIMIT", raw, "a whole number above 0");
                    512
                }
            },
        };
        let network = ctx.text("CASHPILOT_CONTAINER_NETWORK").unwrap_or_default();
        let runtime = ctx.text("CASHPILOT_CONTAINER_RUNTIME").unwrap_or_default();
        let mounts = Mounts::parse(ctx);
        let helper_image_override = ctx.text("CASHPILOT_HELPER_IMAGE").and_then(|image| {
            let valid = image.len() <= 255 && IMAGE_REF.is_match(&image);
            if !valid {
                ctx.invalid(
                    "CASHPILOT_HELPER_IMAGE",
                    &image,
                    "a lowercase image reference",
                );
            }
            valid.then_some(image)
        });
        let tunnel = ctx.text("CASHPILOT_TUNNEL_IMAGE");
        let tunnel_image = match tunnel_image(tunnel.as_deref().unwrap_or_default(), version) {
            Err(error) if tunnel.is_some() => Err(deferred(
                ctx,
                "CASHPILOT_TUNNEL_IMAGE",
                tunnel.as_deref().unwrap_or_default(),
                error.expected,
            )),
            other => other,
        };
        Self {
            docker_host,
            docker_tls_verify,
            docker_cert_path,
            docker_tls_verify_unreadable,
            docker_cert_path_unreadable,
            pids_limit,
            network,
            runtime,
            runtime_overrides,
            dns,
            mounts,
            helper_image_override,
            tunnel_image,
        }
    }

    /// The daemon supplies DNS outside the isolated bridge. Invalid overrides
    /// only affect deployments that would actually use those resolvers.
    pub fn dns(&self, network: Option<&str>) -> Result<Option<&[String]>, InvalidSetting> {
        if network.unwrap_or_default().is_empty() {
            return Ok(None);
        }
        let entries = self.dns.as_deref().map_err(Clone::clone)?;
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
                key: "CASHPILOT_TUNNEL_IMAGE".into(),
                expected: "a fixed tag or digest".into(),
                got: grammar::shown(schema::key("CASHPILOT_TUNNEL_IMAGE"), raw),
            });
        }
        return Ok(raw.to_owned());
    }
    let lower = version.to_ascii_lowercase();
    if version == "dev" || floating(lower.strip_prefix('v').unwrap_or(&lower)) {
        return Err(InvalidSetting {
            key: "CASHPILOT_TUNNEL_IMAGE".into(),
            expected: "a fixed tag or digest; a development build has no default tunnel image"
                .into(),
            got: None,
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
    candidates: Vec<String>,
}

impl Mounts {
    fn parse(ctx: &mut Ctx<'_>) -> Self {
        fn bind(raw: &str) -> Option<String> {
            if !raw.starts_with('/') || raw.trim() != raw {
                return None;
            }
            let entry = raw.trim_end_matches('/');
            Some(if entry.is_empty() { "/" } else { entry }.into())
        }
        let compose = ctx.value("CASHPILOT_COMPOSE_DIR").unwrap_or_default();
        let binds = ctx.value("CASHPILOT_PROXY_BIND_MOUNTS").unwrap_or_default();
        let roots = ctx
            .value("CASHPILOT_ALLOWED_VOLUME_ROOTS")
            .unwrap_or_default();
        // 3.x also split this list at colons on the worker. Keep that, and say so.
        if binds.contains(':') {
            ctx.push(
                "CASHPILOT_PROXY_BIND_MOUNTS",
                grammar::Level::Warn,
                "CASHPILOT_PROXY_BIND_MOUNTS: separate folders with commas; colons still split entries on the worker but not on the socket proxy".into(),
            );
        }
        let proxy_bind_mounts: Vec<_> = binds.split(',').filter_map(bind).collect();
        let (mut kept, mut skipped) = (Vec::new(), false);
        const EXPECTED: &str = "absolute folders without surrounding spaces";
        for entry in binds.split(',') {
            if !entry.trim().is_empty() && bind(entry).is_none() {
                skipped = true;
                // The worker trims each entry, so it still uses this one.
                if bind(entry.trim()).is_some() {
                    ctx.entry_read_apart(
                        "CASHPILOT_PROXY_BIND_MOUNTS",
                        entry,
                        EXPECTED,
                        "the socket proxy skips that entry, and the worker uses it trimmed",
                    );
                } else {
                    ctx.invalid("CASHPILOT_PROXY_BIND_MOUNTS", entry, EXPECTED);
                }
            } else if !entry.trim().is_empty() {
                kept.push(entry);
            }
        }
        // The worker's part of this list, as its candidates read it below.
        let worker: Vec<_> = binds
            .split(',')
            .map(str::trim)
            .filter(|entry| entry.starts_with('/'))
            .collect();
        if skipped && worker != kept {
            ctx.kept_apart("CASHPILOT_PROXY_BIND_MOUNTS", &kept, &worker);
        } else if skipped {
            ctx.kept("CASHPILOT_PROXY_BIND_MOUNTS", &kept, ",");
        }
        let (mut kept, mut skipped) = (Vec::new(), false);
        for entry in roots.split(':') {
            let entry = entry.trim();
            let lexical = worker_parts(entry, false);
            if !entry.is_empty()
                && lexical.is_none_or(|parts| parts.first().is_none_or(|r| system_root(r)))
            {
                skipped = true;
                ctx.invalid(
                    "CASHPILOT_ALLOWED_VOLUME_ROOTS",
                    entry,
                    "absolute folders outside the system folders",
                );
            } else if !entry.is_empty() {
                kept.push(entry);
            }
        }
        if skipped {
            ctx.kept("CASHPILOT_ALLOWED_VOLUME_ROOTS", &kept, ":");
        }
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
                .map(str::to_owned)
                .collect(),
        }
    }

    /// The resolver must run in the Linux worker's mount namespace. Both sides
    /// use POSIX strings even when a Windows client prepares the configuration.
    pub fn allowed_volume_roots(
        &self,
        mut resolve: impl FnMut(&str) -> Option<String>,
    ) -> BTreeSet<String> {
        self.candidates
            .iter()
            .filter_map(|entry| {
                let lexical = worker_parts(entry, false)?;
                if system_root(lexical.first()?) {
                    return None;
                }
                let resolved = resolve(entry)?;
                let parts = worker_parts(&resolved, true)?;
                let root = *parts.first()?;
                if system_root(root)
                    || (matches!(
                        root,
                        "home" | "mnt" | "media" | "opt" | "srv" | "data" | "tmp"
                    ) && parts.len() < 3)
                {
                    return None;
                }
                Some(format!("/{}", parts.join("/")))
            })
            .collect()
    }
}

// A resolver must return an absolute, already resolved path. Only the original
// input may contain parent components that need lexical normalization.
fn worker_parts(path: &str, resolved: bool) -> Option<Vec<&str>> {
    if !path.starts_with('/') || path.contains(['\0', '\\']) {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if resolved => return None,
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    Some(parts)
}

fn system_root(root: &str) -> bool {
    matches!(
        root,
        "etc"
            | "root"
            | "proc"
            | "sys"
            | "dev"
            | "boot"
            | "usr"
            | "bin"
            | "sbin"
            | "lib"
            | "lib64"
            | "run"
            | "var"
    )
}
