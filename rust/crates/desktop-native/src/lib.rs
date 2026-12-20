//! Native-process earners and the `cashpilot-env` secret shim.
//!
//! `state.json` deliberately keeps the Go 4.0 shape. In particular, environment
//! values are plaintext under `entries.{slug}.env` as `K=V` records.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};

pub const MAX_SECRET_FILE: usize = 1 << 20;
pub const MAX_SECRET_VARS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretVar {
    pub name: String,
    pub value: String,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}

/// Parses the NUL-terminated file used by Go `internal/secretshim.Parse`.
/// Go reference: internal/secretshim/secretshim.go:41-68.
pub fn parse_secret_env(data: &[u8]) -> Result<Vec<SecretVar>, String> {
    if data.len() > MAX_SECRET_FILE {
        return Err("the env file is too large".into());
    }
    if data.is_empty() {
        return Ok(Vec::new());
    }
    if data.last() != Some(&0) {
        return Err("the env file does not end in a NUL byte".into());
    }
    let records = data[..data.len() - 1]
        .split(|b| *b == 0)
        .collect::<Vec<_>>();
    if records.len() > MAX_SECRET_VARS {
        return Err("the env file holds too many variables".into());
    }
    records
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            let Some(eq) = r.iter().position(|b| *b == b'=') else {
                return Err(format!(
                    "record {} of the env file is not NAME=value",
                    i + 1
                ));
            };
            let name = std::str::from_utf8(&r[..eq])
                .map_err(|_| format!("record {} of the env file is not NAME=value", i + 1))?;
            let value = std::str::from_utf8(&r[eq + 1..])
                .map_err(|_| format!("record {} of the env file is not NAME=value", i + 1))?;
            if !valid_name(name) {
                return Err(format!(
                    "record {} of the env file is not NAME=value",
                    i + 1
                ));
            }
            Ok(SecretVar {
                name: name.into(),
                value: value.into(),
            })
        })
        .collect()
}

pub fn encode_secret_env(vars: &[SecretVar]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in vars {
        out.extend_from_slice(v.name.as_bytes());
        out.push(b'=');
        out.extend_from_slice(v.value.as_bytes());
        out.push(0);
    }
    out
}

/// One-pass `${NAME}` expansion. A value inserted into the output is never scanned again.
pub fn expand_argument(arg: &str, vars: &[SecretVar]) -> String {
    let values: BTreeMap<&str, &str> = vars
        .iter()
        .map(|v| (v.name.as_str(), v.value.as_str()))
        .collect();
    let bytes = arg.as_bytes();
    let mut out = String::with_capacity(arg.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 2 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(rel) = bytes[i + 2..].iter().position(|b| *b == b'}') {
                let end = i + 2 + rel;
                if let Ok(k) = std::str::from_utf8(&bytes[i + 2..end]) {
                    if let Some(v) = values.get(k) {
                        out.push_str(v);
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NativeEntry {
    pub slug: String,
    #[serde(default)]
    pub pid: i32,
    #[serde(rename = "binPath", default)]
    pub bin_path: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Go's 4.0 plaintext shape. This field is intentionally not encrypted.
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub archive: String,
    #[serde(rename = "firewallBlock", default)]
    pub firewall_block: Vec<String>,
    #[serde(rename = "exePath", default)]
    pub exe_path: String,
    #[serde(rename = "createTime", default)]
    pub create_time: i64,
    #[serde(rename = "startedAt", default)]
    pub started_at: String,
    #[serde(default = "default_desired")]
    pub desired: String,
}
fn default_desired() -> String {
    "stopped".into()
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NativeState {
    #[serde(default)]
    pub entries: BTreeMap<String, NativeEntry>,
}

#[derive(Clone, Debug)]
/// Go reference: internal/runtime/native.go:1451-1520.
pub struct StateStore {
    path: PathBuf,
}
impl StateStore {
    pub fn new(app_dir: impl AsRef<Path>) -> Self {
        Self {
            path: app_dir.as_ref().join("native").join("state.json"),
        }
    }
    pub fn from_path(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().into(),
        }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn read(&self) -> io::Result<NativeState> {
        match fs::read(&self.path) {
            Ok(bytes) => {
                if bytes.iter().all(|b| b.is_ascii_whitespace()) || bytes == b"null" {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "native state is null",
                    ));
                }
                serde_json::from_slice(&bytes)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(NativeState::default()),
            Err(e) => Err(e),
        }
    }
    pub fn write(&self, state: &NativeState) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
        }
        let raw = serde_json::to_vec_pretty(state).map_err(io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, &raw)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(tmp, &self.path)
    }
    pub fn update(&self, f: impl FnOnce(&mut NativeState)) -> io::Result<()> {
        let mut s = self.read()?;
        f(&mut s);
        self.write(&s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeError {
    Io(String),
    Invalid(String),
    NotFound(String),
    NotRunning(String),
    HashMismatch,
}
impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for NativeError {}
impl From<io::Error> for NativeError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// Process supervisor. Deploy and start are fail-closed and persist desired state
/// before returning, so an interrupted app restart can recover deterministically.
/// Go reference: internal/runtime/native.go:323-481.
pub struct NativeSupervisor {
    store: StateStore,
    children: Arc<Mutex<BTreeMap<String, Child>>>,
}
impl NativeSupervisor {
    pub fn new(app_dir: impl AsRef<Path>) -> Self {
        Self {
            store: StateStore::new(app_dir),
            children: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }
    pub fn store(&self) -> &StateStore {
        &self.store
    }
    pub fn deploy(
        &self,
        slug: &str,
        program: impl AsRef<Path>,
        args: &[String],
        env: &[SecretVar],
    ) -> Result<(), NativeError> {
        if slug.trim().is_empty() || !valid_name(slug.replace('-', "_").as_str()) {
            return Err(NativeError::Invalid("invalid slug".into()));
        }
        let path = program.as_ref();
        if !path.is_file() {
            return Err(NativeError::NotFound(path.display().to_string()));
        }
        let env_records = env
            .iter()
            .map(|v| format!("{}={}", v.name, v.value))
            .collect::<Vec<_>>();
        self.store.update(|s| {
            s.entries.insert(
                slug.into(),
                NativeEntry {
                    slug: slug.into(),
                    bin_path: path.display().to_string(),
                    args: args.to_vec(),
                    env: env_records,
                    desired: "stopped".into(),
                    ..Default::default()
                },
            );
        })?;
        Ok(())
    }
    pub fn start(&self, slug: &str) -> Result<i32, NativeError> {
        let state = self.store.read()?;
        let entry = state
            .entries
            .get(slug)
            .ok_or_else(|| NativeError::NotFound(slug.into()))?
            .clone();
        if entry.bin_path.is_empty() {
            return Err(NativeError::Invalid("native binary is missing".into()));
        }
        let vars = parse_env_records(&entry.env)?;
        let mut cmd = Command::new(&entry.bin_path);
        cmd.args(entry.args.iter().map(|a| expand_argument(a, &vars)))
            .envs(vars.iter().map(|v| (&v.name, &v.value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd.spawn().map_err(|e| NativeError::Io(e.to_string()))?;
        let pid = child.id() as i32;
        self.children.lock().unwrap().insert(slug.into(), child);
        self.store.update(|s| {
            if let Some(e) = s.entries.get_mut(slug) {
                e.pid = pid;
                e.desired = "running".into();
                e.started_at = unix_timestamp().to_string();
            }
        })?;
        Ok(pid)
    }
    pub fn stop(&self, slug: &str) -> Result<(), NativeError> {
        if let Some(mut c) = self.children.lock().unwrap().remove(slug) {
            c.kill().map_err(|e| NativeError::Io(e.to_string()))?;
            let _ = c.wait();
        }
        self.store.update(|s| {
            if let Some(e) = s.entries.get_mut(slug) {
                e.pid = 0;
                e.desired = "stopped".into();
            }
        })?;
        Ok(())
    }
    pub fn remove(&self, slug: &str) -> Result<(), NativeError> {
        let _ = self.stop(slug);
        self.store.update(|s| {
            s.entries.remove(slug);
        })?;
        Ok(())
    }
}
fn parse_env_records(records: &[String]) -> Result<Vec<SecretVar>, NativeError> {
    records
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let Some(eq) = r.find('=') else {
                return Err(NativeError::Invalid(format!(
                    "env record {} is invalid",
                    i + 1
                )));
            };
            let n = &r[..eq];
            if !valid_name(n) {
                return Err(NativeError::Invalid(format!(
                    "env record {} is invalid",
                    i + 1
                )));
            };
            Ok(SecretVar {
                name: n.into(),
                value: r[eq + 1..].into(),
            })
        })
        .collect()
}
fn unix_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}
pub fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), NativeError> {
    if expected.len() != 64
        || !expected.bytes().all(|b| b.is_ascii_hexdigit())
        || !sha256_hex(bytes).eq_ignore_ascii_case(expected)
    {
        Err(NativeError::HashMismatch)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn go_secret_vectors() {
        let a = encode_secret_env(&[
            SecretVar {
                name: "A".into(),
                value: "1".into(),
            },
            SecretVar {
                name: "B_2".into(),
                value: "x=y".into(),
            },
        ]);
        assert_eq!(parse_secret_env(&a).unwrap().len(), 2);
        assert_eq!(
            expand_argument("--x=${A}!", &parse_secret_env(&a).unwrap()),
            "--x=1!"
        );
        assert_eq!(
            expand_argument(
                "${A}${A}",
                &[SecretVar {
                    name: "A".into(),
                    value: "${A}".into()
                }]
            ),
            "${A}${A}"
        );
    }
    #[test]
    fn state_shape_is_go_plaintext() {
        let d = tempdir().unwrap();
        let st = StateStore::new(d.path());
        st.update(|s| {
            s.entries.insert(
                "demo".into(),
                NativeEntry {
                    slug: "demo".into(),
                    env: vec!["K=V".into()],
                    ..Default::default()
                },
            );
        })
        .unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(st.path()).unwrap()).unwrap();
        assert_eq!(v["entries"]["demo"]["env"][0], "K=V");
    }
    #[test]
    fn hash_rejects_wrong() {
        assert!(verify_sha256(b"x", &"0".repeat(64)).is_err());
    }
}
