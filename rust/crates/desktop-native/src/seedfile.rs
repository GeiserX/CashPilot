//! Port of Go `internal/runtime/seedfile.go` (with `catalog/seedfile.go`'s
//! `SeedVar` and `SeedFileProblem`): a wallet seed kept in a file in the service's own
//! data volume, and nowhere else.
//!
//! The file is read and written through a helper container that mounts the volume and
//! is never started. Nothing here logs a phrase, puts one in an error or a progress
//! line, or keeps one past the call that handles it.
//!
//! The Docker calls go through [`SeedClient`], the same seam as Go's `seedClient`
//! interface (seedfile.go:136-145), so a test stands in for the daemon and records
//! every call.

use crate::i18n::{Arg, t, ts};
use crate::{siaseed, tar};
use cashpilot_desktop_app::BoxFuture;
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

/// Go: seedfile.go:53-60.
pub const WALLET_GENERATE: &str = "generate";
pub const WALLET_IMPORT: &str = "import";
pub const WALLET_KEEP: &str = "keep";
/// Go: seedfile.go:64.
pub const LABEL_WALLET_HELPER: &str = "cashpilot.wallet-helper";
/// Go: seedfile.go:67.
pub const WALLET_GENERATE_TIMEOUT: Duration = Duration::from_secs(60);
/// Go: seedfile.go:70.
pub const MAX_SEED_FILE_BYTES: usize = 64 << 10;
/// Go gpu.go `nvidiaVisible`.
pub const NVIDIA_VISIBLE: &str = "NVIDIA_VISIBLE_DEVICES";
/// Go labels.go: the labels a Desktop container carries.
pub const LABEL_MANAGED: &str = "cashpilot.managed";
pub const LABEL_RUNTIME: &str = "cashpilot.runtime";
pub const LABEL_SERVICE: &str = "cashpilot.service";
pub const DESKTOP_RUNTIME: &str = "desktop";

/// Go `catalog.SeedFile` (catalog/seedfile.go:21-34).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedFileSpec {
    pub path: String,
    pub key: String,
    pub words: i64,
    pub generate: Vec<String>,
    pub phrase_pattern: String,
    pub address_pattern: String,
}

/// The seed-file variable of a service (Go `EnvVar` with `SeedFile`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedVar {
    pub key: String,
    pub secret: bool,
    pub spec: SeedFileSpec,
}

/// The parts of a catalog service the wallet steps read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedService {
    pub name: String,
    pub slug: String,
    pub payout_chain: String,
    pub volumes: Vec<String>,
    /// Every `docker.env` entry with a `seed_file` block, in catalog order.
    pub seed_vars: Vec<SeedVar>,
}

impl SeedService {
    /// Reads the catalog document (`cashpilot_catalog::Service::data`).
    pub fn from_catalog(data: &serde_json::Value) -> Self {
        let docker = &data["docker"];
        let strs = |v: &serde_json::Value| -> Vec<String> {
            v.as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let s = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
        Self {
            name: s(&data["name"]),
            slug: s(&data["slug"]),
            payout_chain: s(&data["payout"]["chain"]),
            volumes: strs(&docker["volumes"]),
            seed_vars: docker["env"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter(|v| v.get("seed_file").is_some_and(|f| f.is_object()))
                        .map(|v| {
                            let f = &v["seed_file"];
                            SeedVar {
                                key: s(&v["key"]),
                                secret: v["secret"] == true,
                                spec: SeedFileSpec {
                                    path: s(&f["path"]),
                                    key: s(&f["key"]),
                                    words: f["words"].as_i64().unwrap_or(0),
                                    generate: strs(&f["generate"]),
                                    phrase_pattern: s(&f["phrase_pattern"]),
                                    address_pattern: s(&f["address_pattern"]),
                                },
                            }
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Go `Service.SeedVar` (catalog/seedfile.go:38-45).
    pub fn seed_var(&self) -> Option<&SeedVar> {
        self.seed_vars.iter().find(|v| !v.key.is_empty())
    }

    /// Go `Service.SeedFileProblem` (catalog/seedfile.go:51-96).
    pub fn seed_file_problem(&self) -> String {
        let Some(item) = self.seed_var() else {
            return String::new();
        };
        let spec = &item.spec;
        let mut problems: Vec<String> = Vec::new();
        if !item.secret {
            problems.push("seed_file is only for a secret variable".into());
        }
        let mut targets = std::collections::BTreeSet::new();
        for mapping in &self.volumes {
            let parts: Vec<&str> = mapping.split(':').collect();
            if parts.len() >= 2 {
                targets.insert(parts[1].trim_end_matches('/').to_owned());
            }
        }
        if !spec.path.starts_with('/')
            || spec.path.ends_with('/')
            || path_clean(&spec.path) != spec.path
        {
            problems.push("seed_file.path must be an absolute file path".into());
        } else if !targets.contains(&path_dir(&spec.path)) {
            problems
                .push("seed_file.path must sit directly in a folder docker.volumes mounts".into());
        }
        if spec.key.trim().is_empty() {
            problems.push("seed_file.key must name the YAML key that holds the phrase".into());
        }
        if spec.words != 12 {
            problems.push("seed_file.words must be 12 (the only length checked here)".into());
        }
        if spec.generate.is_empty() {
            problems.push("seed_file.generate must be a command".into());
        }
        for (name, pattern) in [
            ("phrase_pattern", &spec.phrase_pattern),
            ("address_pattern", &spec.address_pattern),
        ] {
            match regex::Regex::new(pattern) {
                Ok(re) if !pattern.is_empty() => {
                    if re.captures_len() - 1 != 1 {
                        problems.push(format!("seed_file.{name} must have exactly one group"));
                    }
                }
                _ => problems.push(format!(
                    "seed_file.{name} must be a valid regular expression"
                )),
            }
        }
        if problems.is_empty() {
            return String::new();
        }
        problems.sort();
        format!("{}: {}", self.name, problems.join("; "))
    }
}

/// Go `path.Clean` for an absolute slash path.
pub fn path_clean(p: &str) -> String {
    let rooted = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|l| *l != "..") {
                    out.pop();
                } else if !rooted {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    let joined = out.join("/");
    match (rooted, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".into(),
        (false, false) => joined,
    }
}

/// Go `path.Dir`.
pub fn path_dir(p: &str) -> String {
    match p.rfind('/') {
        Some(i) => path_clean(&p[..=i]),
        None => ".".into(),
    }
}

/// Go `path.Base`.
pub fn path_base(p: &str) -> String {
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return if p.is_empty() { ".".into() } else { "/".into() };
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_owned()
}

/// Go `WalletRequest` (seedfile.go:74-82). `None` is WalletKeep.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalletRequest {
    pub mode: String,
    pub phrase: String,
    pub stored: String,
}

/// What a wallet step refused or failed with (Go `WalletError`, `textError` and plain
/// errors). Its message never holds a phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedError {
    /// Go `WalletError`: a code the web worker answers with too.
    Wallet { code: String, message: String },
    /// A plain Go `errors.New` / `fmt.Errorf`.
    Text(String),
    /// Go `textError`: a whole sentence that names its cause.
    Wrapped { text: String, cause: Box<SeedError> },
}

impl SeedError {
    fn wallet(code: &str, message: String) -> Self {
        Self::Wallet {
            code: code.to_owned(),
            message,
        }
    }
    /// The WalletError code, through any wrapping (Go `errors.As`).
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Wallet { code, .. } => Some(code),
            Self::Text(_) => None,
            Self::Wrapped { cause, .. } => cause.code(),
        }
    }
}

impl fmt::Display for SeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wallet { message, .. } => f.write_str(message),
            Self::Text(t) => f.write_str(t),
            Self::Wrapped { text, .. } => f.write_str(text),
        }
    }
}

impl std::error::Error for SeedError {}

/// A mount of the container the wallet step works for (Go `mount.Mount`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mount {
    pub kind: String,
    pub source: String,
    pub target: String,
    pub read_only: bool,
}

/// Go `helperHostConfig` (seedfile.go:434-444) plus the generator's tmpfs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelperHostConfig {
    pub network_mode: String,
    pub mounts: Vec<Mount>,
    pub cap_drop: Vec<String>,
    pub security_opt: Vec<String>,
    pub log_type: String,
    pub memory: i64,
    pub pids_limit: i64,
    pub tmpfs: BTreeMap<String, String>,
}

/// A container create request (Go `client.ContainerCreateOptions`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateOptions {
    pub name: String,
    pub image: String,
    pub entrypoint: Option<Vec<String>>,
    pub cmd: Option<Vec<String>>,
    pub env: Vec<String>,
    pub labels: BTreeMap<String, String>,
    pub network_disabled: bool,
    pub host: HelperHostConfig,
}

/// What an inspect returns: the ID and the labels (`None` when Config is nil).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inspected {
    pub id: String,
    pub labels: Option<BTreeMap<String, String>>,
}

/// The Docker calls the wallet steps make (Go `seedClient`, seedfile.go:136-145).
/// `Ok(None)` from `inspect` and `copy_from` is Docker's not-found. `wait` must
/// register the wait when called, not when first polled: the start comes after it.
pub trait SeedClient: Send + Sync {
    fn create<'a>(&'a self, opts: &'a CreateOptions) -> BoxFuture<'a, Result<String, String>>;
    fn start<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>>;
    fn wait<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<i64, String>>;
    /// The raw multiplexed stdout log stream (Go ContainerLogs, ShowStdout only).
    fn logs<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<u8>, String>>;
    /// Force-removes the container with its anonymous volumes.
    fn remove<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>>;
    fn inspect<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<Inspected>, String>>;
    fn copy_to<'a>(
        &'a self,
        id: &'a str,
        dest: &'a str,
        archive: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), String>>;
    fn copy_from<'a>(
        &'a self,
        id: &'a str,
        src: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, String>>;
}

/// Go `StripSeedVars` (seedfile.go:149-164).
pub fn strip_seed_vars(
    svc: &SeedService,
    env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let Some(item) = svc.seed_var() else {
        return env.clone();
    };
    env.iter()
        .filter(|(k, _)| **k != item.key)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Go `walletAddress` (seedfile.go:168-177).
pub fn wallet_address(svc: &SeedService, phrase: &str) -> String {
    if !svc.payout_chain.eq_ignore_ascii_case("sia") {
        return String::new();
    }
    siaseed::address(phrase).unwrap_or_default()
}

/// Go `checkPhrase` (seedfile.go:180-185).
fn check_phrase(phrase: &str, words: i64) -> Result<(), SeedError> {
    let problem = siaseed::problem(phrase, usize::try_from(words).unwrap_or(0));
    if !problem.is_empty() {
        return Err(SeedError::wallet(
            "wallet_phrase",
            ts("go.runtime.wallet.badPhrase", &[("problem", &problem)]),
        ));
    }
    Ok(())
}

/// Go `CheckWalletRequest` (seedfile.go:189-207).
pub fn check_wallet_request(
    svc: &SeedService,
    req: Option<&WalletRequest>,
) -> Result<(), SeedError> {
    let (Some(item), Some(req)) = (svc.seed_var(), req) else {
        return Ok(());
    };
    let problem = svc.seed_file_problem();
    if !problem.is_empty() {
        return Err(SeedError::Text(ts(
            "go.runtime.wallet.badSeedFile",
            &[("problem", &problem)],
        )));
    }
    match req.mode.as_str() {
        WALLET_GENERATE | WALLET_KEEP | "" => Ok(()),
        WALLET_IMPORT => {
            if req.phrase.trim().is_empty() {
                return Err(SeedError::wallet(
                    "wallet_phrase",
                    t("go.runtime.wallet.pastePhrase", &[]),
                ));
            }
            check_phrase(&req.phrase, item.spec.words)
        }
        other => Err(SeedError::wallet(
            "wallet_mode",
            ts(
                "go.runtime.wallet.unknownMode",
                &[("mode", &go_quote(other))],
            ),
        )),
    }
}

/// Go `strconv.Quote` for the text a user typed.
fn go_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Go `seedEnvValue` (seedfile.go:210-217).
pub fn seed_env_value(entries: &[String], key: &str) -> String {
    for entry in entries {
        if let Some((k, v)) = entry.split_once('=')
            && k == key
        {
            return v.to_owned();
        }
    }
    String::new()
}

/// What undoing a new or pasted wallet needs (Go's `undo` closure, seedfile.go:356-358).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletUndo {
    image: String,
    name: String,
    volume: Mount,
    spec: SeedFileSpec,
    prior: Vec<u8>,
}

/// Go `WalletResult` (seedfile.go:86-98). Never persisted, never serialised.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalletResult {
    pub created: bool,
    pub migrated: bool,
    pub address: String,
    /// Set only for a wallet made on this deploy, to be shown once.
    pub phrase: String,
    pub undo: Option<WalletUndo>,
}

impl WalletResult {
    /// Go `Undo` (seedfile.go:102-107): takes back what the wallet step wrote when the
    /// deploy then failed with `cause`, and answers the error to return.
    pub async fn undo(&self, cli: &dyn SeedClient, cause: SeedError) -> SeedError {
        match &self.undo {
            Some(u) => {
                undo_wallet(cli, &u.image, &u.name, &u.volume, &u.spec, &u.prior, cause).await
            }
            None => cause,
        }
    }
}

/// Go `prepareWallet` (seedfile.go:223-361): puts the wallet in its file before the
/// service's container is created. Every refusal comes before anything is written.
#[allow(clippy::too_many_arguments)]
pub async fn prepare_wallet(
    cli: &dyn SeedClient,
    svc: &SeedService,
    image: &str,
    name: &str,
    mounts: &[Mount],
    req: Option<&WalletRequest>,
    live_seed: &str,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
) -> Result<Option<WalletResult>, SeedError> {
    let Some(item) = svc.seed_var() else {
        return Ok(None);
    };
    check_wallet_request(svc, req)?;
    let problem = svc.seed_file_problem();
    if !problem.is_empty() {
        return Err(SeedError::Text(ts(
            "go.runtime.wallet.badSeedFile",
            &[("problem", &problem)],
        )));
    }
    let spec = item.spec.clone();
    let (mut mode, mut pasted, mut stored) = (WALLET_KEEP.to_owned(), String::new(), String::new());
    if let Some(req) = req {
        if !req.mode.is_empty() {
            mode = req.mode.clone();
        }
        pasted = siaseed::normalize(&req.phrase);
        stored = siaseed::normalize(&req.stored);
    }

    let folder = path_dir(&spec.path);
    let Some(volume) = mounts
        .iter()
        .find(|m| m.target.trim_end_matches('/') == folder)
        .cloned()
    else {
        return Err(SeedError::wallet(
            "wallet_volume",
            ts(
                "go.runtime.wallet.noMount",
                &[("folder", &folder), ("name", &svc.name)],
            ),
        ));
    };

    let helper =
        create_file_helper(cli, image, &format!("{name}-wallet"), &volume, &folder).await?;
    let result = prepare_in_helper(
        cli, svc, image, name, &volume, &spec, &helper, &mode, &pasted, &stored, live_seed,
        progress,
    )
    .await;
    remove_helper(cli, &helper).await;
    result.map(Some)
}

#[allow(clippy::too_many_arguments)]
async fn prepare_in_helper(
    cli: &dyn SeedClient,
    svc: &SeedService,
    image: &str,
    name: &str,
    volume: &Mount,
    spec: &SeedFileSpec,
    helper: &str,
    mode: &str,
    pasted: &str,
    stored: &str,
    live_seed: &str,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
) -> Result<WalletResult, SeedError> {
    let raw = read_container_file(cli, helper, &spec.path)
        .await
        .map_err(|e| {
            SeedError::Text(ts(
                "go.runtime.wallet.readFailedDeploy",
                &[("name", &svc.name), ("error", &e)],
            ))
        })?;
    let (data, current) = parse_seed_file(raw.as_deref(), &spec.key)?;
    if !current.is_empty() {
        check_phrase(&current, spec.words)?;
        if mode == WALLET_IMPORT && pasted != current {
            return Err(SeedError::wallet(
                "wallet_exists",
                t("go.runtime.wallet.existsReveal", &[]),
            ));
        }
        return Ok(WalletResult {
            address: wallet_address(svc, &current),
            ..Default::default()
        });
    }

    // The file has no phrase. What the node ran with before (the replaced container's
    // env, then the app's stored copy) wins over everything (seedfile.go:280-290).
    let words = usize::try_from(spec.words).unwrap_or(0);
    let legacy = [siaseed::normalize(live_seed), stored.to_owned()]
        .into_iter()
        .find(|c| !c.is_empty() && siaseed::problem(c, words).is_empty())
        .unwrap_or_default();
    let (phrase, mut address, migrated);
    if !legacy.is_empty() && mode == WALLET_IMPORT && pasted != legacy {
        return Err(SeedError::wallet(
            "wallet_exists",
            t("go.runtime.wallet.existsLegacy", &[]),
        ));
    } else if !legacy.is_empty() {
        (phrase, address, migrated) = (legacy, String::new(), true);
    } else if mode == WALLET_IMPORT {
        (phrase, address, migrated) = (pasted.to_owned(), String::new(), false);
    } else if mode == WALLET_KEEP {
        return Err(SeedError::wallet(
            "wallet_missing",
            ts("go.runtime.wallet.missing", &[("name", &svc.name)]),
        ));
    } else {
        if let Some(p) = progress {
            p(t("go.runtime.wallet.creating", &[]));
        }
        let (p, a) = generate_wallet(cli, image, &format!("{name}-wallet-new"), spec).await?;
        (phrase, address, migrated) = (p, a, false);
    }

    let mut data = data.unwrap_or_default();
    data.insert(
        serde_norway::Value::String(spec.key.clone()),
        serde_norway::Value::String(phrase.clone()),
    );
    // The block form can be larger than the text it was read from. A file too large to
    // read back is refused here, while the old one is still in place.
    let content = yaml_v3_marshal(&data)
        .filter(|c| c.len() <= MAX_SEED_FILE_BYTES)
        .ok_or_else(|| SeedError::Text(t("go.runtime.wallet.writeFailed", &[])))?;
    let archive = secret_file_tar(&path_base(&spec.path), &content);
    if let Some(p) = progress {
        p(ts("go.runtime.wallet.writing", &[("name", &svc.name)]));
    }
    // What the file held before this write, or an empty mapping (seedfile.go:327-333).
    let prior = raw.unwrap_or_else(|| b"{}\n".to_vec());
    let folder = path_dir(&spec.path);
    if let Err(e) = cli.copy_to(helper, &folder, archive).await {
        let cause = SeedError::wallet(
            "wallet_write",
            ts("go.runtime.wallet.dockerWriteFailed", &[("error", &e)]),
        );
        return Err(restore_seed_file(cli, helper, spec, &prior, cause).await);
    }
    let back = match read_container_file(cli, helper, &spec.path).await {
        Ok(b) => b,
        Err(e) => {
            let cause = SeedError::wallet(
                "wallet_write",
                ts("go.runtime.wallet.readBackFailed", &[("error", &e)]),
            );
            return Err(restore_seed_file(cli, helper, spec, &prior, cause).await);
        }
    };
    match parse_seed_file(back.as_deref(), &spec.key) {
        Ok((_, got)) if got == phrase => {}
        _ => {
            let cause =
                SeedError::wallet("wallet_write", t("go.runtime.wallet.readBackDiffers", &[]));
            return Err(restore_seed_file(cli, helper, spec, &prior, cause).await);
        }
    }
    if address.is_empty() {
        address = wallet_address(svc, &phrase);
    }
    let mut result = WalletResult {
        created: true,
        migrated,
        address,
        ..Default::default()
    };
    if mode == WALLET_GENERATE && !migrated {
        result.phrase = phrase;
    }
    if !migrated {
        // A new or pasted wallet is taken back out if the deploy then fails; a moved
        // one stays (seedfile.go:352-359).
        result.undo = Some(WalletUndo {
            image: image.to_owned(),
            name: name.to_owned(),
            volume: volume.clone(),
            spec: spec.clone(),
            prior,
        });
    }
    Ok(result)
}

/// Go `undoWallet` (seedfile.go:367-376).
async fn undo_wallet(
    cli: &dyn SeedClient,
    image: &str,
    name: &str,
    volume: &Mount,
    spec: &SeedFileSpec,
    prior: &[u8],
    cause: SeedError,
) -> SeedError {
    let helper = match create_file_helper(
        cli,
        image,
        &format!("{name}-wallet"),
        volume,
        &path_dir(&spec.path),
    )
    .await
    {
        Ok(h) => h,
        Err(_) => return wallet_kept(cause, &spec.path),
    };
    let out = restore_seed_file(cli, &helper, spec, prior, cause).await;
    remove_helper(cli, &helper).await;
    out
}

/// Go `restoreSeedFile` (seedfile.go:380-398).
async fn restore_seed_file(
    cli: &dyn SeedClient,
    helper: &str,
    spec: &SeedFileSpec,
    prior: &[u8],
    cause: SeedError,
) -> SeedError {
    let archive = secret_file_tar(&path_base(&spec.path), prior);
    if cli
        .copy_to(helper, &path_dir(&spec.path), archive)
        .await
        .is_ok()
    {
        return cause;
    }
    let Ok(raw) = read_container_file(cli, helper, &spec.path).await else {
        return cause;
    };
    if let Ok((_, phrase)) = parse_seed_file(raw.as_deref(), &spec.key)
        && siaseed::problem(&phrase, usize::try_from(spec.words).unwrap_or(0)).is_empty()
    {
        return wallet_kept(cause, &spec.path);
    }
    cause
}

/// Go `walletKept` (seedfile.go:401-403).
fn wallet_kept(cause: SeedError, file: &str) -> SeedError {
    let text = ts(
        "go.runtime.wallet.kept",
        &[("error", &cause.to_string()), ("file", file)],
    );
    SeedError::Wrapped {
        text,
        cause: Box::new(cause),
    }
}

/// Go `helperHostConfig` (seedfile.go:434-444).
pub fn helper_host_config(mounts: Vec<Mount>) -> HelperHostConfig {
    HelperHostConfig {
        network_mode: "none".into(),
        mounts,
        cap_drop: vec!["ALL".into()],
        security_opt: vec!["no-new-privileges:true".into()],
        log_type: "json-file".into(),
        memory: 256 << 20,
        pids_limit: 64,
        tmpfs: BTreeMap::new(),
    }
}

/// Go `createFileHelper` (seedfile.go:408-428).
async fn create_file_helper(
    cli: &dyn SeedClient,
    image: &str,
    name: &str,
    volume: &Mount,
    folder: &str,
) -> Result<String, SeedError> {
    remove_leftover_helper(cli, name).await?;
    let mut volume = volume.clone();
    volume.target = folder.to_owned();
    volume.read_only = false;
    let opts = CreateOptions {
        name: name.to_owned(),
        image: image.to_owned(),
        entrypoint: Some(vec!["true".into()]),
        labels: [(LABEL_WALLET_HELPER.to_owned(), "file".to_owned())].into(),
        network_disabled: true,
        host: helper_host_config(vec![volume]),
        ..Default::default()
    };
    cli.create(&opts)
        .await
        .map_err(|e| SeedError::Text(ts("go.runtime.wallet.helperFailed", &[("error", &e)])))
}

/// Go `removeLeftoverHelper` (seedfile.go:448-461).
async fn remove_leftover_helper(cli: &dyn SeedClient, name: &str) -> Result<(), SeedError> {
    let got = match cli.inspect(name).await {
        Ok(None) => return Ok(()),
        Ok(Some(g)) => g,
        Err(e) => {
            return Err(SeedError::Text(ts(
                "go.runtime.wallet.checkFailed",
                &[("name", name), ("error", &e)],
            )));
        }
    };
    let ours = got
        .labels
        .as_ref()
        .and_then(|l| l.get(LABEL_WALLET_HELPER))
        .is_some_and(|v| !v.is_empty());
    if !ours {
        return Err(SeedError::Text(ts(
            "go.runtime.wallet.helperNameTaken",
            &[("name", name)],
        )));
    }
    remove_helper(cli, &got.id).await;
    Ok(())
}

/// Go `removeHelper` (seedfile.go:465-469): errors are dropped, as Go drops them.
async fn remove_helper(cli: &dyn SeedClient, id: &str) {
    let _ = tokio::time::timeout(Duration::from_secs(30), cli.remove(id)).await;
}

/// Go `generateWallet` (seedfile.go:474-543).
async fn generate_wallet(
    cli: &dyn SeedClient,
    image: &str,
    name: &str,
    spec: &SeedFileSpec,
) -> Result<(String, String), SeedError> {
    remove_leftover_helper(cli, name).await?;
    let mut host = helper_host_config(Vec::new());
    host.tmpfs.insert(path_dir(&spec.path), "size=16m".into());
    let opts = CreateOptions {
        name: name.to_owned(),
        image: image.to_owned(),
        cmd: Some(spec.generate.clone()),
        labels: [(LABEL_WALLET_HELPER.to_owned(), "generate".to_owned())].into(),
        network_disabled: true,
        env: vec![format!("{NVIDIA_VISIBLE}=void")],
        host,
        ..Default::default()
    };
    let id = cli.create(&opts).await.map_err(|e| {
        SeedError::wallet(
            "wallet_generate",
            ts("go.runtime.wallet.generate.createFailed", &[("error", &e)]),
        )
    })?;
    let out = run_generator(cli, &id, spec).await;
    remove_helper(cli, &id).await;
    out
}

async fn run_generator(
    cli: &dyn SeedClient,
    id: &str,
    spec: &SeedFileSpec,
) -> Result<(String, String), SeedError> {
    // Registered before the start, so an exit that comes at once is not missed.
    let wait = cli.wait(id);
    if let Err(e) = cli.start(id).await {
        return Err(SeedError::wallet(
            "wallet_generate",
            ts("go.runtime.wallet.generate.startFailed", &[("error", &e)]),
        ));
    }
    match tokio::time::timeout(WALLET_GENERATE_TIMEOUT, wait).await {
        Ok(Ok(0)) => {}
        Ok(Ok(code)) => {
            return Err(SeedError::wallet(
                "wallet_generate",
                t("go.runtime.wallet.generate.exit", &[("code", Arg::N(code))]),
            ));
        }
        Ok(Err(e)) => {
            return Err(SeedError::wallet(
                "wallet_generate",
                ts("go.runtime.wallet.generate.unfinished", &[("error", &e)]),
            ));
        }
        Err(_) => {
            return Err(SeedError::wallet(
                "wallet_generate",
                ts(
                    "go.runtime.wallet.generate.unfinished",
                    &[("error", "context deadline exceeded")],
                ),
            ));
        }
    }
    let logs = cli.logs(id).await.map_err(|e| {
        SeedError::wallet(
            "wallet_generate",
            ts("go.runtime.wallet.generate.readFailed", &[("error", &e)]),
        )
    })?;
    let limited = &logs[..logs.len().min(MAX_SEED_FILE_BYTES)];
    let stdout = std_copy(limited).map_err(|_| {
        SeedError::wallet(
            "wallet_generate",
            t("go.runtime.wallet.generate.readEmpty", &[]),
        )
    })?;
    let output = String::from_utf8_lossy(&stdout).into_owned();
    let (Ok(phrase_re), Ok(address_re)) = (
        regex::Regex::new(&spec.phrase_pattern),
        regex::Regex::new(&spec.address_pattern),
    ) else {
        return Err(SeedError::Text(t("go.runtime.wallet.patternsBroken", &[])));
    };
    // Go FindStringSubmatch with len(m) == 2: exactly one group.
    let phrase = phrase_re
        .captures(&output)
        .filter(|c| c.len() == 2)
        .map(|c| siaseed::normalize(c.get(1).map_or("", |m| m.as_str())))
        .unwrap_or_default();
    if phrase.is_empty()
        || !siaseed::problem(&phrase, usize::try_from(spec.words).unwrap_or(0)).is_empty()
    {
        return Err(SeedError::wallet(
            "wallet_generate",
            t("go.runtime.wallet.generate.unreadable", &[]),
        ));
    }
    let address = address_re
        .captures(&output)
        .filter(|c| c.len() == 2)
        .map(|c| c.get(1).map_or("", |m| m.as_str()).to_owned())
        .unwrap_or_default();
    Ok((phrase, address))
}

/// Go `stdcopy.StdCopy` into stdout (stderr discarded): demultiplexes Docker's log
/// stream. A system-error frame is an error; a truncated frame ends the copy.
pub fn std_copy(mut src: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        if src.len() < 8 {
            return Ok(out);
        }
        let stream = src[0];
        let size = u32::from_be_bytes([src[4], src[5], src[6], src[7]]) as usize;
        if src.len() < 8 + size {
            return Ok(out);
        }
        let payload = &src[8..8 + size];
        match stream {
            0 | 1 => out.extend_from_slice(payload),
            2 => {}
            3 => {
                return Err(format!(
                    "error from daemon in stream: {}",
                    String::from_utf8_lossy(payload)
                ));
            }
            other => return Err(format!("Unrecognized input header: {other}")),
        }
        src = &src[8 + size..];
    }
}

/// Go `readContainerFile` (seedfile.go:546-572): the file at `p`, `None` when there is none.
pub async fn read_container_file(
    cli: &dyn SeedClient,
    id: &str,
    p: &str,
) -> Result<Option<Vec<u8>>, String> {
    let Some(raw) = cli.copy_from(id, p).await? else {
        return Ok(None);
    };
    let raw = &raw[..raw.len().min(MAX_SEED_FILE_BYTES * 2)];
    let mut r = tar::Reader::new(raw);
    loop {
        let Some((hdr, data)) = r.next_entry()? else {
            return Ok(None);
        };
        if hdr.typeflag != tar::TYPE_REG {
            continue;
        }
        if hdr.size > MAX_SEED_FILE_BYTES as u64 {
            return Err("the file is larger than a wallet file can be".to_owned());
        }
        return Ok(Some(data.to_vec()));
    }
}

/// Go `parseSeedFile` (seedfile.go:577-587): the YAML mapping and the phrase under
/// key. A file that is not a mapping is refused rather than overwritten.
pub fn parse_seed_file(
    raw: Option<&[u8]>,
    key: &str,
) -> Result<(Option<serde_norway::Mapping>, String), SeedError> {
    let raw = raw.unwrap_or_default();
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Ok((None, String::new()));
    }
    let refused = || {
        SeedError::wallet(
            "wallet_file_invalid",
            t("go.runtime.wallet.configNotMapping", &[]),
        )
    };
    let value: serde_norway::Value = serde_norway::from_slice(raw).map_err(|_| refused())?;
    let data = match value {
        // yaml.v3 decodes null into a nil map without an error.
        serde_norway::Value::Null => return Ok((None, String::new())),
        serde_norway::Value::Mapping(m) => {
            if m.keys().any(|k| !k.is_string()) {
                return Err(refused());
            }
            m
        }
        _ => return Err(refused()),
    };
    let phrase = data
        .get(key)
        .and_then(|v| v.as_str())
        .map(siaseed::normalize)
        .unwrap_or_default();
    Ok((Some(data), phrase))
}

/// Go `yaml.Marshal(map[string]any)` as yaml.v3 writes it: keys sorted, nested
/// blocks indented by four spaces. Scalars are rendered by serde_norway. This is the
/// node's whole config, so the text is read back here: `None`, before anything is
/// written, when it does not hold exactly `data`.
pub fn yaml_v3_marshal(data: &serde_norway::Mapping) -> Option<Vec<u8>> {
    let mut out = String::new();
    emit_mapping(&mut out, data, 0)?;
    if out.is_empty() {
        out.push_str("{}\n");
    }
    let back: serde_norway::Mapping = serde_norway::from_str(&out).ok()?;
    (back == *data).then(|| out.into_bytes())
}

/// A scalar on one line; `None` when it needs more.
fn scalar(v: &serde_norway::Value) -> Option<String> {
    let s = serde_norway::to_string(v).ok()?;
    let s = s.trim_end_matches('\n');
    (!s.contains('\n')).then(|| s.to_owned())
}

/// A scalar value inside a block at `indent`. Text with line breaks is a literal
/// block, its lines four spaces deeper than that block, as yaml.v3 writes it.
fn scalar_value(v: &serde_norway::Value, indent: usize) -> Option<String> {
    let text = match v.as_str() {
        Some(s) if s.contains('\n') && serde_norway::to_string(v).ok()?.starts_with('|') => s,
        _ => return scalar(v),
    };
    let mut out = String::from("|");
    if text.starts_with([' ', '\n']) {
        // The first line does not show the indentation, so the header says it.
        out.push('4');
    }
    let body = match text.strip_suffix('\n') {
        None => {
            out.push('-');
            text
        }
        Some(body) => {
            if body.is_empty() || body.ends_with('\n') {
                out.push('+');
            }
            body
        }
    };
    for line in body.split('\n') {
        out.push('\n');
        if !line.is_empty() {
            out.push_str(&" ".repeat(indent + 4));
            out.push_str(line);
        }
    }
    Some(out)
}

/// A mapping key and its place in the order: null, booleans, numbers, then text. A
/// list or a mapping as a key is refused, as yaml.v3 refuses it ("invalid map key").
fn mapping_key(k: &serde_norway::Value) -> Option<(u8, f64, String)> {
    use serde_norway::Value;
    Some(match k {
        Value::Null => (0, 0.0, scalar(k)?),
        Value::Bool(b) => (1, f64::from(u8::from(*b)), scalar(k)?),
        Value::Number(n) => (2, n.as_f64()?, scalar(k)?),
        Value::String(s) => (3, 0.0, s.clone()),
        _ => return None,
    })
}

fn emit_mapping(out: &mut String, m: &serde_norway::Mapping, indent: usize) -> Option<()> {
    let mut keys = m
        .iter()
        .map(|(k, v)| Some((mapping_key(k)?, k, v)))
        .collect::<Option<Vec<_>>>()?;
    keys.sort_by(|((ak, an, at), ..), ((bk, bn, bt), ..)| {
        ak.cmp(bk).then(an.total_cmp(bn)).then_with(|| at.cmp(bt))
    });
    for ((_, _, text), k, v) in keys {
        let key = if k.is_string() && text.contains('\n') {
            // A key stays on one line: JSON's quoted text is YAML's double-quoted.
            serde_json::to_string(&text).ok()?
        } else {
            scalar(k)?
        };
        emit_value(out, &format!("{}{key}:", " ".repeat(indent)), v, indent)?;
    }
    Some(())
}

/// `indent` is the column of the block `head` is in.
fn emit_value(out: &mut String, head: &str, v: &serde_norway::Value, indent: usize) -> Option<()> {
    match v {
        serde_norway::Value::Mapping(m) if !m.is_empty() => {
            out.push_str(head);
            out.push('\n');
            emit_mapping(out, m, indent + 4)
        }
        serde_norway::Value::Sequence(s) if !s.is_empty() => {
            out.push_str(head);
            out.push('\n');
            for item in s {
                emit_value(
                    out,
                    &format!("{}-", " ".repeat(indent + 4)),
                    item,
                    indent + 4,
                )?;
            }
            Some(())
        }
        serde_norway::Value::Mapping(_) => {
            out.push_str(&format!("{head} {{}}\n"));
            Some(())
        }
        serde_norway::Value::Sequence(_) => {
            out.push_str(&format!("{head} []\n"));
            Some(())
        }
        // Go drops a custom tag; it is part of the node's config, so it is kept here.
        serde_norway::Value::Tagged(t) => {
            emit_value(out, &format!("{head} {}", t.tag), &t.value, indent)
        }
        other => {
            out.push_str(&format!("{head} {}\n", scalar_value(other, indent)?));
            Some(())
        }
    }
}

/// Go `secretFileTar` (seedfile.go:590-603): one file owned by root, mode 0600.
pub fn secret_file_tar(name: &str, content: &[u8]) -> Vec<u8> {
    let mtime = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut w = tar::Writer::new();
    w.file(name, content, 0o600, 0, mtime);
    w.finish()
}

/// Go `IsDesktopContainer` (labels.go): managed by this Desktop.
pub fn is_desktop_container(labels: &BTreeMap<String, String>) -> bool {
    labels.get(LABEL_MANAGED).map(String::as_str) == Some("true")
        && labels.get(LABEL_RUNTIME).map(String::as_str) == Some(DESKTOP_RUNTIME)
}

/// Go `containerName`: the container of a slug.
pub fn container_name(slug: &str) -> String {
    format!("cashpilot-{slug}")
}

/// Go `readWalletSeed` (seedfile.go:621-649): the phrase in slug's seed file.
pub async fn read_wallet_seed(
    cli: &dyn SeedClient,
    slug: &str,
    svc: &SeedService,
) -> Result<String, SeedError> {
    let Some(item) = svc.seed_var() else {
        return Err(SeedError::wallet(
            "wallet_none",
            ts("go.runtime.wallet.none", &[("name", &svc.name)]),
        ));
    };
    let name = container_name(slug);
    let got = match cli.inspect(&name).await {
        Ok(None) => {
            return Err(SeedError::wallet(
                "wallet_missing",
                ts("go.runtime.wallet.notDeployed", &[("name", &svc.name)]),
            ));
        }
        Ok(Some(g)) => g,
        Err(e) => {
            return Err(SeedError::Text(format!(
                "{}: {e}",
                ts("go.runtime.wallet.reveal.checkFailed", &[("name", &name)])
            )));
        }
    };
    let ours = got.labels.as_ref().is_some_and(|l| {
        is_desktop_container(l) && l.get(LABEL_SERVICE).map(String::as_str) == Some(slug)
    });
    if !ours {
        return Err(SeedError::Text(ts(
            "go.runtime.wallet.reveal.foreign",
            &[("name", &name)],
        )));
    }
    let raw = read_container_file(cli, &got.id, &item.spec.path)
        .await
        .map_err(|e| {
            SeedError::Text(format!(
                "{}: {e}",
                ts(
                    "go.runtime.wallet.reveal.readFailed",
                    &[("name", &svc.name)]
                )
            ))
        })?;
    let (_, phrase) = parse_seed_file(raw.as_deref(), &item.spec.key)?;
    if phrase.is_empty() {
        return Err(SeedError::wallet(
            "wallet_missing",
            ts("go.runtime.wallet.noFileYet", &[("name", &svc.name)]),
        ));
    }
    Ok(phrase)
}

#[cfg(any(test, feature = "fakes"))]
pub mod fake {
    //! Go `fakeSeedDaemon` (seedfile_test.go:49-210): files kept per volume.
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct State {
        pub containers: BTreeMap<String, CreateOptions>,
        pub files: BTreeMap<String, Vec<u8>>,
        pub modes: BTreeMap<String, u32>,
        pub output: String,
        pub exit_code: i64,
        pub writes: usize,
        pub removed: Vec<String>,
        pub calls: Vec<String>,
        pub fail: BTreeMap<String, String>,
        pub reads: usize,
    }

    #[derive(Default)]
    pub struct FakeSeedDaemon {
        pub state: Mutex<State>,
    }

    fn name_of(id: &str) -> String {
        id.strip_prefix("id-").unwrap_or(id).to_owned()
    }

    impl FakeSeedDaemon {
        pub fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
            f(&mut self.state.lock().unwrap())
        }

        fn volume_path(st: &State, id: &str, p: &str) -> Option<String> {
            let o = st.containers.get(&name_of(id))?;
            o.host.mounts.iter().find_map(|m| {
                (p == m.target || p.starts_with(&format!("{}/", m.target))).then(|| {
                    format!(
                        "{}/{}",
                        m.source,
                        p.trim_start_matches(&m.target).trim_start_matches('/')
                    )
                })
            })
        }
    }

    impl SeedClient for FakeSeedDaemon {
        fn create<'a>(&'a self, o: &'a CreateOptions) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async move {
                let mut st = self.state.lock().unwrap();
                if st.containers.contains_key(&o.name) {
                    return Err("name in use".into());
                }
                if let Some(e) = st.fail.get(&format!("create {}", o.name)) {
                    return Err(e.clone());
                }
                st.calls.push(format!("create {}", o.name));
                st.containers.insert(o.name.clone(), o.clone());
                Ok(format!("id-{}", o.name))
            })
        }
        fn start<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let mut st = self.state.lock().unwrap();
                st.calls.push(format!("start {}", name_of(id)));
                st.fail
                    .get(&format!("start {}", name_of(id)))
                    .map_or(Ok(()), |e| Err(e.clone()))
            })
        }
        fn wait<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Result<i64, String>> {
            let r = self.with(|st| {
                st.fail
                    .get("wait")
                    .map_or(Ok(st.exit_code), |e| Err(e.clone()))
            });
            Box::pin(async move { r })
        }
        fn logs<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Result<Vec<u8>, String>> {
            Box::pin(async move {
                let st = self.state.lock().unwrap();
                if let Some(e) = st.fail.get("logs") {
                    return Err(e.clone());
                }
                let payload = st.output.as_bytes();
                let mut out = vec![1, 0, 0, 0];
                out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                out.extend_from_slice(payload);
                Ok(out)
            })
        }
        fn remove<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let mut st = self.state.lock().unwrap();
                let name = name_of(id);
                st.removed.push(name.clone());
                st.containers.remove(&name);
                Ok(())
            })
        }
        fn inspect<'a>(
            &'a self,
            name: &'a str,
        ) -> BoxFuture<'a, Result<Option<Inspected>, String>> {
            Box::pin(async move {
                let st = self.state.lock().unwrap();
                let name = name_of(name);
                if let Some(e) = st.fail.get(&format!("inspect {name}")) {
                    return Err(e.clone());
                }
                Ok(st.containers.get(&name).map(|o| Inspected {
                    id: format!("id-{}", o.name),
                    labels: Some(o.labels.clone()),
                }))
            })
        }
        fn copy_to<'a>(
            &'a self,
            id: &'a str,
            dest: &'a str,
            archive: Vec<u8>,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let mut st = self.state.lock().unwrap();
                st.writes += 1;
                if let Some(e) = st.fail.get("copyto") {
                    return Err(e.clone());
                }
                for e in tar::read_all(&archive)? {
                    let p = format!("{}/{}", dest.trim_end_matches('/'), e.name);
                    let key = Self::volume_path(&st, id, &p).ok_or("not in a volume")?;
                    st.files.insert(key.clone(), e.data);
                    st.modes.insert(key, e.mode);
                }
                Ok(())
            })
        }
        fn copy_from<'a>(
            &'a self,
            id: &'a str,
            src: &'a str,
        ) -> BoxFuture<'a, Result<Option<Vec<u8>>, String>> {
            Box::pin(async move {
                let mut st = self.state.lock().unwrap();
                st.reads += 1;
                if let Some(e) = st.fail.get(&format!("copyfrom {}", st.reads)) {
                    return Err(e.clone());
                }
                let Some(key) = Self::volume_path(&st, id, src) else {
                    return Ok(None);
                };
                let Some(data) = st.files.get(&key) else {
                    return Ok(None);
                };
                let mut w = tar::Writer::new();
                w.file(&path_base(src), data, 0o600, 0, 0);
                Ok(Some(w.finish()))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeSeedDaemon;
    use super::*;

    // The BIP-39 test vectors, built from the word list at run time.
    static PHRASE_A: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| crate::siaseed::phrase_of(&crate::siaseed::MIXED));
    static PHRASE_B: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| crate::siaseed::phrase_of(&crate::siaseed::ALL_FIRST));
    const FILE: &str = "sia-hostd-data/hostd.yml";

    // Go: seedfile_test.go:27-45.
    pub(crate) fn seed_service() -> SeedService {
        SeedService {
            name: "Sia (hostd)".into(),
            slug: "sia-hostd".into(),
            payout_chain: "sia".into(),
            volumes: vec![
                "sia-hostd-data:/data".into(),
                "${SIA_STORAGE_DIR}:/storage".into(),
            ],
            seed_vars: vec![SeedVar {
                key: "HOSTD_WALLET_SEED".into(),
                secret: true,
                spec: SeedFileSpec {
                    path: "/data/hostd.yml".into(),
                    key: "recoveryPhrase".into(),
                    words: 12,
                    generate: vec!["seed".into()],
                    phrase_pattern: r"(?m)^Recovery Phrase: ([a-z]+(?: [a-z]+){11})$".into(),
                    address_pattern: r"(?m)^Address ([0-9a-f]{76})$".into(),
                },
            }],
        }
    }

    fn seed_mounts() -> Vec<Mount> {
        vec![Mount {
            kind: "volume".into(),
            source: "sia-hostd-data".into(),
            target: "/data".into(),
            read_only: false,
        }]
    }

    fn req(mode: &str, phrase: &str, stored: &str) -> WalletRequest {
        WalletRequest {
            mode: mode.into(),
            phrase: phrase.into(),
            stored: stored.into(),
        }
    }

    async fn prepare(
        f: &FakeSeedDaemon,
        name: &str,
        r: Option<&WalletRequest>,
        live: &str,
    ) -> Result<Option<WalletResult>, SeedError> {
        prepare_wallet(
            f,
            &seed_service(),
            "img",
            name,
            &seed_mounts(),
            r,
            live,
            None,
        )
        .await
    }

    // Go: seedfile_test.go:260-285.
    #[tokio::test]
    async fn the_running_wallet_wins_over_a_stored_one_and_a_new_one() {
        let f = FakeSeedDaemon::default();
        let r = req(WALLET_GENERATE, "", PHRASE_B.as_str());
        let result = prepare(&f, "cashpilot-sia-hostd", Some(&r), PHRASE_A.as_str())
            .await
            .unwrap()
            .unwrap();
        assert!(result.created && result.migrated && result.phrase.is_empty());
        assert!(result.undo.is_none());
        f.with(|st| {
            // The file Go writes: yaml.v3 of {recoveryPhrase: <phrase>}.
            assert_eq!(
                String::from_utf8(st.files[FILE].clone()).unwrap(),
                format!("recoveryPhrase: {}\n", PHRASE_A.as_str())
            );
            assert_eq!(st.modes[FILE], 0o600);
            assert!(
                !st.calls.iter().any(|c| c.contains("wallet-new")),
                "{:?}",
                st.calls
            );
            assert_eq!(st.removed, ["cashpilot-sia-hostd-wallet"]);
            // The helper Go creates: never started, no network, nothing to escalate with.
            assert_eq!(st.calls, ["create cashpilot-sia-hostd-wallet"]);
        });
        assert_eq!(result.address, siaseed::address(PHRASE_A.as_str()).unwrap());
    }

    #[tokio::test]
    async fn the_file_helper_is_created_as_go_creates_it() {
        let f = FakeSeedDaemon::default();
        f.with(|st| {
            st.files.insert(
                FILE.into(),
                format!("recoveryPhrase: {}\n", PHRASE_A.as_str()).into_bytes(),
            )
        });
        // Keep the created options: make remove a no-op on the record by reading first.
        let opts = {
            let r = req(WALLET_KEEP, "", "");
            let cli = &f;
            remove_leftover_helper(cli, "n-wallet").await.unwrap();
            let id = create_file_helper(cli, "img", "n-wallet", &seed_mounts()[0], "/data")
                .await
                .unwrap();
            assert_eq!(id, "id-n-wallet");
            let o = f.with(|st| st.containers["n-wallet"].clone());
            remove_helper(cli, &id).await;
            let _ = r;
            o
        };
        assert_eq!(opts.entrypoint, Some(vec!["true".to_owned()]));
        assert_eq!(opts.labels[LABEL_WALLET_HELPER], "file");
        assert!(opts.network_disabled);
        assert_eq!(opts.host.network_mode, "none");
        assert_eq!(opts.host.cap_drop, ["ALL"]);
        assert_eq!(opts.host.security_opt, ["no-new-privileges:true"]);
        assert_eq!(opts.host.log_type, "json-file");
        assert_eq!((opts.host.memory, opts.host.pids_limit), (256 << 20, 64));
        assert_eq!(opts.host.mounts[0].target, "/data");
    }

    // Go: seedfile_test.go:289-309.
    #[tokio::test]
    async fn the_nodes_config_file_is_never_clobbered() {
        let f = FakeSeedDaemon::default();
        f.with(|st| {
            st.files
                .insert(FILE.into(), b"http:\n  address: :9980\n".to_vec())
        });
        let r = req(WALLET_IMPORT, PHRASE_A.as_str(), "");
        let result = prepare(&f, "n", Some(&r), "").await.unwrap().unwrap();
        assert!(result.created);
        let got = f.with(|st| String::from_utf8(st.files[FILE].clone()).unwrap());
        // yaml.v3 re-indents the nested block by four spaces.
        assert_eq!(
            got,
            format!(
                "http:\n    address: :9980\nrecoveryPhrase: {}\n",
                PHRASE_A.as_str()
            )
        );

        let f = FakeSeedDaemon::default();
        f.with(|st| st.files.insert(FILE.into(), b"- just\n- a list\n".to_vec()));
        let r = req(WALLET_GENERATE, "", "");
        let err = prepare(&f, "n", Some(&r), "").await.unwrap_err();
        assert_eq!(err.code(), Some("wallet_file_invalid"));
        assert!(err.to_string().contains("not a YAML mapping"), "{err}");
        assert_eq!(f.with(|st| st.writes), 0);
    }

    /// Imports PHRASE_A over a file holding `before`: the file after it.
    async fn import_over(before: &str) -> Result<String, SeedError> {
        let f = FakeSeedDaemon::default();
        f.with(|st| st.files.insert(FILE.into(), before.as_bytes().to_vec()));
        let r = req(WALLET_IMPORT, PHRASE_A.as_str(), "");
        let result = prepare(&f, "n", Some(&r), "").await;
        let after = f.with(|st| String::from_utf8(st.files[FILE].clone()).unwrap());
        match result {
            Ok(_) => Ok(after),
            Err(e) => {
                assert_eq!(f.with(|st| st.writes), 0, "a refusal writes nothing");
                assert_eq!(after, before);
                Err(e)
            }
        }
    }

    fn yaml(s: &str) -> serde_norway::Mapping {
        serde_norway::from_str(s).unwrap_or_else(|e| panic!("{e}: {s}"))
    }

    // Go yaml.v3 keeps the nested keys that are not text; it and this port refuse a
    // list or a mapping as a key.
    #[tokio::test]
    async fn nested_keys_that_are_not_text_are_kept() {
        let before = "extra: {a: s, 10: ten, 9: keep, '9': text, true: on, 1.5: f, null: n}\n";
        let after = import_over(before).await.unwrap();
        let mut want = yaml(before);
        want.insert("recoveryPhrase".into(), PHRASE_A.as_str().into());
        assert_eq!(yaml(&after), want);
        assert_eq!(
            after,
            format!(
                "extra:\n    null: n\n    true: on\n    1.5: f\n    9: keep\n    10: ten\n    '9': text\n    a: s\nrecoveryPhrase: {}\n",
                PHRASE_A.as_str()
            )
        );
        for before in ["extra: {? [a, b] : x}\n", "extra: {? {a: b} : x}\n"] {
            assert_eq!(
                import_over(before).await.unwrap_err().to_string(),
                "could not write the wallet file. Nothing was deployed"
            );
        }
    }

    #[tokio::test]
    async fn a_custom_tag_in_the_config_is_kept() {
        let before = "a: !foo bar\nb: !foo {x: 1}\nc: [!foo [1], !foo '2']\n";
        let after = import_over(before).await.unwrap();
        let mut want = yaml(before);
        want.insert("recoveryPhrase".into(), PHRASE_A.as_str().into());
        assert_eq!(yaml(&after), want);
    }

    // The mapping block is byte for byte what Go yaml.v3 writes for these values.
    #[tokio::test]
    async fn text_with_line_breaks_keeps_its_nesting() {
        let after = import_over(
            r#"http: {a: "a\nb", b: "a\n\nb\n", c: "a\n\n\n", d: "  lead\nb", e: "\nx", f: "a \nb"}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            after,
            format!(
                "http:\n    a: |-\n        a\n        b\n    b: |\n        a\n\n        b\n    c: |+\n        a\n\n\n    d: |4-\n          lead\n        b\n    e: |4-\n\n        x\n    f: \"a \\nb\"\nrecoveryPhrase: {}\n",
                PHRASE_A.as_str()
            )
        );
        let before = r#"{top: "x\ny\n", l: ["  x\ny", ["p\nq\n\n"], {k: "m\nn"}, "\n"], m: {"k\n1": {z: "a\r\nb"}}}"#;
        let after = import_over(before).await.unwrap();
        let mut want = yaml(before);
        want.insert("recoveryPhrase".into(), PHRASE_A.as_str().into());
        assert_eq!(yaml(&after), want, "{after}");
    }

    // The writer reads its own text back, so these ordinary values must survive it.
    #[tokio::test]
    async fn ordinary_configs_pass_the_readback() {
        let before = "a: &x {p: 1}\nb: {<<: *x, q: 2}\nc: .nan\nd: -.inf\ne: 1e3\nf: 2001-12-14\ng: 18446744073709551615\nh: ''\ni: []\nj: {}\nk: ~\nl: 'yes'\nm: '014'\nn: '# no comment'\no: \"tab\\there\"\np: 'caf\u{e9}'\n";
        let after = import_over(before).await.unwrap();
        let mut want = yaml(before);
        want.insert("recoveryPhrase".into(), PHRASE_A.as_str().into());
        assert_eq!(yaml(&after), want, "{after}");
        assert!(
            after.contains("\n    <<:\n"),
            "a merge stays a merge: {after}"
        );
    }

    // A file over the limit cannot be read back, so its phrase could not be shown again.
    #[tokio::test]
    async fn a_config_too_large_to_read_back_is_refused_before_the_write() {
        let refused = "could not write the wallet file. Nothing was deployed";
        // Small as a flow list, over 72,000 bytes as a block.
        let grows = format!("a: [{}]\n", vec!["0"; 9_000].join(","));
        assert!(grows.len() < MAX_SEED_FILE_BYTES);
        assert_eq!(import_over(&grows).await.unwrap_err().to_string(), refused);

        // The limit itself still fits, and one byte more does not.
        let phrase = format!("recoveryPhrase: {}\n", PHRASE_A.as_str());
        let room = MAX_SEED_FILE_BYTES - phrase.len() - "a: \n".len();
        let at_limit = import_over(&format!("a: {}\n", "x".repeat(room)))
            .await
            .unwrap();
        assert_eq!(at_limit.len(), MAX_SEED_FILE_BYTES);
        assert_eq!(
            import_over(&format!("a: {}\n", "x".repeat(room + 1)))
                .await
                .unwrap_err()
                .to_string(),
            refused
        );

        // A moved or a new wallet is refused the same way, and no helper stays behind.
        for (r, live) in [
            (req(WALLET_KEEP, "", ""), PHRASE_A.as_str()),
            (req(WALLET_GENERATE, "", ""), ""),
        ] {
            let f = FakeSeedDaemon::default();
            f.with(|st| {
                st.files.insert(FILE.into(), grows.clone().into_bytes());
                st.output = format!("Recovery Phrase: {}\n", PHRASE_B.as_str());
            });
            let err = prepare(&f, "n", Some(&r), live).await.unwrap_err();
            assert_eq!(err.to_string(), refused);
            f.with(|st| {
                assert_eq!(st.writes, 0);
                assert_eq!(st.files[FILE], grows.as_bytes());
                assert!(st.containers.is_empty());
            });
        }
    }

    #[test]
    fn a_long_wallet_file_name_is_kept_whole() {
        let name = format!("{}.yml", "n".repeat(97));
        assert_eq!(name.len(), 101);
        let got = tar::read_all(&secret_file_tar(&name, b"a: b\n")).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].name.as_str(), got[0].mode), (name.as_str(), 0o600));
        assert_eq!(got[0].data, b"a: b\n");
    }

    // Go: seedfile_test.go:313-333.
    #[tokio::test]
    async fn a_failed_generator_writes_nothing() {
        let f = FakeSeedDaemon::default();
        f.with(|st| {
            st.exit_code = 2;
            st.output = format!("Recovery Phrase: {}\n", PHRASE_B.as_str());
        });
        let r = req(WALLET_GENERATE, "", "");
        let err = prepare(&f, "n", Some(&r), "").await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "The node's image could not make a wallet (exit 2). Nothing was deployed."
        );
        assert!(!err.to_string().contains("abandon"));
        f.with(|st| {
            assert_eq!(st.writes, 0);
            assert!(st.containers.is_empty(), "{:?}", st.containers.keys());
            assert_eq!(
                st.calls,
                [
                    "create n-wallet",
                    "create n-wallet-new",
                    "start n-wallet-new"
                ]
            );
        });

        let f = FakeSeedDaemon::default();
        f.with(|st| st.output = "something else entirely\n".into());
        let err = prepare(&f, "n", Some(&r), "").await.unwrap_err();
        assert_eq!(err.code(), Some("wallet_generate"));
        assert_eq!(f.with(|st| st.writes), 0);
    }

    #[tokio::test]
    async fn a_new_wallet_is_written_and_shown_once() {
        let f = FakeSeedDaemon::default();
        let addr = siaseed::address(PHRASE_B.as_str()).unwrap();
        f.with(|st| {
            st.output = format!("Recovery Phrase: {}\nAddress {addr}\n", PHRASE_B.as_str())
        });
        let r = req(WALLET_GENERATE, "", "");
        let progress = std::sync::Mutex::new(Vec::new());
        let push = |l: String| progress.lock().unwrap().push(l);
        let result = prepare_wallet(
            &f,
            &seed_service(),
            "img",
            "n",
            &seed_mounts(),
            Some(&r),
            "",
            Some(&push),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(result.created && !result.migrated);
        assert_eq!(result.phrase, PHRASE_B.as_str());
        assert_eq!(result.address, addr);
        assert_eq!(
            *progress.lock().unwrap(),
            [
                "Creating a new wallet, offline",
                "Writing the wallet into Sia (hostd)'s data volume"
            ]
        );
        let gen_opts = f.with(|st| st.calls.clone());
        assert_eq!(
            gen_opts,
            [
                "create n-wallet",
                "create n-wallet-new",
                "start n-wallet-new"
            ]
        );
    }

    // Go: seedfile_test.go:337-346.
    #[tokio::test]
    async fn a_foreign_container_under_the_helpers_name_is_left_alone() {
        let f = FakeSeedDaemon::default();
        f.with(|st| {
            st.containers.insert(
                "n-wallet".into(),
                CreateOptions {
                    name: "n-wallet".into(),
                    labels: [("owner".to_owned(), "someone".to_owned())].into(),
                    ..Default::default()
                },
            )
        });
        let err = prepare(&f, "n", None, "").await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "n-wallet belongs to something else, so the wallet helper cannot use the name. Remove or rename it. Nothing was deployed"
        );
        assert!(f.with(|st| st.removed.is_empty()));
    }

    // Go: seedfile_test.go:348-364.
    #[tokio::test]
    async fn the_reveal_reads_only_its_own_container() {
        let f = FakeSeedDaemon::default();
        let labels: BTreeMap<String, String> = [
            (LABEL_MANAGED, "true"),
            (LABEL_RUNTIME, DESKTOP_RUNTIME),
            (LABEL_SERVICE, "sia-hostd"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
        f.with(|st| {
            st.files.insert(
                FILE.into(),
                format!("recoveryPhrase: {}\n", PHRASE_A.as_str()).into_bytes(),
            );
            st.containers.insert(
                "cashpilot-sia-hostd".into(),
                CreateOptions {
                    name: "cashpilot-sia-hostd".into(),
                    labels,
                    host: HelperHostConfig {
                        mounts: seed_mounts(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        });
        assert_eq!(
            read_wallet_seed(&f, "sia-hostd", &seed_service())
                .await
                .unwrap(),
            PHRASE_A.as_str()
        );
        f.with(|st| {
            st.containers
                .get_mut("cashpilot-sia-hostd")
                .unwrap()
                .labels
                .clear()
        });
        assert_eq!(
            read_wallet_seed(&f, "sia-hostd", &seed_service())
                .await
                .unwrap_err()
                .to_string(),
            "cashpilot-sia-hostd belongs to something else, so it was not read"
        );
        let empty = FakeSeedDaemon::default();
        let err = read_wallet_seed(&empty, "sia-hostd", &seed_service())
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some("wallet_missing"));
    }

    // Go: seedfile_test.go:369-395.
    #[tokio::test]
    async fn a_pasted_wallet_never_replaces_the_one_the_node_ran() {
        for (live, stored) in [(PHRASE_A.as_str(), ""), ("", PHRASE_A.as_str())] {
            let f = FakeSeedDaemon::default();
            let r = req(WALLET_IMPORT, PHRASE_B.as_str(), stored);
            let err = prepare(&f, "cashpilot-sia-hostd", Some(&r), live)
                .await
                .unwrap_err();
            assert_eq!(err.code(), Some("wallet_exists"));
            assert!(!err.to_string().contains("legal") && !err.to_string().contains("abandon"));
            assert!(f.with(|st| !st.files.contains_key(FILE)));

            let f = FakeSeedDaemon::default();
            let r = req(WALLET_IMPORT, PHRASE_A.as_str(), stored);
            let result = prepare(&f, "cashpilot-sia-hostd", Some(&r), live)
                .await
                .unwrap()
                .unwrap();
            assert!(result.migrated);
        }
    }

    // Go: seedfile_test.go:399-436.
    #[tokio::test]
    async fn a_failed_deploy_takes_its_new_wallet_back_out() {
        let cause = SeedError::Text("port is taken".into());
        let f = FakeSeedDaemon::default();
        f.with(|st| {
            st.files
                .insert(FILE.into(), b"http:\n  address: :9980\n".to_vec())
        });
        let r = req(WALLET_IMPORT, PHRASE_A.as_str(), "");
        let result = prepare(&f, "n", Some(&r), "").await.unwrap().unwrap();
        assert_eq!(result.undo(&f, cause.clone()).await, cause);
        assert_eq!(
            f.with(|st| st.files[FILE].clone()),
            b"http:\n  address: :9980\n"
        );

        let f = FakeSeedDaemon::default();
        let result = prepare(&f, "n", Some(&r), "").await.unwrap().unwrap();
        let _ = result.undo(&f, cause.clone()).await;
        assert_eq!(f.with(|st| st.files[FILE].clone()), b"{}\n");

        let f = FakeSeedDaemon::default();
        let r = req(WALLET_KEEP, "", PHRASE_A.as_str());
        let result = prepare(&f, "n", Some(&r), "").await.unwrap().unwrap();
        assert!(result.migrated);
        let _ = result.undo(&f, cause.clone()).await;
        assert!(
            f.with(|st| String::from_utf8(st.files[FILE].clone()).unwrap())
                .contains(PHRASE_A.as_str())
        );
        assert_eq!(WalletResult::default().undo(&f, cause.clone()).await, cause);
    }

    #[tokio::test]
    async fn a_failed_restore_says_the_new_wallet_stayed() {
        let f = FakeSeedDaemon::default();
        let r = req(WALLET_IMPORT, PHRASE_A.as_str(), "");
        let result = prepare(&f, "n", Some(&r), "").await.unwrap().unwrap();
        f.with(|st| {
            st.fail.insert("copyto".into(), "disk full".into());
        });
        let got = result
            .undo(&f, SeedError::Text("port is taken".into()))
            .await;
        assert_eq!(
            got.to_string(),
            "port is taken. The new wallet stays in /data/hostd.yml in the node's data volume and its seed phrase was not shown: deploy again and keep this node's wallet, then reveal its seed phrase from the service's card"
        );
    }

    #[test]
    fn check_wallet_request_refuses_before_anything_is_touched() {
        let svc = seed_service();
        assert!(check_wallet_request(&svc, None).is_ok());
        assert!(check_wallet_request(&svc, Some(&req("", "", ""))).is_ok());
        let e = check_wallet_request(&svc, Some(&req("swap", "", ""))).unwrap_err();
        assert_eq!(
            (e.code(), e.to_string().as_str()),
            (
                Some("wallet_mode"),
                "Unknown wallet choice \"swap\". Nothing was deployed."
            )
        );
        let e = check_wallet_request(&svc, Some(&req(WALLET_IMPORT, "  ", ""))).unwrap_err();
        assert_eq!(e.code(), Some("wallet_phrase"));
        let e = check_wallet_request(&svc, Some(&req(WALLET_IMPORT, "abandon abandon", "")))
            .unwrap_err();
        assert_eq!(
            e.to_string(),
            "That seed phrase cannot be used: a seed phrase has 12 words; this one has 2. Nothing was deployed."
        );
        let mut bad = svc.clone();
        bad.seed_vars[0].secret = false;
        bad.seed_vars[0].spec.words = 24;
        bad.seed_vars[0].spec.phrase_pattern = "(a)(b)".into();
        assert_eq!(
            bad.seed_file_problem(),
            "Sia (hostd): seed_file is only for a secret variable; seed_file.phrase_pattern must have exactly one group; seed_file.words must be 12 (the only length checked here)"
        );
    }

    #[test]
    fn strip_and_env_value_are_gos() {
        let env: BTreeMap<String, String> = [("HOSTD_WALLET_SEED", "x"), ("A", "1")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into();
        assert_eq!(
            strip_seed_vars(&seed_service(), &env)
                .keys()
                .collect::<Vec<_>>(),
            ["A"]
        );
        assert_eq!(
            seed_env_value(
                &["A=1".into(), "HOSTD_WALLET_SEED=a=b".into()],
                "HOSTD_WALLET_SEED"
            ),
            "a=b"
        );
        assert_eq!(
            std_copy(&[
                2, 0, 0, 0, 0, 0, 0, 1, b'e', 1, 0, 0, 0, 0, 0, 0, 2, b'o', b'k'
            ])
            .unwrap(),
            b"ok"
        );
        assert_eq!(path_dir("/data/hostd.yml"), "/data");
        assert_eq!(path_base("/data/hostd.yml"), "hostd.yml");
    }
}
