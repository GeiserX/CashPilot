//! The browser container: the body that creates it, the check that a running one is still
//! that container, and the scorecard. It makes no Docker call: the worker sends the bodies.
#![forbid(unsafe_code)]

mod drift;
mod scorecard;

pub use drift::{Drift, drift};
pub use scorecard::{Observed, scorecard};

use cashpilot_desktop_instances::{ExtensionId, InstanceId};
use cashpilot_socket_policy::{BROWSER_SECCOMP_PROFILE, WRITE_DIR};
use serde_json::{Value, json};

pub const IMAGE_REPO: &str = "drumsergio/cashpilot-browser-chrome";
pub const LABEL_BROWSER: &str = "cashpilot.browser";
/// The image label that holds Chrome's version.
pub const LABEL_CHROME_VERSION: &str = "io.cashpilot.chrome-version";
/// The user of the browser and of everything that runs in its container. Never root.
pub const USER: &str = "1000:1000";
pub const PROFILE_DIR: &str = "/data/profile";
/// Gate 0 ran the browser with this much, and no swap on top.
pub const MIN_MEMORY_MB: u32 = 850;

/// The image's own start command, said again in the body so that [`drift`] can compare it.
const ENTRYPOINT: [&str; 3] = ["/usr/bin/tini", "--", "/usr/local/bin/cashpilot-browser"];
const EXTENSIONS_FILE: &str = "extensions-policy.json";
const WEB_STORE: &str = "https://clients2.google.com/service/update2/crx";
const TMPFS: [(&str, &str); 4] = [
    ("/tmp", "rw,noexec,nosuid,nodev,size=256m,mode=1777"),
    (
        "/tmp/browser-cache",
        "rw,noexec,nosuid,nodev,size=256m,mode=0700,uid=1000,gid=1000",
    ),
    (
        "/data/home",
        "rw,noexec,nosuid,nodev,size=64m,mode=0700,uid=1000,gid=1000",
    ),
    (
        "/run/cashpilot/vnc",
        "rw,noexec,nosuid,nodev,size=4m,mode=0700,uid=1000,gid=1000",
    ),
];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpecError {
    #[error("a browser runs only behind the fence or inside a tunnel, not on the {0:?} network")]
    Network(String),
    #[error("a start page must be an https address without a user name or password")]
    StartUrl,
    #[error("a browser needs at least {MIN_MEMORY_MB} MB of memory")]
    Memory,
    #[error("only a browser container may use its own system call filter")]
    BrowserProfileElsewhere,
    #[error("the request to Docker names {0} twice, in different case")]
    NamedTwice(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Network {
    /// The fenced bridge, by name.
    Fenced { name: String, dns: Vec<String> },
    /// Inside the tunnel sidecar's network. Pass the sidecar's full container id: a new
    /// sidecar then shows up as drift, and the browser is created again.
    Tunnel { container_id: String },
}

impl Network {
    fn mode(&self) -> Result<String, SpecError> {
        match self {
            Self::Fenced { name, .. } => {
                let refused = matches!(name.as_str(), "" | "host" | "none" | "bridge" | "default")
                    || name.contains(':');
                if refused {
                    return Err(SpecError::Network(name.clone()));
                }
                Ok(name.clone())
            }
            Self::Tunnel { container_id } => {
                if container_id.len() != 64 || !container_id.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(SpecError::Network(format!("container:{container_id}")));
                }
                Ok(format!("container:{container_id}"))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserSpec {
    pub id: InstanceId,
    pub image: String,
    pub network: Network,
    pub memory_mb: u32,
    pub start_url: Option<String>,
}

pub fn container_name(id: &InstanceId) -> String {
    format!("cashpilot-browser-{id}")
}

/// The volume with the logins. Only a delete that names it removes it.
pub fn profile_volume(id: &InstanceId) -> String {
    format!("cashpilot-browser-profile-{id}")
}

/// The body for `POST /containers/create?name=<container_name>`.
///
/// Create [`profile_volume`] and the fenced network first, through the same socket proxy. The
/// proxy refuses a container that names a volume or a network the worker does not own, so Docker
/// never gets to make the volume by itself.
pub fn create_body(spec: &BrowserSpec) -> Result<Value, SpecError> {
    if spec.memory_mb < MIN_MEMORY_MB {
        return Err(SpecError::Memory);
    }
    let memory = u64::from(spec.memory_mb) << 20;
    let mut host = json!({
        "NetworkMode": spec.network.mode()?,
        "IpcMode": "private",
        "CapDrop": ["ALL"],
        "SecurityOpt": ["no-new-privileges:true", format!("seccomp={BROWSER_SECCOMP_PROFILE}")],
        "Privileged": false,
        "ReadonlyRootfs": true,
        "PidsLimit": 512,
        "ShmSize": 1_u64 << 30,
        "Memory": memory,
        "MemorySwap": memory,
        "Tmpfs": TMPFS.into_iter().collect::<std::collections::BTreeMap<_, _>>(),
        "Mounts": [
            {"Type": "volume", "Source": profile_volume(&spec.id), "Target": PROFILE_DIR},
            {"Type": "volume", "Target": WRITE_DIR},
        ],
        "RestartPolicy": {"Name": "no"},
        "LogConfig": {"Type": "json-file", "Config": {"max-size": "1m", "max-file": "2"}},
    });
    if let Network::Fenced { dns, .. } = &spec.network
        && !dns.is_empty()
    {
        host["Dns"] = json!(dns);
    }
    let mut body = json!({
        "Image": spec.image,
        "User": USER,
        "Entrypoint": ENTRYPOINT,
        "Labels": {
            "cashpilot.managed": "true",
            "cashpilot.deployed-by": "worker",
            LABEL_BROWSER: spec.id.to_string(),
        },
        "HostConfig": host,
    });
    if let Some(url) = &spec.start_url {
        body["Env"] = json!([format!("START_URL={}", start_url(url)?)]);
    }
    Ok(body)
}

fn start_url(raw: &str) -> Result<String, SpecError> {
    let url = url::Url::parse(raw).map_err(|_| SpecError::StartUrl)?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(SpecError::StartUrl);
    }
    Ok(url.into())
}

/// Call this on the create body of every container that is not a browser. The socket proxy
/// allows the browser's wider system call filter and cannot tell which image it is for.
pub fn refuse_browser_profile(body: &Value) -> Result<(), SpecError> {
    let host = docker_field(body, "HostConfig")?;
    let options = match host {
        Some(host) => docker_field(host, "SecurityOpt")?,
        None => None,
    };
    let inline = |option: &Value| {
        // Docker takes `=` and the old `:`. A value that is not text is refused as well.
        let Some(text) = option.as_str() else {
            return true;
        };
        text.strip_prefix("seccomp")
            .and_then(|rest| rest.strip_prefix(['=', ':']))
            .is_some_and(|profile| !matches!(profile, "default" | "builtin"))
    };
    match options {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Array(options)) if !options.iter().any(inline) => Ok(()),
        _ => Err(SpecError::BrowserProfileElsewhere),
    }
}

/// The value Docker reads for `name`. Docker takes a key in any case, so two spellings of one
/// key are refused: nobody can say which one counts.
pub fn docker_field<'a>(object: &'a Value, name: &str) -> Result<Option<&'a Value>, SpecError> {
    // Upper case first: Go also folds letters such as `\u{17f}`, an old form of `s`.
    let fold = |key: &str| -> String {
        key.chars()
            .flat_map(char::to_uppercase)
            .flat_map(char::to_lowercase)
            .collect()
    };
    let wanted = fold(name);
    let mut found = object
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| fold(key) == wanted)
        .map(|(_, value)| value);
    match (found.next(), found.next()) {
        (_, Some(_)) => Err(SpecError::NamedTwice(name.to_owned())),
        (one, None) => Ok(one),
    }
}

/// The policy that installs `ids` and removes every other forced extension.
pub fn extensions_policy(ids: &[ExtensionId]) -> String {
    let list: Vec<String> = ids.iter().map(|id| format!("{id};{WEB_STORE}")).collect();
    json!({ "ExtensionInstallForcelist": list }).to_string()
}

/// The archive to put at [`WRITE_DIR`] before every start, also with an empty list. Root owns
/// the file, so the browser can read it and not change it.
pub fn extensions_tar(ids: &[ExtensionId]) -> Vec<u8> {
    let data = extensions_policy(ids).into_bytes();
    let mut header = [0u8; 512];
    header[..EXTENSIONS_FILE.len()].copy_from_slice(EXTENSIONS_FILE.as_bytes());
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].fill(b' ');
    header[156] = b'0';
    header[257..265].copy_from_slice(b"ustar\x0000");
    let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());

    let mut out = header.to_vec();
    out.extend_from_slice(&data);
    out.resize(out.len().next_multiple_of(512) + 1024, 0);
    out
}

#[cfg(test)]
mod tests;
