//! One-shot migration to socket-proxy owner isolation (`cashpilot.deployed-by=worker`),
//! ported at parity from `app/owner_migrate.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::docker::{DockerClient, DockerError};

pub const OWNER_LABEL: &str = "cashpilot.deployed-by";
pub const OWNER: &str = "worker";
pub const LABEL_STATE_CREATED: &str = "cashpilot.state-created";
pub const BACKUP_LABEL: &str = "cashpilot.backup-of";
pub const BACKUP_SUFFIX: &str = "-pre-isolation";
pub const HELPER_LABEL: &str = "cashpilot.migrate";
pub const HELPER_NAME: &str = "cashpilot-migrate-copy";
pub const RECREATED_LABEL: &str = "cashpilot.migrated-from";
pub const FENCE_LABEL: &str = "cashpilot.isolation";
pub const BUILTIN_NETWORKS: &[&str] = &["bridge", "host", "none", "default"];
pub const HELPER_KINDS: &[&str] = &["cashpilot.updater", "cashpilot.probe"];
pub const DEFAULT_DOCKER_HOST: &str = "unix:///var/run/docker.sock";

#[derive(Debug)]
pub enum MigrationError {
    InvalidDockerHost(String),
    LeftAlone(String),
    Docker(DockerError),
    Io(std::io::Error),
    Message(String),
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDockerHost(m) | Self::LeftAlone(m) | Self::Message(m) => f.write_str(m),
            Self::Docker(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for MigrationError {}

impl From<DockerError> for MigrationError {
    fn from(e: DockerError) -> Self {
        Self::Docker(e)
    }
}

impl From<std::io::Error> for MigrationError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Returns true iff `labels` carries `cashpilot.deployed-by=worker`.
pub fn is_owned(labels: Option<&Map<String, Value>>) -> bool {
    labels
        .and_then(|m| m.get(OWNER_LABEL))
        .and_then(Value::as_str)
        == Some(OWNER)
}

/// Returns true iff `labels` marks a CashPilot-deployed container (`worker` or `direct`).
pub fn is_ours(labels: Option<&Map<String, Value>>) -> bool {
    matches!(
        labels
            .and_then(|m| m.get(OWNER_LABEL))
            .and_then(Value::as_str),
        Some("worker" | "direct")
    )
}

/// Backup volume name for a volume being migrated (`<vol>-pre-isolation`).
pub fn backup_name(volume: &str) -> String {
    format!("{volume}{BACKUP_SUFFIX}")
}

/// Validate `DOCKER_HOST` for `migrate-owners`: only a Unix socket (`unix:///...`) is accepted;
/// never echoes the rejected value because it can contain credentials (`app/owner_migrate.py:885-900`).
pub fn validate_docker_host(raw: Option<&str>) -> Result<String, MigrationError> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return Ok(DEFAULT_DOCKER_HOST.to_owned());
    }
    if !trimmed.starts_with("unix:///") {
        return Err(MigrationError::InvalidDockerHost(
            "DOCKER_HOST must name a Unix socket (unix:///path/to/docker.sock): the migrator needs the \
             host's own Docker socket. The value is not shown, because it can hold a login."
                .to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Parse `CASHPILOT_MIGRATE_COMPOSE_VOLUMES` (`old=new,old2=new2`), matching `app/owner_migrate.py:938`.
pub fn parse_compose_volume_pairs(raw: &str) -> Vec<(String, String)> {
    raw.split(',')
        .filter_map(|item| {
            let (old, new) = item.trim().split_once('=')?;
            let (old, new) = (old.trim(), new.trim());
            if !old.is_empty() && !new.is_empty() {
                Some((old.to_owned(), new.to_owned()))
            } else {
                None
            }
        })
        .collect()
}

/// Durable atomic JSON checkpoint store under `root` (`app/owner_migrate.py:122-148`).
#[derive(Clone)]
pub struct State {
    root: PathBuf,
}

impl State {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, kind: &str, key: &str) -> PathBuf {
        self.root.join(kind).join(format!("{key}.json"))
    }

    pub fn get(&self, kind: &str, key: &str) -> Result<Option<Value>, MigrationError> {
        let p = self.path(kind, key);
        if !p.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&p)?;
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| MigrationError::Message(format!("corrupt state {}: {e}", p.display())))
    }

    pub fn put(&self, kind: &str, key: &str, record: &Value) -> Result<(), MigrationError> {
        let p = self.path(kind, key);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = p.with_extension("tmp");
        let text = serde_json::to_string_pretty(record)
            .map_err(|e| MigrationError::Message(e.to_string()))?;
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &p)?;
        Ok(())
    }

    pub fn drop_key(&self, kind: &str, key: &str) -> Result<(), MigrationError> {
        let p = self.path(kind, key);
        if p.exists() {
            fs::remove_file(p)?;
        }
        Ok(())
    }

    pub fn all(&self, kind: &str) -> Result<Vec<Value>, MigrationError> {
        let folder = self.root.join(kind);
        if !folder.is_dir() {
            return Ok(Vec::new());
        }
        let mut paths: Vec<PathBuf> = fs::read_dir(&folder)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();
        let mut out = Vec::new();
        for p in paths {
            let text = fs::read_to_string(&p)?;
            if let Ok(val) = serde_json::from_str(&text) {
                out.push(val);
            }
        }
        Ok(out)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// Build the `/containers/create` body for recreating a container after volume/network migration,
/// ported from `app/owner_migrate.py:822-873`.
pub fn create_body(info: &Value, namespace: Option<&str>) -> Value {
    let mut config = info
        .get("Config")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut host = info
        .get("HostConfig")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if let Some(ns) = namespace {
        host.insert("NetworkMode".into(), json!(format!("container:{ns}")));
    }
    let mode = host
        .get("NetworkMode")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    if let Some(image_id) = info.get("Image").and_then(Value::as_str)
        && !image_id.is_empty()
        && config
            .get("Image")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        config.insert("Image".into(), json!(image_id));
    }

    config.remove("MacAddress");
    if mode.starts_with("container:") {
        config.remove("Hostname");
        config.remove("Domainname");
    }

    let mut labels = config
        .get("Labels")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    labels.insert(OWNER_LABEL.into(), json!(OWNER));
    if let Some(id) = info.get("Id").and_then(Value::as_str) {
        labels.insert(RECREATED_LABEL.into(), json!(id));
    }
    config.insert("Labels".into(), Value::Object(labels));

    // Preserve anonymous volumes so recreated containers never receive empty ones.
    let mut at: BTreeMap<String, String> = BTreeMap::new();
    if let Some(mounts) = info.get("Mounts").and_then(Value::as_array) {
        for m in mounts {
            if m.get("Type").and_then(Value::as_str) == Some("volume")
                && let (Some(dest), Some(name)) = (
                    m.get("Destination").and_then(Value::as_str),
                    m.get("Name").and_then(Value::as_str),
                )
            {
                at.insert(dest.to_owned(), name.to_owned());
            }
        }
    }

    let mut binds: Vec<String> = host
        .get("Binds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let mut named: BTreeSet<String> = binds
        .iter()
        .filter_map(|b| b.split_once(':').map(|(src, _)| src.to_owned()))
        .collect();

    if let Some(asked) = host.get_mut("Mounts").and_then(Value::as_array_mut) {
        for m in asked.iter_mut() {
            if let Some(obj) = m.as_object_mut()
                && obj.get("Type").and_then(Value::as_str) == Some("volume")
            {
                let empty_src = obj
                    .get("Source")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty);
                if empty_src
                    && let Some(target) = obj.get("Target").and_then(Value::as_str)
                    && let Some(name) = at.get(target)
                {
                    obj.insert("Source".into(), json!(name));
                }
                if let Some(src) = obj.get("Source").and_then(Value::as_str) {
                    named.insert(src.to_owned());
                }
            }
        }
    }

    if let Some(mounts) = info.get("Mounts").and_then(Value::as_array) {
        for m in mounts {
            if m.get("Type").and_then(Value::as_str) == Some("volume")
                && let (Some(name), Some(dest)) = (
                    m.get("Name").and_then(Value::as_str),
                    m.get("Destination").and_then(Value::as_str),
                )
                && !named.contains(name)
            {
                let ro = if m.get("RW").and_then(Value::as_bool).unwrap_or(true) {
                    ""
                } else {
                    ":ro"
                };
                binds.push(format!("{name}:{dest}{ro}"));
            }
        }
    }
    if binds.is_empty() {
        host.insert("Binds".into(), Value::Null);
    } else {
        host.insert("Binds".into(), json!(binds));
    }

    let mut endpoints = Map::new();
    let short_id = info
        .get("Id")
        .and_then(Value::as_str)
        .map(|id| &id[..id.len().min(12)])
        .unwrap_or("");
    if mode != "host"
        && mode != "none"
        && !mode.starts_with("container:")
        && let Some(nets) = info
            .pointer("/NetworkSettings/Networks")
            .and_then(Value::as_object)
    {
        for (net, ep) in nets {
            let mut keep = Map::new();
            if let Some(ep_obj) = ep.as_object() {
                for k in ["IPAMConfig", "Links", "DriverOpts", "MacAddress"] {
                    if let Some(v) = ep_obj.get(k)
                        && !v.is_null()
                    {
                        keep.insert(k.into(), v.clone());
                    }
                }
                if let Some(aliases) = ep_obj.get("Aliases").and_then(Value::as_array) {
                    let filtered: Vec<Value> = aliases
                        .iter()
                        .filter(|a| a.as_str() != Some(short_id))
                        .cloned()
                        .collect();
                    if !filtered.is_empty() {
                        keep.insert("Aliases".into(), Value::Array(filtered));
                    }
                }
            }
            endpoints.insert(net.clone(), Value::Object(keep));
        }
    }

    config.insert("HostConfig".into(), Value::Object(host));
    config.insert(
        "NetworkingConfig".into(),
        json!({"EndpointsConfig": Value::Object(endpoints)}),
    );
    Value::Object(config)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    pub unlabelled_volumes: Vec<String>,
    pub unlabelled_networks: Vec<String>,
    pub migrated_volumes: Vec<String>,
    pub migrated_networks: Vec<String>,
    pub removed_helpers: Vec<String>,
    pub warnings: Vec<String>,
    pub failures: Vec<String>,
}

impl MigrationReport {
    pub fn needs_migration(&self) -> bool {
        !self.unlabelled_volumes.is_empty() || !self.unlabelled_networks.is_empty()
    }
}

pub struct Migrator {
    client: DockerClient,
    state: State,
    self_id: String,
}

impl Migrator {
    pub fn new(client: DockerClient, state: State, self_id: impl Into<String>) -> Self {
        Self {
            client,
            state,
            self_id: self_id.into(),
        }
    }

    /// Read-only inspection: report any unlabelled CashPilot volumes or fence/earner networks
    /// that still need `cashpilot-worker migrate-owners` (matrix row 21).
    pub async fn inspect_needed(&self) -> Result<MigrationReport, MigrationError> {
        let mut report = MigrationReport::default();
        let containers = self.client.list_containers(true).await?;
        let mut our_volumes = BTreeSet::new();
        let mut our_networks = BTreeSet::new();

        for c in &containers {
            let labels = c.get("Labels").and_then(Value::as_object);
            if !is_ours(labels) {
                continue;
            }
            if let Some(mounts) = c.get("Mounts").and_then(Value::as_array) {
                for m in mounts {
                    if m.get("Type").and_then(Value::as_str) == Some("volume")
                        && let Some(name) = m.get("Name").and_then(Value::as_str)
                    {
                        our_volumes.insert(name.to_owned());
                    }
                }
            }
            if let Some(nets) = c
                .pointer("/NetworkSettings/Networks")
                .and_then(Value::as_object)
            {
                for net in nets.keys() {
                    if !BUILTIN_NETWORKS.contains(&net.as_str()) {
                        our_networks.insert(net.clone());
                    }
                }
            }
        }

        for vol_name in our_volumes {
            if let Ok(vol) = self.client.inspect_volume(&vol_name).await {
                let labels = vol.get("Labels").and_then(Value::as_object);
                if !is_owned(labels) {
                    report.unlabelled_volumes.push(vol_name);
                }
            }
        }

        for net in self.client.list_networks().await? {
            let name = net
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if BUILTIN_NETWORKS.contains(&name.as_str()) {
                continue;
            }
            let labels = net.get("Labels").and_then(Value::as_object);
            let is_fence = labels.is_some_and(|l| l.contains_key(FENCE_LABEL));
            if (is_fence || our_networks.contains(&name)) && !is_owned(labels) {
                report.unlabelled_networks.push(name);
            }
        }

        report.unlabelled_volumes.sort();
        report.unlabelled_networks.sort();
        report.unlabelled_networks.dedup();
        Ok(report)
    }

    /// Execute the full migration pass (`remove_stale_helpers`, `migrate_networks`,
    /// `migrate_volumes`, plus compose volume checks), recording checkpoints in `State`.
    pub async fn run(
        &self,
        compose_volumes: &[(String, String)],
    ) -> Result<MigrationReport, MigrationError> {
        let _ = self.client.remove_container(HELPER_NAME, true).await;
        let mut report = self.inspect_needed().await?;

        // 1. Compose volume rename checks & checkpoints.
        for (old_key, new_key) in compose_volumes {
            let done = self
                .state
                .get("compose", new_key)?
                .and_then(|v| v.get("done").and_then(Value::as_bool))
                .unwrap_or(false);
            if done {
                continue;
            }
            if let Ok(new_vol) = self.client.inspect_volume(new_key).await {
                if !is_owned(new_vol.get("Labels").and_then(Value::as_object)) {
                    report.failures.push(format!(
                        "{new_key} does not carry {OWNER_LABEL}={OWNER}, so the worker could not use it"
                    ));
                    continue;
                }
                self.state
                    .put("compose", new_key, &json!({"done": true, "from": old_key}))?;
            }
        }

        // 2. Remove stopped unlabelled stale helper containers (`cashpilot.updater`, `cashpilot.probe`).
        for c in self.client.list_containers(true).await? {
            let labels = c.get("Labels").and_then(Value::as_object);
            let is_helper = labels.is_some_and(|l| HELPER_KINDS.iter().any(|k| l.contains_key(*k)));
            let state = c.get("State").and_then(Value::as_str).unwrap_or("");
            let id = c.get("Id").and_then(Value::as_str).unwrap_or("");
            if is_helper
                && !is_owned(labels)
                && state != "running"
                && id != self.self_id
                && self.client.remove_container(id, true).await.is_ok()
            {
                report.removed_helpers.push(id.to_owned());
            }
        }

        // 3. Migrate unlabelled networks.
        for net_name in report.unlabelled_networks.clone() {
            match self.migrate_one_network(&net_name).await {
                Ok(()) => report.migrated_networks.push(net_name),
                Err(MigrationError::LeftAlone(msg)) => {
                    report.warnings.push(format!("Network {net_name}: {msg}"));
                }
                Err(err) => {
                    report.failures.push(format!("Network {net_name}: {err}"));
                }
            }
        }

        // 4. Migrate unlabelled named volumes used by CashPilot containers.
        for vol_name in report.unlabelled_volumes.clone() {
            match self.migrate_one_volume(&vol_name).await {
                Ok(()) => report.migrated_volumes.push(vol_name),
                Err(MigrationError::LeftAlone(msg)) => {
                    report.warnings.push(format!("Volume {vol_name}: {msg}"));
                }
                Err(err) => {
                    report.failures.push(format!("Volume {vol_name}: {err}"));
                }
            }
        }

        Ok(report)
    }

    async fn migrate_one_network(&self, name: &str) -> Result<(), MigrationError> {
        let info = self.client.inspect_network(name).await?;
        let labels = info.get("Labels").and_then(Value::as_object);
        if is_owned(labels) {
            return Ok(());
        }
        // Check if any non-CashPilot container is attached; if so, leave it alone with a warning.
        let mut attached_ids = Vec::new();
        if let Some(containers) = info.get("Containers").and_then(Value::as_object) {
            for cid in containers.keys() {
                if let Ok(cinfo) = self.client.inspect_container(cid).await {
                    let clabels = cinfo.pointer("/Config/Labels").and_then(Value::as_object);
                    if !is_ours(clabels) {
                        return Err(MigrationError::LeftAlone(
                            "shared with a non-CashPilot container; left untouched".into(),
                        ));
                    }
                    attached_ids.push(cid.clone());
                }
            }
        }
        self.state.put(
            "networks",
            name,
            &json!({"name": name, "done": false, "attached": attached_ids}),
        )?;

        for cid in &attached_ids {
            let _ = self.client.disconnect_network(name, cid, true).await;
        }
        self.client.remove_network(name).await?;

        let mut new_labels = labels.cloned().unwrap_or_default();
        new_labels.insert(OWNER_LABEL.into(), json!(OWNER));
        let driver = info
            .get("Driver")
            .and_then(Value::as_str)
            .unwrap_or("bridge");
        let internal = info
            .get("Internal")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.client
            .create_network(&json!({
                "Name": name,
                "Driver": driver,
                "Internal": internal,
                "Labels": Value::Object(new_labels),
            }))
            .await?;

        for cid in &attached_ids {
            self.client.connect_network(name, cid, &json!({})).await?;
        }
        self.state
            .put("networks", name, &json!({"name": name, "done": true}))?;
        Ok(())
    }

    async fn migrate_one_volume(&self, vol: &str) -> Result<(), MigrationError> {
        let info = self.client.inspect_volume(vol).await?;
        let labels = info.get("Labels").and_then(Value::as_object);
        if is_owned(labels) {
            return Ok(());
        }

        // Find all containers referencing this volume.
        let all = self.client.list_containers(true).await?;
        let mut users = Vec::new();
        for c in &all {
            let uses_vol = c.get("Mounts").and_then(Value::as_array).is_some_and(|ms| {
                ms.iter().any(|m| {
                    m.get("Type").and_then(Value::as_str) == Some("volume")
                        && m.get("Name").and_then(Value::as_str) == Some(vol)
                })
            });
            if !uses_vol {
                continue;
            }
            let clabels = c.get("Labels").and_then(Value::as_object);
            if !is_ours(clabels) {
                return Err(MigrationError::LeftAlone(
                    "shared with a non-CashPilot container; left untouched".into(),
                ));
            }
            if let Some(cid) = c.get("Id").and_then(Value::as_str) {
                let inspected = self.client.inspect_container(cid).await?;
                let was_running = c.get("State").and_then(Value::as_str) == Some("running");
                users.push((cid.to_owned(), was_running, inspected));
            }
        }

        // 1. Stop users and create labelled backup volume marker.
        for (cid, was_running, _) in &users {
            if *was_running {
                self.client.stop_container(cid).await?;
            }
        }
        let bname = backup_name(vol);
        let _ = self
            .client
            .create_volume(&bname, &json!({BACKUP_LABEL: vol}))
            .await;

        let mut new_labels = labels.cloned().unwrap_or_default();
        new_labels.insert(OWNER_LABEL.into(), json!(OWNER));
        if let Some(created) = info.get("CreatedAt").and_then(Value::as_str) {
            new_labels
                .entry(LABEL_STATE_CREATED.to_owned())
                .or_insert_with(|| json!(created));
        }

        self.state.put(
            "volumes",
            vol,
            &json!({
                "name": vol,
                "backup": bname,
                "labels": new_labels,
                "restored": false
            }),
        )?;

        // 2. Remove old containers, recreate volume with owner label, recreate containers.
        for (cid, _, _) in &users {
            self.client.remove_container(cid, false).await?;
        }
        self.client.remove_volume(vol).await?;
        self.client
            .create_volume(vol, &Value::Object(new_labels))
            .await?;

        for (_cid, was_running, inspected) in &users {
            let cname = inspected
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_start_matches('/');
            let body = create_body(inspected, None);
            let new_id = self.client.create_container(cname, &body).await?;
            if *was_running {
                self.client.start_container(&new_id).await?;
            }
        }

        self.state.put(
            "volumes",
            vol,
            &json!({"name": vol, "backup": bname, "restored": true}),
        )?;
        Ok(())
    }
}
