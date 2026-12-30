//! A wallet seed kept in a file in the service's own data volume, and nowhere else.
//!
//! Ports Go `internal/runtime/seedfile.go` (`prepareWallet`, `undoWallet`,
//! `restoreSeedFile`, `createFileHelper`, `readContainerFile`, `parseSeedFile`,
//! `secretFileTar`) and the phrase checks of `internal/siaseed/siaseed.go`
//! (`Normalize`, `Problem`).
//!
//! Sia's hostd reads its seed phrase from `hostd.yml` in its data volume. The phrase is
//! the wallet, so it never goes into a container's environment: the file is read and
//! written through a helper container that mounts the volume and is never started.
//!
//! Nothing here logs a phrase, puts one in an error or a progress line, or keeps one past
//! the call that handles it.
//!
//! Differences from Go:
//! - The words of a new wallet are not in the result of the deploy. The owner reads them with
//!   [`read_words`], when they ask for them.
//! - The container that made a new wallet has its words in its log. When it cannot be removed,
//!   the wallet is not used.
//! - Nobody deletes a seed that an earlier Desktop version stored (Go `forgetStoredSeed`). It
//!   stays, encrypted, which loses nothing.

use crate::LABEL_SERVICE;
use crate::api::{
    check_status, container_name, demux_docker_logs, encode_seg, inspect_raw, is_desktop_container,
    map_transport_err,
};
use crate::session::EngineSession;
use crate::transport::DEFAULT_REQUEST_TIMEOUT;
use bytes::Bytes;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{ContainerError, MountSpec, WalletFile, WalletReport, WalletWords};
use http::{Method, StatusCode};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

use cashpilot_wallet_seed::{NOT_ROOT, add_phrase};
pub use cashpilot_wallet_seed::{SIA_WORDS, normalize_phrase, phrase_problem};

/// Internal label hint naming the env item whose seed lives in a file, and that file.
pub const LABEL_SEED_FILE_HINT: &str = "cashpilot.internal.seed_file";
/// Internal label hint with the wallet choice: `keep` (default), `import` or `generate`.
pub const LABEL_WALLET_MODE_HINT: &str = "cashpilot.internal.wallet_mode";
/// Reserved env key carrying a pasted phrase to the engine. Removed before any create.
pub const ENV_WALLET_PHRASE: &str = "CASHPILOT_INTERNAL_WALLET_PHRASE";
/// Reserved env key carrying the phrase Desktop stored before the file existed.
/// Removed before any create.
pub const ENV_WALLET_STORED: &str = "CASHPILOT_INTERNAL_WALLET_STORED";

/// Label on the helper containers (Go `LabelWalletHelper`).
pub const LABEL_WALLET_HELPER: &str = "cashpilot.wallet-helper";

pub const WALLET_GENERATE: &str = "generate";
pub const WALLET_IMPORT: &str = "import";
pub const WALLET_KEEP: &str = "keep";

/// Cap on what is read back from the file (Go `maxSeedFileBytes`, 64 KiB).
const MAX_SEED_FILE_BYTES: usize = 64 << 10;
/// How long the image may take to make a wallet. It only prints two lines.
const GENERATE_TIMEOUT: Duration = Duration::from_secs(60);

/// What `desktop-services` passes about a `seed_file` env item (Go `catalog.SeedFile`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedFileHint {
    /// The env key the seed used to travel in (`HOSTD_WALLET_SEED`).
    pub env_key: String,
    /// Absolute path of the file inside the container (`/data/hostd.yml`).
    pub path: String,
    /// YAML key of the phrase in that file (`recoveryPhrase`).
    pub key: String,
    pub words: usize,
    /// The command of the image that makes a new wallet, and where its output has the words and
    /// the address.
    #[serde(default)]
    pub generate: Vec<String>,
    #[serde(default)]
    pub phrase_pattern: String,
    #[serde(default)]
    pub address_pattern: String,
    /// The chain of the wallet: the address of one on `sia` can be worked out from its words.
    #[serde(default)]
    pub chain: String,
}

impl SeedFileHint {
    /// Go `Service.SeedFileProblem`, the checks a deploy needs.
    pub fn problem(&self) -> Option<String> {
        if !self.path.starts_with('/') || self.path.ends_with('/') || self.path.contains('\\') {
            return Some(format!("path {:?} is not an absolute file path", self.path));
        }
        if self.key.trim().is_empty() {
            return Some("it names no key".to_owned());
        }
        if self.words != SIA_WORDS {
            return Some(format!("only {SIA_WORDS}-word phrases are supported"));
        }
        None
    }

    /// What finds the words and the address in the output of [`Self::generate`]: each pattern has
    /// one group.
    fn patterns(&self) -> Result<(Regex, Regex), ContainerError> {
        let one = |pattern: &str| {
            let re = Regex::new(pattern).ok();
            re.filter(|re| re.captures_len() == 2)
        };
        match (one(&self.phrase_pattern), one(&self.address_pattern)) {
            (Some(phrase), Some(address)) if !self.generate.is_empty() => Ok((phrase, address)),
            _ => Err(wallet_err(say("go.runtime.wallet.patternsBroken", &[]))),
        }
    }

    /// Go `walletAddress`: `""` when it cannot be worked out.
    fn address_of(&self, phrase: &str) -> String {
        if !self.chain.eq_ignore_ascii_case("sia") {
            return String::new();
        }
        cashpilot_desktop_native::siaseed::address(phrase).unwrap_or_default()
    }

    fn folder(&self) -> &str {
        match self.path.rfind('/') {
            Some(0) => "/",
            Some(i) => &self.path[..i],
            None => "",
        }
    }

    fn base(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or("")
    }
}

/// What the wallet step did, kept only for the rest of the deploy.
#[derive(Debug, Default)]
pub struct WalletOutcome {
    pub(crate) report: WalletReport,
    /// The file before this deploy wrote a new or pasted wallet, for undo.
    /// `None` when nothing needs undoing (kept, or moved from the old env or store).
    undo_prior: Option<SeedFile>,
    volume_source: String,
    image: String,
    name: String,
    hint: SeedFileHint,
}

fn wallet_err(message: impl Into<String>) -> ContainerError {
    ContainerError::Failed(message.into())
}

fn check_phrase(phrase: &str, words: usize) -> Result<(), ContainerError> {
    let problem = phrase_problem(phrase, words);
    if problem.is_empty() {
        Ok(())
    } else {
        // Go go.runtime.wallet.badPhrase.
        Err(wallet_err(format!(
            "That seed phrase cannot be used: {problem}. Nothing was deployed."
        )))
    }
}

/// Refuse a request that cannot go ahead before anything is touched (Go
/// `CheckWalletRequest`, `seedfile.go:182-206`).
pub fn check_wallet_request(
    hint: &SeedFileHint,
    mode: &str,
    pasted: &str,
) -> Result<(), ContainerError> {
    if let Some(problem) = hint.problem() {
        return Err(wallet_err(format!(
            "the catalog entry's seed_file is not valid ({problem}), so the wallet cannot be kept safely. Nothing was deployed"
        )));
    }
    match mode {
        WALLET_KEEP | "" => Ok(()),
        WALLET_GENERATE => hint.patterns().map(drop),
        WALLET_IMPORT => {
            if pasted.trim().is_empty() {
                return Err(wallet_err(
                    "Paste the seed phrase of the wallet to use. Nothing was deployed.",
                ));
            }
            check_phrase(pasted, hint.words)
        }
        other => Err(wallet_err(format!(
            "Unknown wallet choice {other:?}. Nothing was deployed."
        ))),
    }
}

// --- tar (one file) ---

/// The mode and the owner of a file. A new one belongs to root, and only root can read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileOwner {
    pub(crate) mode: u64,
    pub(crate) uid: u64,
    pub(crate) gid: u64,
}

impl Default for FileOwner {
    fn default() -> Self {
        Self {
            mode: 0o600,
            uid: 0,
            gid: 0,
        }
    }
}

/// A file as it is in the volume.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SeedFile {
    pub(crate) content: Vec<u8>,
    pub(crate) owner: FileOwner,
}

/// A tar holding one new file (Go `secretFileTar`).
#[cfg(test)]
pub(crate) fn secret_file_tar(name: &str, content: &[u8]) -> Vec<u8> {
    file_tar(name, content, FileOwner::default())
}

/// The largest number that the owner fields of a tar header hold in octal.
const MAX_OCTAL_OWNER: u64 = 0o777_7777;

/// A tar holding one file. An owner that does not fit in the header is written in a PAX
/// header before the file, as Docker does it.
pub(crate) fn file_tar(name: &str, content: &[u8], owner: FileOwner) -> Vec<u8> {
    let mut records = Vec::new();
    for (key, id) in [("uid", owner.uid), ("gid", owner.gid)] {
        if id > MAX_OCTAL_OWNER {
            records.extend(pax_record(key, &id.to_string()));
        }
    }
    let mut out = Vec::with_capacity(content.len() + 3072);
    if !records.is_empty() {
        tar_entry(&mut out, name, b'x', &records, FileOwner::default());
    }
    tar_entry(&mut out, name, b'0', content, owner);
    out.extend_from_slice(&[0u8; 1024]);
    out
}

/// One PAX record, `<length> <key>=<value>\n`. The length counts its own digits.
fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let rest = key.len() + value.len() + 3;
    let mut len = rest;
    while len != rest + len.to_string().len() {
        len = rest + len.to_string().len();
    }
    format!("{len} {key}={value}\n").into_bytes()
}

/// Add one entry and its data, filled up to whole blocks.
fn tar_entry(out: &mut Vec<u8>, name: &str, typeflag: u8, content: &[u8], owner: FileOwner) {
    let mut header = [0u8; 512];
    let name_bytes = name.as_bytes();
    let n = name_bytes.len().min(100);
    header[..n].copy_from_slice(&name_bytes[..n]);
    let octal = |field: &mut [u8], value: u64| {
        let width = field.len() - 1;
        let text = format!("{value:0width$o}");
        field[..width].copy_from_slice(&text.as_bytes()[text.len() - width..]);
        field[width] = 0;
    };
    octal(&mut header[100..108], owner.mode);
    // As in Go: 0 here when the PAX header holds the number.
    let short = |id: u64| if id > MAX_OCTAL_OWNER { 0 } else { id };
    octal(&mut header[108..116], short(owner.uid));
    octal(&mut header[116..124], short(owner.gid));
    octal(&mut header[124..136], content.len() as u64);
    let mtime = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    octal(&mut header[136..148], mtime);
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    header[148..156].copy_from_slice(b"        ");
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let text = format!("{sum:06o}\0 ");
    header[148..156].copy_from_slice(text.as_bytes());

    out.extend_from_slice(&header);
    out.extend_from_slice(content);
    out.resize(out.len().div_ceil(512) * 512, 0);
}

fn parse_octal(field: &[u8]) -> Option<usize> {
    let text: String = field
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return Some(0);
    }
    usize::from_str_radix(text, 8).ok()
}

/// The user or group of a header field: octal, or base-256 when its first bit is set.
fn parse_owner(field: &[u8]) -> Option<u64> {
    if field[0] & 0x80 == 0 {
        return parse_octal(field).map(|n| n as u64);
    }
    // The second bit is the sign.
    if field[0] & 0x40 != 0 {
        return None;
    }
    field.iter().enumerate().try_fold(0u64, |n, (i, &b)| {
        let b = if i == 0 { b & 0x3f } else { b };
        n.checked_mul(256)?.checked_add(u64::from(b))
    })
}

/// The user and the group in the records of a PAX header, `None` when they are not valid.
fn pax_owner(mut records: &[u8]) -> Option<(Option<u64>, Option<u64>)> {
    let (mut uid, mut gid) = (None, None);
    while !records.is_empty() {
        let space = records.iter().position(|&b| b == b' ')?;
        let len: usize = std::str::from_utf8(&records[..space]).ok()?.parse().ok()?;
        let record = records.get(space + 1..len)?.strip_suffix(b"\n")?;
        records = &records[len..];
        let equals = record.iter().position(|&b| b == b'=')?;
        let slot = match &record[..equals] {
            b"uid" => &mut uid,
            b"gid" => &mut gid,
            _ => continue,
        };
        let id = std::str::from_utf8(&record[equals + 1..]).ok()?;
        *slot = Some(id.parse().ok()?);
    }
    Some((uid, gid))
}

/// The first regular file in a tar stream, `None` when it holds none
/// (Go `readContainerFile`, `seedfile.go:568-596`). `None` lets a new wallet be written,
/// so it takes an archive read to its end: one without its end block, cut between two
/// entries, is an error.
pub(crate) fn first_file(raw: &[u8]) -> Result<Option<SeedFile>, String> {
    let mut pos = 0usize;
    // What a PAX header says is about the entry after it.
    let mut pax = (None, None);
    while pos + 512 <= raw.len() {
        let header = &raw[pos..pos + 512];
        if header.iter().all(|&b| b == 0) {
            return Ok(None);
        }
        let size = parse_octal(&header[124..136]).ok_or("the archive is not a valid tar")?;
        let typeflag = header[156];
        let data_start = pos + 512;
        let regular = typeflag == b'0' || typeflag == 0;
        // Go judges the size from the header, before the data, which the 128 KiB cut may
        // leave out (seedfile.go:567).
        if regular && size > MAX_SEED_FILE_BYTES {
            return Err("the file is larger than a wallet file can be".to_owned());
        }
        let data_end = data_start
            .checked_add(size)
            .filter(|&e| e <= raw.len())
            .ok_or("the archive ends early")?;
        if regular {
            return Ok(Some(SeedFile {
                content: raw[data_start..data_end].to_vec(),
                owner: FileOwner {
                    mode: parse_octal(&header[100..108])
                        .map_or(0o600, |mode| mode as u64 & 0o7777),
                    uid: pax
                        .0
                        .or_else(|| parse_owner(&header[108..116]))
                        .unwrap_or_default(),
                    gid: pax
                        .1
                        .or_else(|| parse_owner(&header[116..124]))
                        .unwrap_or_default(),
                },
            }));
        }
        pax = match typeflag {
            b'x' => {
                pax_owner(&raw[data_start..data_end]).ok_or("the archive is not a valid tar")?
            }
            _ => (None, None),
        };
        pos = data_start + size.div_ceil(512) * 512;
    }
    Err("the archive ends early".to_owned())
}

/// The bytes of [`first_file`].
#[cfg(test)]
pub(crate) fn first_regular_file(raw: &[u8]) -> Result<Option<Vec<u8>>, String> {
    Ok(first_file(raw)?.map(|file| file.content))
}

// --- the file ---

/// The phrase under `key` in the file (`""` when absent). A file that is not a YAML mapping
/// is refused rather than overwritten (Go `parseSeedFile`).
pub(crate) fn parse_seed_file(raw: Option<&[u8]>, key: &str) -> Result<String, ContainerError> {
    let Some(raw) = raw.filter(|r| !r.trim_ascii().is_empty()) else {
        return Ok(String::new());
    };
    let not_mapping = || {
        wallet_err(
            "The node's config file is not a YAML mapping, so CashPilotClub did not change it. Fix or remove it, then deploy again. Nothing was deployed.",
        )
    };
    let value: serde_norway::Value = serde_norway::from_slice(raw).map_err(|_| not_mapping())?;
    let map = match value {
        serde_norway::Value::Mapping(m) => m,
        serde_norway::Value::Null => return Ok(String::new()),
        _ => return Err(not_mapping()),
    };
    Ok(map
        .get(key)
        .and_then(serde_norway::Value::as_str)
        .map(normalize_phrase)
        .unwrap_or_default())
}

async fn request(
    session: &EngineSession,
    method: Method,
    path: &str,
    body: Option<Bytes>,
    content_type: Option<&str>,
) -> Result<crate::transport::HttpResponse, ContainerError> {
    session
        .request(method, path, body, content_type, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_transport_err)
}

/// The bytes of the file at `path` in container `id`, `None` when there is none.
pub(crate) async fn read_container_file(
    session: &EngineSession,
    id: &str,
    path: &str,
) -> Result<Option<Vec<u8>>, String> {
    let file = read_seed_file(session, id, path).await?;
    Ok(file.map(|file| file.content))
}

/// The file at `path` in container `id`, `None` when there is none.
async fn read_seed_file(
    session: &EngineSession,
    id: &str,
    path: &str,
) -> Result<Option<SeedFile>, String> {
    let url = format!(
        "/containers/{}/archive?path={}",
        encode_seg(id),
        encode_seg(path)
    );
    // Only the archive's first 128 KiB is kept while it arrives, as Go reads it through
    // `io.LimitReader(res.Content, maxSeedFileBytes*2)` (seedfile.go:555).
    let resp = session
        .request_bounded(
            Method::GET,
            &url,
            DEFAULT_REQUEST_TIMEOUT,
            MAX_SEED_FILE_BYTES * 2,
        )
        .await
        .map_err(|e| map_transport_err(e).to_string())?;
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status.is_success() {
        return Err(format!("Docker answered {}", resp.status));
    }
    first_file(&resp.body)
}

async fn write_container_file(
    session: &EngineSession,
    id: &str,
    folder: &str,
    archive: Vec<u8>,
) -> Result<(), String> {
    let url = format!(
        "/containers/{}/archive?path={}",
        encode_seg(id),
        encode_seg(folder)
    );
    let resp = request(
        session,
        Method::PUT,
        &url,
        Some(Bytes::from(archive)),
        Some("application/x-tar"),
    )
    .await
    .map_err(|e| e.to_string())?;
    check_status(&resp, "write the wallet file").map_err(|e| e.to_string())
}

/// Remove a helper a deploy that died midway left under `name`. Anything else under the
/// name is not ours, and stops the deploy (Go `removeLeftoverHelper`).
async fn remove_leftover_helper(session: &EngineSession, name: &str) -> Result<(), ContainerError> {
    let url = format!("/containers/{}/json", encode_seg(name));
    let resp = request(session, Method::GET, &url, None, None).await?;
    if resp.status == StatusCode::NOT_FOUND {
        return Ok(());
    }
    if !resp.status.is_success() {
        return Err(wallet_err(format!(
            "could not check {name} (Docker answered {}). Nothing was deployed",
            resp.status
        )));
    }
    let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    let helper = v["Config"]["Labels"][LABEL_WALLET_HELPER]
        .as_str()
        .is_some_and(|s| !s.is_empty());
    if !helper {
        return Err(wallet_err(format!(
            "{name} belongs to something else, so the wallet helper cannot use the name. Remove or rename it. Nothing was deployed"
        )));
    }
    if let Some(id) = v["Id"].as_str() {
        remove_helper(session, id).await;
    }
    Ok(())
}

/// Remove a helper with its anonymous volumes; a named volume never goes.
async fn remove_helper(session: &EngineSession, id: &str) {
    let url = format!("/containers/{}?force=1&v=1", encode_seg(id));
    let _ = request(session, Method::DELETE, &url, None, None).await;
}

/// No network, no capabilities, and a log that goes with the container (Go `helperHostConfig`).
fn helper_host_config() -> Value {
    json!({
        "NetworkMode": "none",
        "CapDrop": ["ALL"],
        "SecurityOpt": ["no-new-privileges:true"],
        "LogConfig": { "Type": "json-file" },
        "Memory": 256i64 << 20,
        "PidsLimit": 64
    })
}

/// Whether `printed` can be the address `derived`. Each may be `""`: not known. A prefix, upper
/// case and a checksum that was left out make no difference.
fn same_address(printed: &str, derived: &str) -> bool {
    let plain = printed.trim().to_ascii_lowercase();
    let plain = plain.rsplit(':').next().unwrap_or_default();
    // The last 12 of the 76 characters are the checksum.
    let bare = derived.get(..64).unwrap_or(derived);
    plain.is_empty() || derived.is_empty() || plain == derived || plain == bare
}

/// `key` with the name of a wallet step that failed.
fn step_failed(key: &'static str, why: &str) -> ContainerError {
    wallet_err(say(key, &[("error", why)]))
}

/// The image makes a new wallet, offline, in a container of its own (Go `generateWallet`). The
/// words and the address.
async fn generate_wallet(
    session: &EngineSession,
    image: &str,
    name: &str,
    hint: &SeedFileHint,
) -> Result<(String, String), ContainerError> {
    let patterns = hint.patterns()?;
    remove_leftover_helper(session, name).await?;
    let mut host = helper_host_config();
    // The image keeps its data under a volume. This way it writes nothing to the disk.
    host["Tmpfs"] = json!({ hint.folder(): "size=16m" });
    let body = json!({
        "Image": image,
        "Cmd": hint.generate,
        "Labels": { LABEL_WALLET_HELPER: "generate" },
        "NetworkDisabled": true,
        "Env": ["NVIDIA_VISIBLE_DEVICES=void"],
        "HostConfig": host
    });
    let failed = |e: &str| step_failed("go.runtime.wallet.generate.createFailed", e);
    let url = format!("/containers/create?name={}", encode_seg(name));
    let body = Bytes::from(serde_json::to_vec(&body).unwrap_or_default());
    let resp = request(
        session,
        Method::POST,
        &url,
        Some(body),
        Some("application/json"),
    )
    .await
    .map_err(|e| failed(&e.to_string()))?;
    check_status(&resp, "create the wallet").map_err(|e| failed(&e.to_string()))?;
    let made: Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    // Without its ID there is still its name.
    let id = made["Id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or(name);
    let wallet = run_generator(session, id, hint, &patterns).await;
    // Its log has the words. It is not written into the file before that log is gone.
    let gone = remove_for_sure(session, id).await;
    let wallet = wallet?;
    gone.map_err(|e| step_failed("go.runtime.wallet.generate.unfinished", &e))?;
    Ok(wallet)
}

/// Remove the container `id`, and an error when it can still be there.
async fn remove_for_sure(session: &EngineSession, id: &str) -> Result<(), String> {
    let mut why = String::new();
    for _ in 0..2 {
        remove_helper(session, id).await;
        match inspect_raw(session, id).await {
            Err(ContainerError::NotFound(_)) => return Ok(()),
            Ok(_) => why = format!("Docker did not remove {id}"),
            Err(e) => why = e.to_string(),
        }
    }
    Err(why)
}

async fn run_generator(
    session: &EngineSession,
    id: &str,
    hint: &SeedFileHint,
    (phrase, address): &(Regex, Regex),
) -> Result<(String, String), ContainerError> {
    let failed = |e: &str| step_failed("go.runtime.wallet.generate.startFailed", e);
    let url = format!("/containers/{}/start", encode_seg(id));
    let resp = request(session, Method::POST, &url, None, None)
        .await
        .map_err(|e| failed(&e.to_string()))?;
    check_status(&resp, "start the wallet").map_err(|e| failed(&e.to_string()))?;
    // It was started, so one that does not run has ended.
    let failed = |e: &str| step_failed("go.runtime.wallet.generate.unfinished", e);
    let url = format!("/containers/{}/wait?condition=not-running", encode_seg(id));
    let resp = session
        .request(Method::POST, &url, None, None, GENERATE_TIMEOUT)
        .await
        .map_err(|e| failed(&map_transport_err(e).to_string()))?;
    check_status(&resp, "wait for the wallet").map_err(|e| failed(&e.to_string()))?;
    let ended: Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    match ended["StatusCode"].as_i64() {
        Some(0) => {}
        Some(code) => {
            return Err(wallet_err(say(
                "go.runtime.wallet.generate.exit",
                &[("code", &code.to_string())],
            )));
        }
        None => return Err(failed("Docker did not say how it ended")),
    }
    let failed = |e: &str| step_failed("go.runtime.wallet.generate.readFailed", e);
    let url = format!("/containers/{}/logs?stdout=1", encode_seg(id));
    let resp = session
        .request_bounded(
            Method::GET,
            &url,
            DEFAULT_REQUEST_TIMEOUT,
            MAX_SEED_FILE_BYTES,
        )
        .await
        .map_err(|e| failed(&map_transport_err(e).to_string()))?;
    // The body can have the words, so an error here has only the status.
    if !resp.status.is_success() {
        return Err(failed(&format!("Docker answered {}", resp.status)));
    }
    let output = demux_docker_logs(&resp.body);
    let found = |re: &Regex| Some(re.captures(&output)?.get(1)?.as_str().to_owned());
    let words = normalize_phrase(&found(phrase).unwrap_or_default());
    if !phrase_problem(&words, hint.words).is_empty() {
        return Err(wallet_err(say(
            "go.runtime.wallet.generate.unreadable",
            &[],
        )));
    }
    Ok((words, found(address).unwrap_or_default()))
}

/// The words in the wallet file of the first copy of `slug`, running or not (Go
/// `readWalletSeed`).
pub(crate) async fn read_words(
    session: &EngineSession,
    slug: &str,
    file: WalletFile<'_>,
) -> Result<WalletWords, ContainerError> {
    let name = container_name(slug, 1);
    let of_service = [("name", file.service)];
    let c = match inspect_raw(session, &name).await {
        Ok(c) => c,
        Err(ContainerError::NotFound(_)) => {
            return Err(wallet_err(say(
                "go.runtime.wallet.notDeployed",
                &of_service,
            )));
        }
        Err(e) => {
            let text = say("go.runtime.wallet.reveal.checkFailed", &[("name", &name)]);
            return Err(wallet_err(format!("{text}: {e}")));
        }
    };
    let labels = &c.config.labels;
    let of_slug = labels.get(LABEL_SERVICE).is_some_and(|of| of == slug);
    if !is_desktop_container(labels) || !of_slug {
        return Err(wallet_err(say(
            "go.runtime.wallet.reveal.foreign",
            &[("name", &name)],
        )));
    }
    let raw = read_container_file(session, &c.id, file.path).await;
    let raw = raw.map_err(|e| {
        let text = say("go.runtime.wallet.reveal.readFailed", &of_service);
        wallet_err(format!("{text}: {e}"))
    })?;
    let words = parse_seed_file(raw.as_deref(), file.key)?;
    if words.is_empty() {
        return Err(wallet_err(say("go.runtime.wallet.noFileYet", &of_service)));
    }
    Ok(WalletWords::new(words))
}

/// Create, and never start, a container that mounts `volume_source` at `folder`: no
/// network, no capabilities, local logs (Go `createFileHelper`, `helperHostConfig`).
async fn create_file_helper(
    session: &EngineSession,
    image: &str,
    name: &str,
    volume_source: &str,
    folder: &str,
) -> Result<String, ContainerError> {
    remove_leftover_helper(session, name).await?;
    let mut host = helper_host_config();
    host["Binds"] = json!([format!("{volume_source}:{folder}")]);
    let body = json!({
        "Image": image,
        "Entrypoint": ["true"],
        "Labels": { LABEL_WALLET_HELPER: "file" },
        "NetworkDisabled": true,
        "HostConfig": host
    });
    let url = format!("/containers/create?name={}", encode_seg(name));
    let resp = request(
        session,
        Method::POST,
        &url,
        Some(Bytes::from(serde_json::to_vec(&body).unwrap_or_default())),
        Some("application/json"),
    )
    .await?;
    if !resp.status.is_success() {
        return Err(wallet_err(format!(
            "could not create the helper that reads the wallet file (Docker answered {}). Nothing was deployed",
            resp.status
        )));
    }
    let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap_or_default();
    Ok(v["Id"].as_str().unwrap_or_default().to_owned())
}

/// Put the wallet in its file before the service's container is created (Go
/// `prepareWallet`, `seedfile.go:220-360`). `live_seed` is the phrase the container being
/// replaced carries in its env (`""` when none), and `old` its ID. `root`: the
/// service runs as root, so it can read the file. Every refusal comes before any write.
#[allow(clippy::too_many_arguments)]
pub async fn prepare_wallet(
    session: &EngineSession,
    hint: &SeedFileHint,
    mode: &str,
    pasted: &str,
    stored: &str,
    live_seed: &str,
    old: Option<&str>,
    image: &str,
    root: bool,
    name: &str,
    service_name: &str,
    mounts: &[MountSpec],
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<WalletOutcome, ContainerError> {
    check_wallet_request(hint, mode, pasted)?;
    let mode = if mode.is_empty() { WALLET_KEEP } else { mode };
    let pasted = normalize_phrase(pasted);
    let stored = normalize_phrase(stored);
    let folder = hint.folder().to_owned();
    let Some(volume) = mounts
        .iter()
        .find(|m| m.target.trim_end_matches('/') == folder)
    else {
        return Err(wallet_err(format!(
            "This deploy mounts nothing at {folder}, where {service_name} keeps its wallet. Nothing was deployed."
        )));
    };
    let helper_name = format!("{name}-wallet");
    let helper = create_file_helper(session, image, &helper_name, &volume.source, &folder).await?;
    let result = prepare_with_helper(
        session,
        &helper,
        hint,
        mode,
        &pasted,
        &stored,
        live_seed,
        old,
        (image, root, name),
        service_name,
        progress,
    )
    .await;
    remove_helper(session, &helper).await;
    let (undo_prior, report) = result?;
    Ok(WalletOutcome {
        report,
        undo_prior,
        volume_source: volume.source.clone(),
        image: image.to_owned(),
        name: name.to_owned(),
        hint: hint.clone(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn prepare_with_helper(
    session: &EngineSession,
    helper: &str,
    hint: &SeedFileHint,
    mode: &str,
    pasted: &str,
    stored: &str,
    live_seed: &str,
    old: Option<&str>,
    (image, root, name): (&str, bool, &str),
    service_name: &str,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(Option<SeedFile>, WalletReport), ContainerError> {
    let file = read_seed_file(session, helper, &hint.path)
        .await
        .map_err(|e| {
            wallet_err(format!(
                "could not read {service_name}'s wallet file ({e}). Nothing was deployed"
            ))
        })?;
    let raw = file.as_ref().map(|file| file.content.as_slice());
    let current = parse_seed_file(raw, &hint.key)?;
    if !current.is_empty() {
        check_phrase(&current, hint.words)?;
        if mode == WALLET_IMPORT && pasted != current {
            return Err(wallet_err(
                "This node already has another wallet, and CashPilotClub does not replace one. Reveal its seed phrase from the service's page first; to change wallets, remove the service with its data. Nothing was deployed.",
            ));
        }
        let report = WalletReport {
            address: hint.address_of(&current),
            ..WalletReport::default()
        };
        return Ok((None, report));
    }
    if !root {
        return Err(wallet_err(NOT_ROOT));
    }

    // The file has no phrase. What the node ran with before (the replaced container's
    // env, then the app's stored copy) wins: that wallet holds the funds.
    let legacy = [normalize_phrase(live_seed), stored.to_owned()]
        .into_iter()
        .find(|c| !c.is_empty() && phrase_problem(c, hint.words).is_empty())
        .unwrap_or_default();
    let mut report = WalletReport {
        created: true,
        ..WalletReport::default()
    };
    let phrase = if !legacy.is_empty() {
        if mode == WALLET_IMPORT && pasted != legacy {
            return Err(wallet_err(
                "This node already runs another wallet, and CashPilotClub does not replace one. Deploy it once with \u{201c}Keep this node's wallet\u{201d}, which moves the wallet into the data volume. Then reveal its seed phrase from the service's card; to change wallets, remove the service with its data. Nothing was deployed.",
            ));
        }
        report.migrated = true;
        legacy
    } else if mode == WALLET_IMPORT {
        pasted.to_owned()
    } else if mode == WALLET_GENERATE {
        progress(&say("go.runtime.wallet.creating", &[]));
        let made = generate_wallet(session, image, &format!("{name}-wallet-new"), hint).await?;
        report.generated = true;
        let derived = hint.address_of(&made.0);
        // Money that goes to another address would be lost. Go takes the printed one as it is.
        if !same_address(&made.1, &derived) {
            return Err(wallet_err(say(
                "go.runtime.wallet.generate.unreadable",
                &[],
            )));
        }
        report.address = if derived.is_empty() { made.1 } else { derived };
        made.0
    } else {
        return Err(wallet_err(format!(
            "{service_name} has no wallet yet. Deploy it from its card and choose a new wallet, or paste the seed phrase of the one you have. Nothing was deployed."
        )));
    };

    if report.address.is_empty() {
        report.address = hint.address_of(&phrase);
    }
    let content = add_phrase(raw.unwrap_or_default(), &hint.key, &phrase).ok_or_else(|| {
        wallet_err(
            "The wallet cannot be added to the node's config file without changing its other settings, so CashPilotClub did not change it. Nothing was deployed.",
        )
    })?;
    // A larger file could not be read back, here or at the next deploy.
    if content.len() > MAX_SEED_FILE_BYTES {
        return Err(wallet_err(
            "With the wallet, the node's config file would be larger than CashPilotClub can read, so CashPilotClub did not change it. Nothing was deployed.",
        ));
    }
    let prior = file.unwrap_or_else(|| SeedFile {
        content: b"{}\n".to_vec(),
        owner: FileOwner::default(),
    });
    // Only its owner can read a file with a wallet, so it belongs to root: the node runs as root
    // without capabilities and cannot read such a file of another user. A stricter mode stays
    // when the owner can still read the file.
    let owner = FileOwner {
        mode: (prior.owner.mode & 0o600) | 0o400,
        ..FileOwner::default()
    };
    let archive = file_tar(hint.base(), &content, owner);
    progress(&format!(
        "Writing the wallet into {service_name}'s data volume"
    ));
    let written = async {
        write_container_file(session, helper, hint.folder(), archive)
            .await
            .map_err(|e| {
                format!("Docker did not write the wallet file ({e}). Nothing was deployed.")
            })?;
        let back = read_container_file(session, helper, &hint.path)
            .await
            .map_err(|e| {
                format!("The wallet file could not be read back ({e}). Nothing was deployed.")
            })?;
        match parse_seed_file(back.as_deref(), &hint.key) {
            Ok(got) if got == phrase => Ok(()),
            _ => Err(
                "The wallet file did not read back as written. Nothing was deployed.".to_owned(),
            ),
        }
    }
    .await;
    if let Err(cause) = written {
        // The file never changes back under a container that runs.
        let down = match old {
            Some(old) => {
                matches!(inspect_raw(session, old).await, Ok(c) if c.state.up() == Some(false))
            }
            None => true,
        };
        let kept = if down {
            restore_seed_file(session, helper, hint, &prior).await
        } else {
            has_phrase(session, helper, hint).await != Some(false)
        };
        if kept {
            return Err(wallet_kept(&cause, &hint.path));
        }
        return Err(wallet_err(cause));
    }
    // A moved wallet stays even if the deploy then fails: it is the wallet the node ran.
    Ok(((!report.migrated).then_some(prior), report))
}

/// Write `prior` back after a failure (Go `restoreSeedFile`). Returns true when the write
/// failed and a valid phrase can still be read: the new wallet may still be in the file.
async fn restore_seed_file(
    session: &EngineSession,
    helper: &str,
    hint: &SeedFileHint,
    prior: &SeedFile,
) -> bool {
    let archive = file_tar(hint.base(), &prior.content, prior.owner);
    if write_container_file(session, helper, hint.folder(), archive)
        .await
        .is_ok()
    {
        return false;
    }
    has_phrase(session, helper, hint).await == Some(true)
}

/// Whether the wallet file has a valid phrase now. `None`: it could not be read.
async fn has_phrase(session: &EngineSession, helper: &str, hint: &SeedFileHint) -> Option<bool> {
    let raw = read_container_file(session, helper, &hint.path)
        .await
        .ok()?;
    Some(matches!(
        parse_seed_file(raw.as_deref(), &hint.key),
        Ok(ref phrase) if phrase_problem(phrase, hint.words).is_empty()
    ))
}

fn wallet_kept(cause: &str, file: &str) -> ContainerError {
    wallet_err(format!("{cause}. {}", kept_in(file)))
}

fn kept_in(file: &str) -> String {
    format!(
        "The new wallet stays in {file} in the node's data volume, and its seed phrase was not shown: deploy it again keeping this node's wallet, then reveal its seed phrase from the service's card"
    )
}

/// What the user has to know when a deploy failed and the wallet that it wrote is still in its
/// file. `None` when it wrote none that is new.
pub fn wallet_stays(outcome: &WalletOutcome) -> Option<String> {
    outcome.undo_prior.as_ref()?;
    Some(kept_in(&outcome.hint.path))
}

/// Take a new or pasted wallet back out of the file after the deploy that wrote it failed (Go
/// `WalletResult.Undo` / `undoWallet`). No container that uses the file may run. Whether the
/// file is as it was.
pub async fn undo_wallet(session: &EngineSession, outcome: &WalletOutcome) -> bool {
    let Some(prior) = &outcome.undo_prior else {
        return true;
    };
    let helper_name = format!("{}-wallet", outcome.name);
    let Ok(helper) = create_file_helper(
        session,
        &outcome.image,
        &helper_name,
        &outcome.volume_source,
        outcome.hint.folder(),
    )
    .await
    else {
        return false;
    };
    let kept = restore_seed_file(session, &helper, &outcome.hint, prior).await;
    remove_helper(session, &helper).await;
    !kept
}

#[cfg(test)]
mod tests {
    use super::*;

    // Public BIP-39 test phrases, never a wallet anybody uses (Go siaseed_test.go:14-21),
    // built at run time so no fixture is shaped like a real recovery phrase.
    fn repeated(word: &str, last: &str) -> String {
        let mut words = vec![word; 11];
        words.push(last);
        words.join(" ")
    }
    fn zero() -> String {
        repeated("abandon", "about")
    }
    fn legal() -> String {
        [
            "legal winner thank year",
            "wave sausage worth useful",
            "legal winner thank yellow",
        ]
        .join(" ")
    }

    #[test]
    fn phrase_checks_match_go_siaseed() {
        assert_eq!(phrase_problem(&zero(), 12), "");
        assert_eq!(phrase_problem(&legal(), 12), "");
        assert_eq!(phrase_problem(&repeated("zoo", "wrong"), 12), "");
        let messy = format!(
            "{}\t{}\n{}",
            "  Legal WINNER thank year", "wave sausage worth", "useful legal winner thank yellow "
        );
        assert_eq!(phrase_problem(&messy, 12), "");
        assert_eq!(normalize_phrase(&messy), legal());
        // Go TestProblemNamesWhatIsWrongWithoutRepeatingAWord.
        let cases = [
            ("abandon abandon abandon", "has 3"),
            (&"abandon ".repeat(12)[..], "does not check out"),
            (
                "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon qwertyzz about",
                "word 11 is not",
            ),
            (
                "zzzz abandon abandon abandon abandon abandon abandon abandon abandon abandon qwertyzz about",
                "words 1, 11 are not",
            ),
        ];
        for (phrase, want) in cases {
            let got = phrase_problem(phrase, 12);
            assert!(got.contains(want), "{phrase:?} -> {got:?}");
            for word in phrase.split_whitespace() {
                assert!(
                    word.len() <= 3 || !got.contains(word),
                    "{got:?} repeats {word}"
                );
            }
        }
        assert_ne!(phrase_problem(&zero(), 24), "");
        assert_eq!(cashpilot_wallet_seed::wordlist().len(), 2048);
    }

    #[test]
    fn only_an_archive_read_to_its_end_says_there_is_no_file() {
        let early = || Err("the archive ends early".to_owned());
        let file = secret_file_tar("hostd.yml", b"x");
        let mut folder = secret_file_tar("data", b"");
        folder[156] = b'5';
        let entry = &folder[..512];
        assert_eq!(first_regular_file(&folder), Ok(None));
        // One zero block ends an archive too, as Go's reader takes it.
        assert_eq!(first_regular_file(&folder[..1024]), Ok(None));
        for cut in [0, 1, 511] {
            assert_eq!(first_regular_file(&file[..cut]), early(), "{cut}");
        }
        for cut in [512, 513, 1023] {
            assert_eq!(first_regular_file(&folder[..cut]), early(), "{cut}");
        }
        // The data is there and its padding is not.
        let mut padded = secret_file_tar("blob", b"xyz");
        padded[156] = b'7';
        assert_eq!(first_regular_file(&padded[..515]), early());
        // A whole file needs nothing after it.
        assert_eq!(first_regular_file(&file[..513]), Ok(Some(b"x".to_vec())));
        let after = [entry, &file[..]].concat();
        assert_eq!(first_regular_file(&after), Ok(Some(b"x".to_vec())));
    }

    #[test]
    fn seed_file_tar_round_trips_and_its_phrase_is_read() {
        let archive = secret_file_tar("hostd.yml", b"recoveryPhrase: x\n");
        assert_eq!(archive.len() % 512, 0);
        assert_eq!(
            first_regular_file(&archive).unwrap().as_deref(),
            Some(&b"recoveryPhrase: x\n"[..])
        );
        let owner = FileOwner {
            mode: 0o640,
            uid: 1000,
            gid: 1001,
        };
        let archive = file_tar("hostd.yml", b"a: 1\n", owner);
        assert_eq!(first_file(&archive).unwrap().unwrap().owner, owner);
        let phrase_of = |raw: &str| parse_seed_file(Some(raw.as_bytes()), "recoveryPhrase");
        let empty = "http:\n  address: :9980\nrecoveryPhrase: ''\n";
        assert_eq!(phrase_of(empty).unwrap(), "");
        let there = format!("recoveryPhrase: {}\n", legal());
        assert_eq!(phrase_of(&there).unwrap(), legal());
        assert!(parse_seed_file(Some(b"- a\n- b\n"), "recoveryPhrase").is_err());
    }

    #[test]
    fn a_large_owner_is_kept() {
        for (uid, gid) in [
            (1000, 1000),
            (0o777_7777, 0o1000_0000),
            (1_000_000_000, 1000),
            (1_000_000_000, 1_000_000_001),
            (u64::from(u32::MAX), 0),
        ] {
            let owner = FileOwner {
                mode: 0o640,
                uid,
                gid,
            };
            let archive = file_tar("hostd.yml", b"a: 1\n", owner);
            let file = first_file(&archive).unwrap().unwrap();
            assert_eq!((file.owner, &file.content[..]), (owner, &b"a: 1\n"[..]));
            // Only a number that does not fit needs the header before the file.
            assert_eq!(archive[156] == b'x', uid.max(gid) > MAX_OCTAL_OWNER);
        }
        // The two examples of the PAX format with a length that counts its own digits.
        assert_eq!(pax_record("uid", "1000000000"), b"18 uid=1000000000\n");
        assert_eq!(pax_record("k", "vvv"), b"8 k=vvv\n");
        assert_eq!(pax_record("k", "vvvvv"), b"11 k=vvvvv\n");
    }

    #[test]
    fn an_owner_is_read_as_other_programs_write_it() {
        let owner_of = |raw: &[u8]| first_file(raw).map(|file| file.unwrap().owner);
        // Base-256, as GNU tar writes it.
        let mut gnu = secret_file_tar("hostd.yml", b"x");
        gnu[108..116].copy_from_slice(&(0x8000_0000_0000_0000 | 1_000_000_000u64).to_be_bytes());
        assert_eq!(owner_of(&gnu).unwrap().uid, 1_000_000_000);
        // Other records do not matter, and a header counts for the next entry only.
        let mut raw = Vec::new();
        let records = [pax_record("mtime", "1.5"), pax_record("gid", "3000000")].concat();
        tar_entry(&mut raw, "x", b'x', &records, FileOwner::default());
        let alone = [&raw[..], &secret_file_tar("hostd.yml", b"x")].concat();
        let owner = owner_of(&alone).unwrap();
        assert_eq!((owner.uid, owner.gid), (0, 3_000_000));
        tar_entry(&mut raw, "data", b'5', b"", FileOwner::default());
        raw.extend(secret_file_tar("hostd.yml", b"x"));
        assert_eq!(owner_of(&raw).unwrap().gid, 0);
        for bad in [&b"9 uid=1\n"[..], b"8 uid=x\n", b"uid=1\n", b"99 uid=1\n"] {
            let mut raw = Vec::new();
            tar_entry(&mut raw, "x", b'x', bad, FileOwner::default());
            raw.extend(secret_file_tar("hostd.yml", b"x"));
            assert!(owner_of(&raw).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_address_is_compared_without_its_form() {
        let derived = "0a".repeat(38);
        for same in [
            derived.clone(),
            derived.to_uppercase(),
            format!("addr:{derived}"),
            derived[..64].to_owned(),
            String::new(),
        ] {
            assert!(same_address(&same, &derived), "{same}");
        }
        for other in ["0b".repeat(38), derived[..60].to_owned(), "x".to_owned()] {
            assert!(!same_address(&other, &derived), "{other}");
        }
        // Nobody can work it out, so the printed one is what there is.
        assert!(same_address("x", ""));
    }
}
