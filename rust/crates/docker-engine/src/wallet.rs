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
//! Differences from Go, both seams on B19a's `DeploySpec`/`ContainerInfo`, which carry no
//! wallet request or result:
//! - `generate` (a new wallet made by the image, shown to the owner once) is refused,
//!   because the phrase has no way back to the window.
//! - The wallet result (address, created, migrated) is not returned, so the caller never
//!   scrubs a stored legacy seed (Go `forgetStoredSeed`); it keeps it, which loses nothing.

use crate::api::{check_status, encode_seg, inspect_raw, map_transport_err};
use crate::session::EngineSession;
use crate::transport::DEFAULT_REQUEST_TIMEOUT;
use bytes::Bytes;
use cashpilot_desktop_app::{ContainerError, MountSpec};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::OnceLock;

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

/// Words in a Sia phrase (Go `siaseed.Words`).
pub const SIA_WORDS: usize = 12;

/// Cap on what is read back from the file (Go `maxSeedFileBytes`, 64 KiB).
const MAX_SEED_FILE_BYTES: usize = 64 << 10;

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
    /// The file's bytes before this deploy wrote a new or pasted wallet, for undo.
    /// `None` when nothing needs undoing (kept, or moved from the old env or store).
    undo_prior: Option<Vec<u8>>,
    volume_source: String,
    image: String,
    name: String,
    hint: SeedFileHint,
}

// --- siaseed ---

fn wordlist() -> &'static BTreeMap<&'static str, u16> {
    static WORDS: OnceLock<BTreeMap<&'static str, u16>> = OnceLock::new();
    WORDS.get_or_init(|| {
        include_str!("english.txt")
            .split_whitespace()
            .enumerate()
            .map(|(i, w)| (w, i as u16))
            .collect()
    })
}

/// The phrase as hostd reads it: lowercase words, one space apart (Go `siaseed.Normalize`).
pub fn normalize_phrase(phrase: &str) -> String {
    phrase
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Why `phrase` is not a valid phrase of `words` words, or `""` (Go `siaseed.Problem`).
/// It never repeats a word of the phrase.
pub fn phrase_problem(phrase: &str, words: usize) -> String {
    if words != SIA_WORDS {
        return format!("only {SIA_WORDS}-word phrases are supported");
    }
    let normalized = normalize_phrase(phrase);
    let found: Vec<&str> = normalized.split(' ').filter(|w| !w.is_empty()).collect();
    if found.len() != words {
        return format!(
            "a seed phrase has {words} words; this one has {}",
            found.len()
        );
    }
    let list = wordlist();
    let unknown: Vec<String> = found
        .iter()
        .enumerate()
        .filter(|(_, w)| !list.contains_key(*w))
        .map(|(n, _)| (n + 1).to_string())
        .collect();
    if unknown.len() == 1 {
        return format!(
            "word {} is not a BIP-39 word. Check its spelling",
            unknown[0]
        );
    }
    if unknown.len() > 1 {
        return format!(
            "words {} are not BIP-39 words. Check their spelling",
            unknown.join(", ")
        );
    }
    // 12 words x 11 bits = 132 bits: 128 of entropy, then 4 of checksum.
    let mut bits = [0u8; 17];
    let mut pos = 0usize;
    for word in &found {
        let index = list[word];
        for b in (0..=10).rev() {
            if (index >> b) & 1 == 1 {
                bits[pos / 8] |= 0x80 >> (pos % 8);
            }
            pos += 1;
        }
    }
    let sum = Sha256::digest(&bits[..16]);
    if sum[0] >> 4 != bits[16] >> 4 {
        return "the words are all valid, but the phrase does not check out. One of them is probably wrong".to_owned();
    }
    String::new()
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
        WALLET_GENERATE => Err(wallet_err(
            "Creating a new wallet needs the app to show its seed phrase once, and this build cannot show it yet. Paste the seed phrase of a wallet you have instead. Nothing was deployed.",
        )),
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

/// A tar holding one file, owned by root and readable by root only (Go `secretFileTar`).
pub(crate) fn secret_file_tar(name: &str, content: &[u8]) -> Vec<u8> {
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
    octal(&mut header[100..108], 0o600);
    octal(&mut header[108..116], 0);
    octal(&mut header[116..124], 0);
    octal(&mut header[124..136], content.len() as u64);
    let mtime = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    octal(&mut header[136..148], mtime);
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    header[148..156].copy_from_slice(b"        ");
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let text = format!("{sum:06o}\0 ");
    header[148..156].copy_from_slice(text.as_bytes());

    let mut out = Vec::with_capacity(512 + content.len() + 1536);
    out.extend_from_slice(&header);
    out.extend_from_slice(content);
    out.resize(out.len().div_ceil(512) * 512, 0);
    out.extend_from_slice(&[0u8; 1024]);
    out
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

/// The first regular file in a tar stream, `None` when it holds none
/// (Go `readContainerFile`, `seedfile.go:568-596`). `None` lets a new wallet be written,
/// so it takes an archive read to its end: one without its end block, cut between two
/// entries, is an error.
pub(crate) fn first_regular_file(raw: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut pos = 0usize;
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
            return Ok(Some(raw[data_start..data_end].to_vec()));
        }
        pos = data_start + size.div_ceil(512) * 512;
    }
    Err("the archive ends early".to_owned())
}

// --- the file ---

/// The file's YAML mapping and the phrase under `key` (`""` when absent). A file that is
/// not a YAML mapping is refused rather than overwritten (Go `parseSeedFile`).
pub(crate) fn parse_seed_file(
    raw: Option<&[u8]>,
    key: &str,
) -> Result<(Option<serde_norway::Mapping>, String), ContainerError> {
    let Some(raw) = raw.filter(|r| !r.trim_ascii().is_empty()) else {
        return Ok((None, String::new()));
    };
    let not_mapping = || {
        wallet_err(
            "The node's config file is not a YAML mapping, so CashPilotClub did not change it. Fix or remove it, then deploy again. Nothing was deployed.",
        )
    };
    let value: serde_norway::Value = serde_norway::from_slice(raw).map_err(|_| not_mapping())?;
    let map = match value {
        serde_norway::Value::Mapping(m) => m,
        serde_norway::Value::Null => return Ok((None, String::new())),
        _ => return Err(not_mapping()),
    };
    let phrase = map
        .get(key)
        .and_then(serde_norway::Value::as_str)
        .map(normalize_phrase)
        .unwrap_or_default();
    Ok((Some(map), phrase))
}

/// The mapping with `key` set to `phrase`, keys sorted as Go's yaml.v3 writes a map.
fn render_seed_file(data: Option<serde_norway::Mapping>, key: &str, phrase: &str) -> Vec<u8> {
    let mut entries: Vec<(serde_norway::Value, serde_norway::Value)> =
        data.unwrap_or_default().into_iter().collect();
    entries.retain(|(k, _)| k.as_str() != Some(key));
    entries.push((
        serde_norway::Value::String(key.to_owned()),
        serde_norway::Value::String(phrase.to_owned()),
    ));
    entries.sort_by(|(a, _), (b, _)| {
        serde_norway::to_string(a)
            .unwrap_or_default()
            .cmp(&serde_norway::to_string(b).unwrap_or_default())
    });
    let sorted: serde_norway::Mapping = entries.into_iter().collect();
    serde_norway::to_string(&sorted)
        .unwrap_or_default()
        .into_bytes()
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

/// Read the file at `path` in container `id`, `None` when there is none.
pub(crate) async fn read_container_file(
    session: &EngineSession,
    id: &str,
    path: &str,
) -> Result<Option<Vec<u8>>, String> {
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
    first_regular_file(&resp.body)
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
    let body = json!({
        "Image": image,
        "Entrypoint": ["true"],
        "Labels": { LABEL_WALLET_HELPER: "file" },
        "NetworkDisabled": true,
        "HostConfig": {
            "NetworkMode": "none",
            "Binds": [format!("{volume_source}:{folder}")],
            "CapDrop": ["ALL"],
            "SecurityOpt": ["no-new-privileges:true"],
            "LogConfig": { "Type": "json-file" },
            "Memory": 256i64 << 20,
            "PidsLimit": 64
        }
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
/// replaced carries in its env (`""` when none), and `old` its ID. Every refusal comes before any
/// write.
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
        service_name,
        progress,
    )
    .await;
    remove_helper(session, &helper).await;
    let undo_prior = result?;
    Ok(WalletOutcome {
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
    service_name: &str,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<Option<Vec<u8>>, ContainerError> {
    let raw = read_container_file(session, helper, &hint.path)
        .await
        .map_err(|e| {
            wallet_err(format!(
                "could not read {service_name}'s wallet file ({e}). Nothing was deployed"
            ))
        })?;
    let (data, current) = parse_seed_file(raw.as_deref(), &hint.key)?;
    if !current.is_empty() {
        check_phrase(&current, hint.words)?;
        if mode == WALLET_IMPORT && pasted != current {
            return Err(wallet_err(
                "This node already has another wallet, and CashPilotClub does not replace one. Reveal its seed phrase from the service's page first; to change wallets, remove the service with its data. Nothing was deployed.",
            ));
        }
        return Ok(None);
    }

    // The file has no phrase. What the node ran with before (the replaced container's
    // env, then the app's stored copy) wins: that wallet holds the funds.
    let legacy = [normalize_phrase(live_seed), stored.to_owned()]
        .into_iter()
        .find(|c| !c.is_empty() && phrase_problem(c, hint.words).is_empty())
        .unwrap_or_default();
    let (phrase, migrated) = if !legacy.is_empty() {
        if mode == WALLET_IMPORT && pasted != legacy {
            return Err(wallet_err(
                "This node already runs another wallet, and CashPilotClub does not replace one. Deploy it once with \u{201c}Keep this node's wallet\u{201d}, which moves the wallet into the data volume. Then reveal its seed phrase from the service's card; to change wallets, remove the service with its data. Nothing was deployed.",
            ));
        }
        (legacy, true)
    } else if mode == WALLET_IMPORT {
        (pasted.to_owned(), false)
    } else {
        return Err(wallet_err(format!(
            "{service_name} has no wallet yet. Deploy it from its card and choose a new wallet, or paste the seed phrase of the one you have. Nothing was deployed."
        )));
    };

    let content = render_seed_file(data, &hint.key, &phrase);
    let archive = secret_file_tar(hint.base(), &content);
    progress(&format!(
        "Writing the wallet into {service_name}'s data volume"
    ));
    let prior = raw.unwrap_or_else(|| b"{}\n".to_vec());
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
            Ok((_, got)) if got == phrase => Ok(()),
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
    Ok(if migrated { None } else { Some(prior) })
}

/// Write `prior` back after a failure (Go `restoreSeedFile`). Returns true when the write
/// failed and a valid phrase can still be read: the new wallet may still be in the file.
async fn restore_seed_file(
    session: &EngineSession,
    helper: &str,
    hint: &SeedFileHint,
    prior: &[u8],
) -> bool {
    let archive = secret_file_tar(hint.base(), prior);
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
        Ok((_, ref phrase)) if phrase_problem(phrase, hint.words).is_empty()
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
        // The embedded list is the BIP-39 English list, byte for byte.
        let sum = Sha256::digest(include_str!("english.txt").as_bytes());
        assert_eq!(
            hex::encode(sum),
            "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda"
        );
        assert_eq!(wordlist().len(), 2048);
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
    fn seed_file_tar_round_trips_and_yaml_keeps_other_settings() {
        let archive = secret_file_tar("hostd.yml", b"recoveryPhrase: x\n");
        assert_eq!(archive.len() % 512, 0);
        assert_eq!(
            first_regular_file(&archive).unwrap().as_deref(),
            Some(&b"recoveryPhrase: x\n"[..])
        );
        let (data, phrase) = parse_seed_file(
            Some(b"http:\n  address: :9980\nrecoveryPhrase: ''\n"),
            "recoveryPhrase",
        )
        .unwrap();
        assert_eq!(phrase, "");
        let out = String::from_utf8(render_seed_file(data, "recoveryPhrase", &legal())).unwrap();
        assert!(out.contains("address: :9980"), "{out}");
        let (_, back) = parse_seed_file(Some(out.as_bytes()), "recoveryPhrase").unwrap();
        assert_eq!(back, legal());
        assert!(parse_seed_file(Some(b"- a\n- b\n"), "recoveryPhrase").is_err());
    }
}
