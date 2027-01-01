//! Sockguard Docker socket proxy policy renderer, HA profile, and digest helper.
//!
//! Renders the exact YAML policy that `app/socket_policy.py` builds from the
//! service catalog, computes its 16-hex-char SHA-256 fingerprint, narrows the
//! policy for the Home Assistant add-on (`Profile::Ha`), and reads/writes the
//! shared `/run/cashpilot-docker/policy.digest` file.

use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

pub mod bind_mounts;
pub mod fix_owner;
pub mod priv_drop;

include!(concat!(env!("OUT_DIR"), "/embedded_catalog.rs"));

/// Default path where `cashpilot-socket-proxy` writes its policy digest.
pub const DEFAULT_DIGEST_PATH: &str = "/run/cashpilot-docker/policy.digest";

/// Marker lines wrapping inline policies in legacy 3.x compose files.
pub const BEGIN_MARKER: &str = "      # BEGIN socket proxy policy: written by scripts/socket_proxy_policy.py, do not edit by hand\n";
pub const END_MARKER: &str = "      # END socket proxy policy\n";

const OWNER: &str = "worker";
const OWNER_LABEL: &str = "cashpilot.deployed-by";
const DENY_REASON: &str = "the CashPilot worker does not use this Docker API call";

pub const ALLOWED_CAPABILITIES: &[&str] = &["NET_ADMIN", "NET_RAW", "SETUID", "SETGID"];
pub const ALLOWED_RUNTIMES: &[&str] = &["runc", "runsc", "runsc-hostnet", "runsc-hostnet-raw"];
const ALLOWED_DEVICE_REQUESTS: &[&str] = &["{driver: nvidia, allowed_capabilities: [[gpu]]}"];

const HA_SOCKET_GID: u32 = 1001;
const DEFAULT_SOCKET_GID: u32 = 1000;
const HA_ALLOWED_DEVICES: &[&str] = &["/dev/net/tun"];

/// Prints a tunnel's exit once it is up.
pub const TUNNEL_READY_COMMAND: &[&str] = &["cat", "/run/ready"];
/// Whether `cp-watch` stopped this tunnel.
pub const TUNNEL_TRIPPED_COMMAND: &[&str] = &["test", "-e", "/run/tripped"];
/// Asks a tunnel for its exit now. `cp-probe` ends within about 35 s by its own limits;
/// `timeout` ends a stuck one, so it never stays behind.
pub const TUNNEL_PROBE_COMMAND: &[&str] = &["timeout", "45", "cp-probe"];

/// The only folder the worker writes into a container. A browser container gets its policy
/// file here.
pub const WRITE_DIR: &str = "/run/cashpilot-secret";
/// Connects a viewer to the display of a browser container, framed by
/// `cashpilot-viewer-frames`. Only `Profile::Default` allows it.
pub const BROWSER_VIEWER_COMMAND: &[&str] = &["/usr/local/bin/cashpilot-vnc-stdio"];
/// The seccomp profile of a browser container: the browser's own sandbox needs `clone`,
/// `unshare`, `setns` and `chroot`. Only `Profile::Default` allows it.
///
/// The rest is Docker's own default of moby `docker-v29.10.2`, which for example refuses the
/// VSOCK and kernel crypto (AF_ALG) sockets. `tests/browser_seccomp.rs` compares the two and
/// holds the whole list of differences. Take a newer Docker default in both files together.
///
/// The proxy compares a profile byte for byte, so the worker sends this exact string after
/// `seccomp=`, and the policy lists it in single quotes. The proxy does not tie it to an
/// image: the worker must refuse it for every other container.
pub const BROWSER_SECCOMP_PROFILE: &str = include_str!("browser-seccomp.json");

const CHAIN_READ: &str = r#"T=""; command -v timeout >/dev/null 2>&1 && T="timeout 5"; $T iptables-nft -t nat -S {chain} 2>/dev/null; if grep -qx nat /proc/net/ip_tables_names 2>/dev/null; then $T iptables-legacy -t nat -S {chain} 2>/dev/null; $T iptables -t nat -S {chain} 2>/dev/null; else case "$($T iptables -V 2>/dev/null)" in *nf_tables*) $T iptables -t nat -S {chain} 2>/dev/null;; esac; fi"#;

const ALLOWED_CALLS: &[(&str, &str)] = &[
    ("GET", "/_ping"),
    ("HEAD", "/_ping"),
    ("GET", "/version"),
    ("GET", "/info"),
    ("GET", "/containers/json"),
    ("GET", "/containers/*/json"),
    ("POST", "/containers/create"),
    ("POST", "/containers/*/start"),
    ("POST", "/containers/*/stop"),
    ("POST", "/containers/*/restart"),
    ("POST", "/containers/*/pause"),
    ("POST", "/containers/*/unpause"),
    ("POST", "/containers/*/wait"),
    ("POST", "/containers/*/rename"),
    ("DELETE", "/containers/*"),
    ("GET", "/containers/*/logs"),
    ("GET", "/containers/*/stats"),
    ("GET", "/containers/*/archive"),
    ("PUT", "/containers/*/archive"),
    ("POST", "/containers/*/exec"),
    ("POST", "/exec/*/start"),
    ("GET", "/exec/*/json"),
    ("GET", "/images/**/json"),
    ("POST", "/images/create"),
    ("GET", "/networks"),
    ("GET", "/networks/*"),
    ("POST", "/networks/create"),
    ("POST", "/networks/*/connect"),
    ("POST", "/networks/*/disconnect"),
    ("DELETE", "/networks/*"),
    ("POST", "/volumes/create"),
    ("GET", "/volumes/*"),
    ("DELETE", "/volumes/*"),
];

/// Target profile for the rendered sockguard YAML.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// Standard Docker Compose / Unraid / Umbrel / CasaOS / Runtipi / VM policy.
    Default,
    /// Home Assistant add-on policy: worker GID 1001, devices narrowed to
    /// `/dev/net/tun`, and no GPU device requests.
    Ha,
}

impl Profile {
    pub fn parse(raw: &str) -> Result<Self, PolicyError> {
        match raw {
            "default" => Ok(Self::Default),
            "ha" => Ok(Self::Ha),
            other => Err(PolicyError::InvalidProfile(other.to_owned())),
        }
    }
}

#[derive(Debug)]
pub enum PolicyError {
    Io(io::Error),
    Yaml { path: String, message: String },
    InvalidProfile(String),
    ComposePatch(String),
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Yaml { path, message } => write!(f, "{path}: {message}"),
            Self::InvalidProfile(p) => {
                write!(
                    f,
                    "unknown policy profile {p:?}; expected \"default\" or \"ha\""
                )
            }
            Self::ComposePatch(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for PolicyError {}

impl From<io::Error> for PolicyError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

pub fn default_allowed_devices() -> Vec<String> {
    let mut devices = vec!["/dev/net/tun".to_owned()];
    for n in 128..136 {
        devices.push(format!("/dev/dri/renderD{n}"));
    }
    devices.push("/dev/kfd".to_owned());
    for family in ["USB", "ACM"] {
        for n in 0..10 {
            devices.push(format!("/dev/tty{family}{n}"));
        }
    }
    devices
}

/// Extract the deduplicated list of allowed exec commands from embedded catalog YAMLs.
pub fn catalog_commands() -> Result<Vec<Vec<String>>, PolicyError> {
    extract_commands(
        EMBEDDED_SERVICE_YAMLS
            .iter()
            .map(|(name, text)| ((*name).to_owned(), (*text).to_owned())),
    )
}

/// Extract the deduplicated list of allowed exec commands from a `services/` directory on disk.
pub fn catalog_commands_from_dir(services_dir: &Path) -> Result<Vec<Vec<String>>, PolicyError> {
    let mut paths = Vec::new();
    collect_yaml_files(services_dir, &mut paths)?;
    paths.sort();

    let mut items = Vec::with_capacity(paths.len());
    for path in paths {
        let text = fs::read_to_string(&path)?;
        items.push((path.display().to_string(), text));
    }
    extract_commands(items)
}

fn collect_yaml_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_yaml_files(&path, out)?;
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && !name.starts_with('_')
            && (name.ends_with(".yml") || name.ends_with(".yaml"))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn extract_commands(
    entries: impl IntoIterator<Item = (String, String)>,
) -> Result<Vec<Vec<String>>, PolicyError> {
    let mut found: Vec<Vec<String>> = [
        TUNNEL_READY_COMMAND,
        TUNNEL_TRIPPED_COMMAND,
        TUNNEL_PROBE_COMMAND,
    ]
    .iter()
    .map(|argv| argv.iter().map(|&arg| arg.to_owned()).collect())
    .collect();

    for (path, text) in entries {
        let doc: serde_norway::Value =
            serde_norway::from_str(&text).map_err(|err| PolicyError::Yaml {
                path: path.clone(),
                message: err.to_string(),
            })?;
        let Some(map) = doc.as_mapping() else {
            continue;
        };

        let collector = map.get("collector").and_then(|v| v.as_mapping());
        let payout = map.get("payout").and_then(|v| v.as_mapping());
        let docker = map.get("docker").and_then(|v| v.as_mapping());

        let readers = [
            collector.and_then(|m| m.get("node_read")),
            payout.and_then(|m| m.get("address_read")),
            map.get("node_read"),
        ];
        for reader in readers.into_iter().flatten() {
            if let Some(cmd) = extract_command_list(reader) {
                found.push(cmd);
            }
        }
        if let Some(probe) = docker.and_then(|m| m.get("health_probe"))
            && let Some(cmd) = extract_command_list(probe)
        {
            found.push(cmd);
        }
        if let Some(chain) = docker
            .and_then(|m| m.get("node_firewall"))
            .and_then(|v| v.as_mapping())
            .and_then(|m| m.get("chain"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            found.push(vec![
                "sh".to_owned(),
                "-c".to_owned(),
                CHAIN_READ.replace("{chain}", chain),
            ]);
        }
    }

    let mut unique = Vec::new();
    for argv in found {
        if !unique.contains(&argv) {
            unique.push(argv);
        }
    }
    Ok(unique)
}

fn extract_command_list(value: &serde_norway::Value) -> Option<Vec<String>> {
    let seq = value.as_mapping()?.get("command")?.as_sequence()?;
    let mut argv = Vec::with_capacity(seq.len());
    for item in seq {
        argv.push(yaml_scalar_to_string(item));
    }
    Some(argv)
}

fn yaml_scalar_to_string(value: &serde_norway::Value) -> String {
    match value {
        serde_norway::Value::String(s) => s.clone(),
        serde_norway::Value::Number(n) => n.to_string(),
        serde_norway::Value::Bool(b) => {
            if *b {
                "True".to_owned()
            } else {
                "False".to_owned()
            }
        }
        serde_norway::Value::Null => "None".to_owned(),
        other => format!("{other:?}"),
    }
}

/// Format an argv slice identically to Python's `json.dumps(argv)` (comma + space).
fn format_python_json_array(argv: &[String]) -> String {
    let parts: Vec<String> = argv
        .iter()
        .map(|s| serde_json::to_string(s).expect("string serialization cannot fail"))
        .collect();
    format!("[{}]", parts.join(", "))
}

fn render_policy_from_commands(commands: &[Vec<String>], profile: Profile) -> String {
    // Browser desktops are not offered on Home Assistant, so its policy grants neither the
    // relay nor the browser's seccomp profile.
    let (viewer, seccomp) = match profile {
        Profile::Default => (
            Some(BROWSER_VIEWER_COMMAND.iter().map(|&arg| arg.to_owned()).collect::<Vec<String>>()),
            format!(
                "    # `false` lets the list below decide; unconfined is not on it, so it stays refused.
    deny_unconfined_seccomp: false
    # The last one is the browser container's, compared byte for byte. The worker
    # refuses it for every other container.
    allowed_seccomp_profiles: [default, builtin, '{BROWSER_SECCOMP_PROFILE}']"
            ),
        ),
        Profile::Ha => (None, "    deny_unconfined_seccomp: true".to_owned()),
    };
    let commands_yaml = commands
        .iter()
        .chain(&viewer)
        .map(|argv| format!("      - {}", format_python_json_array(argv)))
        .collect::<Vec<_>>()
        .join("\n");

    let mut rule_lines: Vec<String> = ALLOWED_CALLS
        .iter()
        .map(|(m, p)| format!(r#"  - {{match: {{method: {m}, path: "{p}"}}, action: allow}}"#))
        .collect();
    rule_lines.push(format!(
        r#"  - {{match: {{method: "*", path: "/**"}}, action: deny, reason: "{DENY_REASON}"}}"#
    ));
    let rules_yaml = rule_lines.join("\n");

    let capabilities = ALLOWED_CAPABILITIES.join(", ");
    let runtimes = ALLOWED_RUNTIMES.join(", ");
    let (socket_gid, devices, device_requests) = match profile {
        Profile::Default => (
            DEFAULT_SOCKET_GID,
            default_allowed_devices().join(", "),
            ALLOWED_DEVICE_REQUESTS.join(", "),
        ),
        Profile::Ha => (HA_SOCKET_GID, HA_ALLOWED_DEVICES.join(", "), String::new()),
    };

    format!(
        "\
listen:
  socket: /run/cashpilot-docker/docker.sock
  # The worker runs as uid/gid 1000 (Dockerfile.worker). The proxy runs as
  # root with no capabilities and joins group 1000, so it can hand the socket
  # to that group without asking for the host's docker group id.
  socket_mode: \"0660\"
  socket_gid: {socket_gid}
upstream:
  socket: /var/run/docker.sock
  # Image pulls and container waits take minutes; the default cuts them at 60 s.
  request_timeout: \"off\"
log:
  level: info
  format: json
  # One line per call, refusals included: docker logs cashpilot-socket-proxy
  # shows what was refused and why. The compose file caps the log's size.
  access_log: true
health:
  enabled: false
# The worker reads its own containers' logs and files (backups, the update check).
insecure_allow_read_exfiltration: true
response:
  # A refusal carries the rule's reason, which the worker shows to you.
  deny_verbosity: verbose
  # The worker reads Env, Mounts and IPAM back (recreates, the isolation check).
  redact_container_env: false
  redact_mount_paths: false
  redact_network_topology: false
request_body:
  container_create:
    allow_privileged: false
    # The LAN fence helper and the isolation check's control probe run on the
    # host network; no earner does (the worker refuses it for every catalog
    # service, and the catalog refuses it to any service with NET_ADMIN).
    allow_host_network: true
    allow_host_pid: false
    allow_host_ipc: false
    allow_host_userns: false
    allow_host_cgroupns: false
    allowed_capabilities: [{capabilities}]
    allowed_devices: [{devices}]
    allowed_device_requests: [{device_requests}]
    allowed_runtimes: [{runtimes}]
    allow_sysctls: true               # the tunnel sidecar turns IPv6 off in its own namespace
    require_no_new_privileges: true
{seccomp}
    deny_unconfined_apparmor: true
    deny_unconfined_system_paths: true
    # Host folders containers may bind come from CASHPILOT_COMPOSE_DIR and
    # CASHPILOT_PROXY_BIND_MOUNTS, through the proxy service's environment.
    allowed_bind_mounts: []
  container_remove:
    allow_force: true
    allow_remove_volumes: true
  container_archive:
    # The only folder the worker writes into a container: the tunnel sidecar's
    # proxy settings, an earner's secrets and a browser's extension list.
    allowed_paths: [{WRITE_DIR}]
    allow_setid: false
    allow_device_nodes: false
    allow_escaping_links: false
  exec:
    allow_privileged: false
    allow_root_user: true
    # The worker's exec calls send no environment. This name is never sent,
    # so any Env entry (PATH, LD_PRELOAD) is refused.
    allowed_env_vars: [CASHPILOT_EXEC_SENDS_NO_ENV]
    allowed_commands:
{commands_yaml}
  image_pull:
    allow_all_registries: true        # catalog and custom services come from many registries
  network:
    # The LAN fence (app/lan_fence.py) creates its bridge with three driver
    # options (interface name, no masquerade, no inter-container traffic) and
    # moves an earner across with a forced disconnect. Custom drivers, swarm
    # scope, custom IPAM and endpoint settings stay refused.
    allow_driver_options: true
    allow_disconnect_force: true
  volume:
    # Plain local volumes only: driver options could point one at a host folder.
    allow_custom_drivers: false
    allow_driver_opts: false
# The worker sees and touches only what carries the owner label below: what
# it created through this proxy, and what app/owner_migrate.py labelled. The
# UI's container and its data volume never carry it.
ownership:
  owner: {OWNER}
  label_key: {OWNER_LABEL}
  # Images carry no owner: one pulled for an earner is shared with the host.
  allow_unowned_images: true
  allow_cross_owner_namespace_sharing: false
rules:
{rules_yaml}
"
    )
}

/// Render the policy YAML from the embedded catalog.
pub fn policy(profile: Profile) -> Result<String, PolicyError> {
    let commands = catalog_commands()?;
    Ok(render_policy_from_commands(&commands, profile))
}

/// Render the policy YAML from a `services/` directory on disk.
pub fn policy_from_dir(services_dir: &Path, profile: Profile) -> Result<String, PolicyError> {
    let commands = catalog_commands_from_dir(services_dir)?;
    Ok(render_policy_from_commands(&commands, profile))
}

/// Compute the 16-hex-char SHA-256 fingerprint of a rendered default policy.
pub fn digest_of(policy_yaml: &str) -> String {
    let hash = Sha256::digest(policy_yaml.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &hash[..8] {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Return the 16-hex-char SHA-256 fingerprint of the embedded release policy.
///
/// Always hashes `Profile::Default`, matching `app.socket_policy.digest()` and
/// `cashpilotclub-ha-addons/cashpilotclub/render_policy.py`.
pub fn digest() -> Result<String, PolicyError> {
    Ok(digest_of(&policy(Profile::Default)?))
}

/// Render the indented inline compose block with `$` doubled `2^passes` times.
pub fn compose_block(passes: u32) -> Result<String, PolicyError> {
    let raw = policy(Profile::Default)?;
    let mut body = String::with_capacity(raw.len() + 1024);
    for line in raw.lines() {
        if line.is_empty() {
            body.push('\n');
        } else {
            body.push_str("      ");
            body.push_str(line);
            body.push('\n');
        }
    }
    let dollars = "$".repeat(1usize << passes);
    Ok(format!(
        "{BEGIN_MARKER}{}{END_MARKER}",
        body.replace('$', &dollars)
    ))
}

/// Patch a legacy 3.x compose file on stdin with the embedded policy and digest.
pub fn patch_compose(text: &str, passes: Option<u32>) -> Result<String, PolicyError> {
    // The embedded markers and rendered policy use LF. Preserve the input's
    // line endings when patching a Windows checkout of the legacy installer.
    if text.contains("\r\n") {
        let patched = patch_compose_lf(&text.replace("\r\n", "\n"), passes)?;
        return Ok(patched.replace('\n', "\r\n"));
    }
    patch_compose_lf(text, passes)
}

fn patch_compose_lf(text: &str, passes: Option<u32>) -> Result<String, PolicyError> {
    let passes = match passes {
        Some(p @ (1 | 2)) => p,
        Some(other) => {
            return Err(PolicyError::ComposePatch(format!(
                "unsupported --passes value {other}; expected 1 or 2"
            )));
        }
        None => {
            let start = text.find(BEGIN_MARKER);
            let end = text.find(END_MARKER);
            let block = match (start, end) {
                (Some(s), Some(e)) if e >= s => &text[s..e],
                _ => "",
            };
            if block.contains("$$$$") {
                2
            } else if block.contains("$$") || start.is_none() {
                1
            } else {
                return Err(PolicyError::ComposePatch(
                    "the policy block has no $ to tell how often the file is interpolated: \
                     run again with --passes 1 (Compose) or --passes 2 (a CasaOS store template)"
                        .to_owned(),
                ));
            }
        }
    };

    let proxy_anchor =
        Regex::new(r"(?m)^( *)- SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS=.*\n")
            .unwrap();
    let digest_re = Regex::new(r"(?m)^( *- CASHPILOT_PROXY_POLICY=)[^\s#]*").unwrap();

    let anchors: Vec<_> = proxy_anchor.captures_iter(text).collect();
    if anchors.is_empty() {
        return Err(PolicyError::ComposePatch(
            "compose file has no socket proxy environment to give the policy's fingerprint"
                .to_owned(),
        ));
    }
    if anchors.len() > 1 {
        return Err(PolicyError::ComposePatch(
            "more than one service sets the proxy's bind mounts, so the filter cannot tell which \
             is cashpilot-socket-proxy; add its CASHPILOT_PROXY_POLICY line by hand"
                .to_owned(),
        ));
    }

    let anchor = &anchors[0];
    let full = anchor.get(0).unwrap();
    let indent = anchor.get(1).unwrap().as_str();

    let mut updated = text.to_owned();
    let env_slice = env_list_around(&updated, full.start(), indent);
    if !digest_re.is_match(&env_slice) {
        let insertion = format!(
            "{indent}# The policy's fingerprint. Compose does not recreate a container when\n\
             {indent}# only its config's content changes, so this line is what makes\n\
             {indent}# `docker compose up -d` restart the proxy on a new policy.\n\
             {indent}- CASHPILOT_PROXY_POLICY=0\n"
        );
        updated.insert_str(full.end(), &insertion);
    }

    let start = updated.find(BEGIN_MARKER).ok_or_else(|| {
        PolicyError::ComposePatch("compose file has no socket proxy policy markers".to_owned())
    })?;
    let end = updated.find(END_MARKER).ok_or_else(|| {
        PolicyError::ComposePatch("compose file has no socket proxy policy markers".to_owned())
    })?;
    if end < start {
        return Err(PolicyError::ComposePatch(
            "compose file has no socket proxy policy markers".to_owned(),
        ));
    }
    if !digest_re.is_match(&updated) {
        return Err(PolicyError::ComposePatch(
            "compose file gives the worker no CASHPILOT_PROXY_POLICY".to_owned(),
        ));
    }

    let block = compose_block(passes)?;
    let fingerprint = digest()?;
    let mut replaced = String::with_capacity(updated.len() + block.len());
    replaced.push_str(&updated[..start]);
    replaced.push_str(&block);
    replaced.push_str(&updated[end + END_MARKER.len()..]);

    let result = digest_re
        .replace_all(&replaced, |caps: &regex::Captures<'_>| {
            format!("{}{fingerprint}", &caps[1])
        })
        .into_owned();
    Ok(result)
}

fn env_list_around(text: &str, at: usize, indent: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut offsets = Vec::with_capacity(lines.len());
    let mut pos = 0usize;
    for line in &lines {
        offsets.push(pos);
        pos += line.len();
    }
    let here = offsets
        .iter()
        .enumerate()
        .rev()
        .find(|(_, o)| **o <= at)
        .map(|(i, _)| i)
        .unwrap_or(0);

    let part_of = |line: &str| {
        line.starts_with(indent)
            && (line[indent.len()..].starts_with("- ") || line[indent.len()..].starts_with('#'))
    };

    let mut lo = here;
    let mut j = here;
    while j > 0 {
        j -= 1;
        if part_of(lines[j]) {
            lo = j;
        } else if !lines[j].trim().is_empty() {
            break;
        }
    }

    let mut hi = here;
    let mut j = here + 1;
    while j < lines.len() {
        if part_of(lines[j]) {
            hi = j;
        } else if !lines[j].trim().is_empty() {
            break;
        }
        j += 1;
    }

    lines[lo..=hi].concat()
}

/// Marker written to `/run/cashpilot-docker/policy.digest` whenever the running
/// policy cannot be proven to be the unmodified baked release policy.
pub const CUSTOM_POLICY_MARKER: &str = "custom policy";

fn atomic_write_marker(path: &Path, content: &str) -> io::Result<()> {
    use std::{
        fs::OpenOptions,
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("policy.digest");
    let tmp = parent.join(format!(".{file_name}.{pid}.{nanos:x}.{seq}.tmp"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644).custom_flags(libc::O_NOFOLLOW);
    }

    let write_res = (|| -> io::Result<()> {
        let mut file = opts.open(&tmp)?;
        file.write_all(format!("{content}\n").as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o644))?;
        }
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Atomically write the policy digest to `path` (e.g. `/run/cashpilot-docker/policy.digest`).
///
/// Uses `create_new` + `O_NOFOLLOW` with a unique temp filename, `fsync`s the
/// file, atomically renames it into place (replacing any existing entry without
/// following symlinks), and `fsync`s the parent directory.
pub fn write_digest_file(path: &Path, digest: &str) -> io::Result<()> {
    let trimmed = digest.trim();
    if trimmed.len() != 16 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid policy digest {trimmed:?}"),
        ));
    }
    atomic_write_marker(path, trimmed)
}

/// Atomically record `"custom policy"` at `path`, overwriting any stale baked
/// digest whenever the running policy is not proven to be the baked one.
pub fn write_custom_policy_marker(path: &Path) -> io::Result<()> {
    atomic_write_marker(path, CUSTOM_POLICY_MARKER)
}

/// Read the proxy's policy digest file, returning `Ok(None)` when absent.
pub fn read_digest_file(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(content) => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Compare the digest written by the socket proxy with the worker's expected digest.
pub fn digest_matches(path: &Path, expected: &str) -> io::Result<bool> {
    Ok(read_digest_file(path)?.as_deref() == Some(expected.trim()))
}
