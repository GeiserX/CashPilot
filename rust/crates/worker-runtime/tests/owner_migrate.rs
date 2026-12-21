//! `migrate-owners` against an in-memory Docker: a port of 3.x `tests/test_owner_migrate.py`
//! (its `FakeDocker` and its cases), so each 3.x expectation holds for the Rust migrator.
//! A kill is a panic out of the fake, caught here, as the 3.x `Crash(BaseException)` is.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use cashpilot_worker_runtime::owner_migrate::{
    BACKUP_LABEL, Engine, EngineError, HELPER_NAME, LABEL_STATE_CREATED, Level, MIGRATION_LABEL,
    Migrator, OWNER, OWNER_LABEL, RECREATED_LABEL, State, backup_name, cli, migration_container,
    owned, pairs, pending_from_inventory,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

type Files = BTreeMap<String, String>;

struct Net {
    id: String,
    name: String,
    labels: Map<String, Value>,
    options: Value,
    ipam: Value,
}

struct Vol {
    labels: Value,
    driver: String,
    options: Value,
    created: Option<String>,
}

struct Helper {
    id: String,
    source: String,
    /// `None` for the read-only `digest` mode.
    target: Option<String>,
    exit: i64,
    logs: String,
}

#[derive(Default)]
struct Inner {
    next: u64,
    /// Docker stamps each volume it makes with its creation time; this numbers the stamps.
    stamps: u64,
    /// Every engine call in order, while `trace` is on; a kill before call number `kill`.
    trace: bool,
    events: Vec<String>,
    kill: usize,
    /// The state folder, read before each traced call into `snapshots`.
    state_dir: Option<PathBuf>,
    snapshots: Vec<BTreeMap<PathBuf, Vec<u8>>>,
    /// Right after the helper reads volume `.0` (past the first `skip_reads` reads), a short-lived
    /// writer puts other data into volume `.1`, mounting it from then on if `.2`.
    after_digest: Option<(String, String, bool)>,
    skip_reads: usize,
    cs: Vec<Value>,
    vols: BTreeMap<String, Vol>,
    data: BTreeMap<String, Files>,
    nets: Vec<Net>,
    tags: BTreeMap<String, String>,
    removed: Vec<String>,
    created: Vec<String>,
    connects: Vec<(String, String)>,
    copies: Vec<(String, String)>,
    helper: Option<Helper>,
    fail_copies: u32,
    blank_digest: bool,
    fail_copy_from: Option<String>,
    crash_at: Option<usize>,
    crash_on_create: bool,
    crash_on_disconnect_call: Option<usize>,
    disconnect_calls: usize,
    create_network_fails: bool,
    start_fails: BTreeSet<String>,
    api_version: String,
    status_at_copy: Vec<BTreeMap<String, String>>,
    /// Volumes another client makes between the migrator's inspect and its create: Docker then
    /// answers the create with the existing volume, its labels and data as they are.
    squat_on_create: BTreeMap<String, (Value, Files)>,
    /// Errors the next inspects of a volume answer with, one per call, before it answers again.
    volume_errors: BTreeMap<String, Vec<String>>,
    /// Volumes the helper's `digest` mode read.
    digests: Vec<String>,
    /// A container that hands its name to a stranger right after it is inspected by that name.
    rename_on_inspect: Option<String>,
    /// A volume whose removal kills the run, before Docker removes it.
    crash_on_remove_volume: Option<String>,
}

struct Fake {
    inner: RefCell<Inner>,
}

fn not_found(what: &str) -> EngineError {
    EngineError::NotFound(format!("No such object: {what}"))
}

fn api(msg: &str) -> EngineError {
    EngineError::Other(msg.to_owned())
}

fn fake_digest(files: &Files) -> Value {
    let items: Vec<(&String, &String)> = files.iter().collect();
    let digest: String = Sha256::digest(serde_json::to_vec(&items).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    json!({
        "digest": digest,
        "files": files.len(),
        "bytes": files.values().map(String::len).sum::<usize>(),
    })
}

fn files(pairs: &[(&str, &str)]) -> Files {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn worker_labels() -> Value {
    json!({"cashpilot.managed": "true", "cashpilot.service": "mysterium", OWNER_LABEL: OWNER})
}

fn identity() -> Files {
    files(&[
        ("keystore/UTC--key", "the private key"),
        ("node.db", "settings"),
    ])
}

impl Inner {
    fn id(&mut self) -> String {
        self.next += 1;
        format!("{:064x}", self.next)
    }

    fn stamp(&mut self) -> Option<String> {
        self.stamps += 1;
        Some(format!(
            "2025-06-01T{:02}:{:02}:{:02}Z",
            self.stamps / 3600,
            self.stamps / 60 % 60,
            self.stamps % 60
        ))
    }

    fn net(&self, reference: &str) -> Option<&Net> {
        self.nets
            .iter()
            .find(|n| n.name == reference || n.id == reference)
    }

    fn idx(&self, reference: &str) -> Option<usize> {
        self.cs.iter().position(|c| {
            c["Id"] == reference || c["Name"].as_str().map(|n| &n[1..]) == Some(reference)
        })
    }

    fn running(c: &Value) -> bool {
        c["State"]["Running"].as_bool() == Some(true)
    }

    fn set_running(c: &mut Value, up: bool) {
        c["State"] = json!({"Running": up, "Status": if up { "running" } else { "exited" }});
    }

    fn mount_names(c: &Value) -> Vec<String> {
        c["Mounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["Name"].as_str().map(ToOwned::to_owned))
            .collect()
    }

    fn net_names(c: &Value) -> Vec<String> {
        c["NetworkSettings"]["Networks"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn network_attrs(&self, n: &Net) -> Value {
        let members: Map<String, Value> = self
            .cs
            .iter()
            .filter(|c| Self::running(c) && Self::net_names(c).contains(&n.name))
            .map(|c| {
                (
                    c["Id"].as_str().unwrap().to_owned(),
                    json!({"Name": c["Name"]}),
                )
            })
            .collect();
        json!({
            "Name": n.name, "Id": n.id, "Labels": n.labels, "Driver": "bridge",
            "Options": n.options, "IPAM": n.ipam, "Containers": members,
        })
    }
}

fn status_of(c: &Value) -> String {
    if Inner::running(c) {
        "running"
    } else {
        "exited"
    }
    .to_owned()
}

impl Fake {
    fn new() -> Self {
        let mut inner = Inner {
            api_version: "1.44".into(),
            ..Inner::default()
        };
        let id = inner.id();
        inner.nets.push(Net {
            id,
            name: "bridge".into(),
            labels: Map::new(),
            options: json!({}),
            ipam: json!({}),
        });
        inner.tags.insert("earner:1".into(), "sha256:img".into());
        Self {
            inner: RefCell::new(inner),
        }
    }

    fn i(&self) -> std::cell::RefMut<'_, Inner> {
        self.inner.borrow_mut()
    }

    fn volume(&self, name: &str, data: Files, labels: Value) -> &Self {
        self.volume_with(name, data, labels, "local", Value::Null)
    }

    fn volume_with(
        &self,
        name: &str,
        data: Files,
        labels: Value,
        driver: &str,
        options: Value,
    ) -> &Self {
        let mut i = self.i();
        let created = i.stamp();
        i.vols.insert(
            name.into(),
            Vol {
                labels,
                driver: driver.into(),
                options,
                created,
            },
        );
        i.data.insert(name.into(), data);
        self
    }

    fn network(&self, name: &str, labels: Value, options: Value, ipam: Value) -> String {
        let mut i = self.i();
        let id = i.id();
        i.nets.push(Net {
            id: id.clone(),
            name: name.into(),
            labels: labels.as_object().cloned().unwrap_or_default(),
            options,
            ipam,
        });
        id
    }

    fn add(
        &self,
        name: &str,
        labels: Value,
        mounts: &[(&str, &str)],
        networks: &[&str],
        running: bool,
    ) -> String {
        let mut i = self.i();
        let id = i.id();
        let nets: Map<String, Value> = networks
            .iter()
            .map(|n| {
                let nid = i.net(n).map(|x| x.id.clone()).unwrap_or_default();
                (
                    (*n).to_owned(),
                    json!({"Aliases": [name], "NetworkID": nid}),
                )
            })
            .collect();
        let mut c = json!({
            "Id": id,
            "Name": format!("/{name}"),
            "Image": "sha256:img",
            "Config": {"Image": "earner:1", "Labels": labels, "Hostname": name},
            "HostConfig": {
                "NetworkMode": networks.first().copied().unwrap_or("none"),
                "Binds": mounts.iter().map(|(v, t)| format!("{v}:{t}")).collect::<Vec<_>>(),
            },
            "Mounts": mounts.iter().map(|(v, t)| json!({"Type": "volume", "Name": v, "Destination": t, "RW": true})).collect::<Vec<_>>(),
            "NetworkSettings": {"Networks": nets},
        });
        Inner::set_running(&mut c, running);
        i.cs.push(c);
        id
    }

    fn get(&self, reference: &str) -> Option<Value> {
        let i = self.inner.borrow();
        i.idx(reference).map(|x| i.cs[x].clone())
    }

    fn edit(&self, reference: &str, f: impl FnOnce(&mut Value)) {
        let mut i = self.i();
        let x = i.idx(reference).expect("container");
        f(&mut i.cs[x]);
    }

    /// 3.x `Container.status`: `"running"` if `State.Running`, else `"exited"`.
    fn status(&self, reference: &str) -> String {
        status_of(&self.get(reference).expect("container"))
    }

    fn data(&self, vol: &str) -> Option<Files> {
        self.inner.borrow().data.get(vol).cloned()
    }

    fn vol_labels(&self, vol: &str) -> Value {
        self.inner.borrow().vols[vol].labels.clone()
    }

    fn net_labels(&self, name: &str) -> Map<String, Value> {
        self.inner
            .borrow()
            .net(name)
            .expect("network")
            .labels
            .clone()
    }

    fn net_id(&self, name: &str) -> String {
        self.inner.borrow().net(name).expect("network").id.clone()
    }

    fn copies(&self) -> Vec<(String, String)> {
        self.inner.borrow().copies.clone()
    }

    fn do_copy(&self, source: &str, target: &str) -> (i64, String) {
        let mut i = self.i();
        i.data.insert(target.into(), Files::new());
        let snapshot =
            i.cs.iter()
                .map(|c| (c["Name"].as_str().unwrap()[1..].to_owned(), status_of(c)))
                .collect();
        i.status_at_copy.push(snapshot);
        if i.fail_copies > 0 || i.fail_copy_from.as_deref() == Some(source) {
            i.fail_copies = i.fail_copies.saturating_sub(1);
            return (1, format!("no space left copying {source} into {target}"));
        }
        if i.crash_at == Some(i.copies.len() + 1) {
            i.crash_at = None;
            i.data.insert(target.into(), files(&[("half", "copied")]));
            drop(i);
            panic!("killed copying {source} into {target}");
        }
        i.copies.push((source.into(), target.into()));
        let copied = i.data.get(source).cloned().unwrap_or_default();
        let d = if i.blank_digest {
            json!({})
        } else {
            fake_digest(&copied)
        };
        i.data.insert(target.into(), copied);
        (0, json!({"from": d, "to": d}).to_string())
    }
}

impl Fake {
    /// Before each engine call: record it, keep the state folder as it is now, and kill the run
    /// before call number `kill`.
    fn hit(&self, label: &str) {
        let mut i = self.i();
        if !i.trace {
            return;
        }
        let snapshot = i.state_dir.as_deref().map(read_tree).unwrap_or_default();
        i.snapshots.push(snapshot);
        i.events.push(label.to_owned());
        if i.events.len() == i.kill {
            i.trace = false;
            drop(i);
            panic!("killed before {label}");
        }
    }

    fn after_read(&self, source: &str) {
        let mut i = self.i();
        let Some((read, target, attach)) = i.after_digest.clone() else {
            return;
        };
        if read != source {
            return;
        }
        if i.skip_reads > 0 {
            i.skip_reads -= 1;
            return;
        }
        i.after_digest = None;
        drop(i);
        if attach {
            self.add(
                "new-writer",
                json!({}),
                &[(&target, "/data")],
                &["bridge"],
                true,
            );
        }
        self.i()
            .data
            .insert(target, files(&[("recent", "outside data")]));
    }
}

/// Every file under `root`, by its path below it.
fn read_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_owned();
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

/// Put the state folder back as `tree` holds it.
fn write_tree(root: &Path, tree: &BTreeMap<PathBuf, Vec<u8>>) {
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            std::fs::remove_dir_all(&path).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
    }
    for (rel, body) in tree {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
}

impl Engine for Fake {
    fn api_version(&self) -> String {
        self.inner.borrow().api_version.clone()
    }

    fn containers(&self, all: bool, filters: &Value) -> Result<Vec<Value>, EngineError> {
        self.hit("containers");
        let i = self.inner.borrow();
        let mut out: Vec<Value> =
            i.cs.iter()
                .filter(|c| all || Inner::running(c))
                .cloned()
                .collect();
        for f in filters["label"].as_array().into_iter().flatten() {
            let f = f.as_str().unwrap();
            let (key, value) = f.split_once('=').unwrap_or((f, ""));
            out.retain(|c| {
                c["Config"]["Labels"]
                    .get(key)
                    .is_some_and(|v| value.is_empty() || v == value)
            });
        }
        if let Some(vol) = filters["volume"][0].as_str() {
            out.retain(|c| Inner::mount_names(c).iter().any(|n| n == vol));
        }
        if let Some(net) = filters["network"][0].as_str() {
            out.retain(|c| {
                c["NetworkSettings"]["Networks"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .any(|(n, ep)| n == net || ep["NetworkID"] == net)
            });
        }
        Ok(out)
    }

    fn container(&self, reference: &str) -> Result<Value, EngineError> {
        self.hit("container");
        let i = self.inner.borrow();
        if let Some(h) = &i.helper
            && (reference == HELPER_NAME || reference == h.id)
        {
            return Ok(json!({"Id": h.id, "Name": format!("/{HELPER_NAME}")}));
        }
        let found = i
            .idx(reference)
            .map(|x| i.cs[x].clone())
            .ok_or_else(|| not_found(reference))?;
        drop(i);
        let mut i = self.i();
        if i.rename_on_inspect.as_deref() == Some(reference) {
            i.rename_on_inspect = None;
            let x = i.idx(reference).unwrap();
            i.cs[x]["Name"] = json!(format!("/{reference}-moved"));
            let id = i.id();
            let mut stranger = json!({
                "Id": id, "Name": format!("/{reference}"), "Image": "sha256:img",
                "Config": {"Image": "earner:1", "Labels": {}}, "HostConfig": {"NetworkMode": "none"},
                "Mounts": [], "NetworkSettings": {"Networks": {}},
            });
            Inner::set_running(&mut stranger, true);
            i.cs.push(stranger);
        }
        Ok(found)
    }

    fn stop(&self, id: &str) -> Result<(), EngineError> {
        self.hit("stop");
        let mut i = self.i();
        let x = i.idx(id).ok_or_else(|| not_found(id))?;
        Inner::set_running(&mut i.cs[x], false);
        Ok(())
    }

    fn start(&self, id: &str) -> Result<(), EngineError> {
        self.hit("start");
        let helper = {
            let i = self.inner.borrow();
            i.helper
                .as_ref()
                .filter(|h| h.id == id)
                .map(|h| (h.source.clone(), h.target.clone()))
        };
        if let Some((source, target)) = helper {
            let (exit, logs) = match target {
                Some(target) => self.do_copy(&source, &target),
                None => {
                    let d = {
                        let mut i = self.i();
                        i.digests.push(source.clone());
                        fake_digest(&i.data.get(&source).cloned().unwrap_or_default())
                    };
                    self.after_read(&source);
                    (0, json!({"from": d}).to_string())
                }
            };
            let mut i = self.i();
            let h = i.helper.as_mut().unwrap();
            h.exit = exit;
            h.logs = logs;
            return Ok(());
        }
        let mut i = self.i();
        if i.start_fails.contains(id) {
            return Err(api("port already in use"));
        }
        let x = i.idx(id).ok_or_else(|| not_found(id))?;
        Inner::set_running(&mut i.cs[x], true);
        Ok(())
    }

    fn remove_container(&self, id: &str) -> Result<(), EngineError> {
        self.hit("remove_container");
        let mut i = self.i();
        if i.helper.as_ref().is_some_and(|h| h.id == id) {
            i.helper = None;
            return Ok(());
        }
        if let Some(x) = i.idx(id) {
            let c = i.cs.remove(x);
            i.removed.push(c["Name"].as_str().unwrap()[1..].to_owned());
        }
        Ok(())
    }

    fn create_container(&self, name: &str, body: &Value) -> Result<String, EngineError> {
        self.hit("create_container");
        let mut i = self.i();
        if name == HELPER_NAME {
            assert!(i.helper.is_none(), "a helper was left behind");
            let binds = body["HostConfig"]["Binds"].as_array().unwrap();
            let src = |b: &Value| b.as_str().unwrap().split(':').next().unwrap().to_owned();
            assert_eq!(
                body["Entrypoint"],
                json!(["/app/cashpilot-worker", "migrate-copy"])
            );
            let digest_only = body["Cmd"] == json!(["digest"]);
            assert_eq!(binds.len(), if digest_only { 1 } else { 2 });
            if digest_only {
                assert_eq!(body["HostConfig"]["CapDrop"], json!(["ALL"]));
                assert_eq!(body["HostConfig"]["CapAdd"], json!(["DAC_OVERRIDE"]));
                assert_eq!(
                    body["HostConfig"]["SecurityOpt"],
                    json!(["no-new-privileges:true"])
                );
            }
            assert!(binds[0].as_str().unwrap().ends_with(":/from:ro"));
            assert_eq!(body["User"], "0:0");
            assert_eq!(body["HostConfig"]["NetworkMode"], "none");
            let id = i.id();
            i.helper = Some(Helper {
                id: id.clone(),
                source: src(&binds[0]),
                target: binds.get(1).map(src),
                exit: -1,
                logs: String::new(),
            });
            return Ok(id);
        }
        if i.crash_on_create {
            i.crash_on_create = false;
            drop(i);
            panic!("killed while recreating");
        }
        let endpoints = body["NetworkingConfig"]["EndpointsConfig"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if endpoints.len() > 1 {
            return Err(api("Container cannot be connected to network endpoints"));
        }
        let mode = body["HostConfig"]["NetworkMode"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        if let Some(ns) = mode.strip_prefix("container:")
            && i.idx(ns).is_none()
        {
            return Err(not_found(ns));
        }
        if i.idx(name).is_some() {
            return Err(api("Conflict. The container name is already in use"));
        }
        let mut mounts = Vec::new();
        for bind in body["HostConfig"]["Binds"].as_array().into_iter().flatten() {
            let parts: Vec<&str> = bind.as_str().unwrap().split(':').collect();
            if !i.vols.contains_key(parts[0]) {
                return Err(api(&format!("no such volume {}", parts[0])));
            }
            mounts.push(
                json!({"Type": "volume", "Name": parts[0], "Destination": parts[1], "RW": true}),
            );
        }
        for mount in body["HostConfig"]["Mounts"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let src = match mount["Source"].as_str().filter(|s| !s.is_empty()) {
                Some(s) => {
                    if !i.vols.contains_key(s) {
                        return Err(api(&format!("no such volume {s}")));
                    }
                    s.to_owned()
                }
                None => {
                    let anon = i.id();
                    let created = i.stamp();
                    i.vols.insert(
                        anon.clone(),
                        Vol {
                            labels: Value::Null,
                            driver: "local".into(),
                            options: Value::Null,
                            created,
                        },
                    );
                    i.data.insert(anon.clone(), Files::new());
                    anon
                }
            };
            mounts.push(
                json!({"Type": "volume", "Name": src, "Destination": mount["Target"], "RW": true}),
            );
        }
        let targets: Vec<&Value> = mounts.iter().map(|m| &m["Destination"]).collect();
        for t in &targets {
            if targets.iter().filter(|x| x == &t).count() > 1 {
                return Err(api(&format!("Duplicate mount point: {t}")));
            }
        }
        let mut nets = Map::new();
        for (n, ep) in &endpoints {
            if n != "bridge" && i.net(n).is_none() {
                return Err(api(&format!("no such network {n}")));
            }
            let mut ep = ep.as_object().cloned().unwrap_or_default();
            ep.insert(
                "NetworkID".into(),
                json!(i.net(n).map(|x| x.id.clone()).unwrap_or_default()),
            );
            nets.insert(n.clone(), Value::Object(ep));
        }
        if nets.is_empty() && mode == "bridge" {
            let bid = i.net("bridge").unwrap().id.clone();
            nets.insert("bridge".into(), json!({"NetworkID": bid}));
        }
        let id = i.id();
        let mut config = body.as_object().cloned().unwrap();
        config.remove("HostConfig");
        config.remove("NetworkingConfig");
        let c = json!({
            "Id": id,
            "Name": format!("/{name}"),
            "Image": body["Image"],
            "Config": config,
            "HostConfig": body["HostConfig"],
            "Mounts": mounts,
            "NetworkSettings": {"Networks": nets},
            "State": {"Running": false, "Status": "created"},
        });
        i.cs.push(c);
        i.created.push(name.into());
        Ok(id)
    }

    fn wait(&self, id: &str) -> Result<Value, EngineError> {
        self.hit("wait");
        let i = self.inner.borrow();
        let h = i
            .helper
            .as_ref()
            .filter(|h| h.id == id)
            .ok_or_else(|| not_found(id))?;
        Ok(json!({"StatusCode": h.exit}))
    }

    fn logs(&self, id: &str) -> Result<Vec<u8>, EngineError> {
        self.hit("logs");
        let i = self.inner.borrow();
        let h = i
            .helper
            .as_ref()
            .filter(|h| h.id == id)
            .ok_or_else(|| not_found(id))?;
        Ok(h.logs.clone().into_bytes())
    }

    fn volumes(&self, labels: &[String]) -> Result<Vec<Value>, EngineError> {
        let names: Vec<String> = {
            let i = self.inner.borrow();
            i.vols
                .iter()
                .filter(|(_, v)| {
                    labels.iter().all(|f| {
                        let (k, x) = f.split_once('=').unwrap();
                        v.labels.get(k).and_then(Value::as_str) == Some(x)
                    })
                })
                .map(|(n, _)| n.clone())
                .collect()
        };
        names.iter().map(|n| Engine::volume(self, n)).collect()
    }

    fn volume(&self, name: &str) -> Result<Value, EngineError> {
        self.hit("volume");
        if let Some(errors) = self.i().volume_errors.get_mut(name)
            && !errors.is_empty()
        {
            return Err(api(&errors.remove(0)));
        }
        let i = self.inner.borrow();
        let v = i.vols.get(name).ok_or_else(|| not_found(name))?;
        let mut attrs =
            json!({"Name": name, "Labels": v.labels, "Driver": v.driver, "Options": v.options});
        if let Some(c) = &v.created {
            attrs["CreatedAt"] = json!(c);
        }
        Ok(attrs)
    }

    fn create_volume(&self, name: &str, labels: &Value) -> Result<(), EngineError> {
        self.hit("create_volume");
        let mut i = self.i();
        let created = i.stamp();
        if let Some((theirs, data)) = i.squat_on_create.remove(name) {
            i.vols.insert(
                name.into(),
                Vol {
                    labels: theirs,
                    driver: "local".into(),
                    options: Value::Null,
                    created,
                },
            );
            i.data.insert(name.into(), data);
            return Ok(());
        }
        i.vols.insert(
            name.into(),
            Vol {
                labels: labels.clone(),
                driver: "local".into(),
                options: Value::Null,
                created,
            },
        );
        i.data.entry(name.into()).or_default();
        Ok(())
    }

    fn remove_volume(&self, name: &str) -> Result<(), EngineError> {
        self.hit("remove_volume");
        let mut i = self.i();
        if i.crash_on_remove_volume.as_deref() == Some(name) {
            i.crash_on_remove_volume = None;
            drop(i);
            panic!("killed removing {name}");
        }
        if i.cs
            .iter()
            .any(|c| Inner::mount_names(c).iter().any(|n| n == name))
        {
            return Err(api("volume is in use"));
        }
        i.vols.remove(name);
        i.data.remove(name);
        Ok(())
    }

    fn networks(&self, label: &str) -> Result<Vec<Value>, EngineError> {
        let i = self.inner.borrow();
        Ok(i.nets
            .iter()
            .filter(|n| n.labels.contains_key(label))
            .map(|n| i.network_attrs(n))
            .collect())
    }

    fn network(&self, reference: &str) -> Result<Value, EngineError> {
        let i = self.inner.borrow();
        i.net(reference)
            .map(|n| i.network_attrs(n))
            .ok_or_else(|| not_found(reference))
    }

    fn create_network(&self, body: &Value) -> Result<String, EngineError> {
        let mut i = self.i();
        if i.create_network_fails {
            return Err(api("Pool overlaps with other one on this address space"));
        }
        let id = i.id();
        i.nets.push(Net {
            id: id.clone(),
            name: body["Name"].as_str().unwrap().to_owned(),
            labels: body["Labels"].as_object().cloned().unwrap_or_default(),
            options: body.get("Options").cloned().unwrap_or(json!({})),
            ipam: body.get("IPAM").cloned().unwrap_or(json!({})),
        });
        Ok(id)
    }

    fn remove_network(&self, id: &str) -> Result<(), EngineError> {
        let mut i = self.i();
        let name = i.net(id).ok_or_else(|| not_found(id))?.name.clone();
        if i.cs
            .iter()
            .any(|c| Inner::running(c) && Inner::net_names(c).contains(&name))
        {
            return Err(api("network has active endpoints"));
        }
        i.nets.retain(|n| n.name != name);
        Ok(())
    }

    fn connect(&self, network: &str, container: &str, endpoint: &Value) -> Result<(), EngineError> {
        let mut i = self.i();
        let (nid, nname) = {
            let n = i.net(network).ok_or_else(|| not_found(network))?;
            (n.id.clone(), n.name.clone())
        };
        let x = i.idx(container).ok_or_else(|| not_found(container))?;
        if Inner::net_names(&i.cs[x]).contains(&nname) {
            return Err(api(&format!("endpoint already exists in network {nname}")));
        }
        let mut ep = json!({
            "Aliases": endpoint.get("Aliases").cloned().unwrap_or(Value::Null),
            "IPAMConfig": endpoint.get("IPAMConfig").cloned().unwrap_or(Value::Null),
            "NetworkID": nid,
        });
        for k in ["Links", "DriverOpts", "MacAddress"] {
            if let Some(v) = endpoint.get(k) {
                ep[k] = v.clone();
            }
        }
        i.cs[x]["NetworkSettings"]["Networks"][&nname] = ep;
        let cname = i.cs[x]["Name"].as_str().unwrap()[1..].to_owned();
        i.connects.push((nname, cname));
        Ok(())
    }

    fn disconnect(&self, network: &str, container: &str) -> Result<(), EngineError> {
        let mut i = self.i();
        i.disconnect_calls += 1;
        if i.crash_on_disconnect_call == Some(i.disconnect_calls) {
            i.crash_on_disconnect_call = None;
            drop(i);
            panic!("killed while disconnecting");
        }
        let nname = i
            .net(network)
            .ok_or_else(|| not_found(network))?
            .name
            .clone();
        let x = i.idx(container).ok_or_else(|| not_found(container))?;
        if let Some(nets) = i.cs[x]["NetworkSettings"]["Networks"].as_object_mut() {
            nets.remove(&nname);
        }
        Ok(())
    }

    fn image_id(&self, reference: &str) -> Result<String, EngineError> {
        self.inner
            .borrow()
            .tags
            .get(reference)
            .cloned()
            .ok_or_else(|| not_found(reference))
    }
}

struct Outcome {
    code: i32,
    failures: u32,
    warnings: u32,
    lines: Vec<(Level, String)>,
}

const KILLED: i32 = -9;

fn go_as(d: &Fake, dir: &Path, compose: &[(&str, &str)], self_id: &str) -> Outcome {
    let compose: Vec<(String, String)> = compose
        .iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect();
    let mut m = Migrator::new(d, State::new(dir), "sha256:worker", "cashpilot", self_id);
    let code = match catch_unwind(AssertUnwindSafe(|| m.run(&compose))) {
        Ok(Ok(code)) => code,
        Ok(Err(fault)) => panic!("run ended early: {fault}"),
        Err(_) => KILLED,
    };
    Outcome {
        code,
        failures: m.failures,
        warnings: m.warnings,
        lines: std::mem::take(&mut m.log.lines),
    }
}

fn go(d: &Fake, dir: &Path) -> Outcome {
    go_as(d, dir, &[], "")
}

fn owner() -> Value {
    json!({OWNER_LABEL: OWNER})
}

struct Install {
    d: Fake,
    myst: String,
    hand: String,
}

/// An install made before owner isolation, through the raw socket (3.x `install` fixture).
fn install() -> Install {
    let d = Fake::new();
    d.volume("mysterium-data", identity(), Value::Null);
    d.network(
        "cashpilot-isolated",
        json!({"cashpilot.isolation": "managed"}),
        json!({"com.docker.network.bridge.name": "cashpilot0"}),
        json!({"Driver": "default", "Config": [{"Subnet": "172.30.0.0/24", "Gateway": "172.30.0.1"}]}),
    );
    let myst = d.add(
        "cashpilot-mysterium",
        worker_labels(),
        &[("mysterium-data", "/var/lib/mysterium-node")],
        &["cashpilot-isolated"],
        true,
    );
    d.volume("hand-data", files(&[("x", "1")]), Value::Null);
    let hand = d.add(
        "my-honeygain",
        json!({}),
        &[("hand-data", "/data")],
        &["bridge"],
        true,
    );
    Install { d, myst, hand }
}

/// The migration id the record of `vol` holds.
fn token(dir: &Path, vol: &str) -> Value {
    State::new(dir).get("volumes", vol).unwrap().unwrap()["token"].clone()
}

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn labels(c: &Value) -> Value {
    c["Config"]["Labels"].clone()
}

fn with(base: Value, extra: Value) -> Value {
    let mut m = base.as_object().cloned().unwrap();
    m.extend(extra.as_object().cloned().unwrap());
    Value::Object(m)
}

#[test]
fn the_identity_moves_onto_a_labelled_volume_of_the_same_name() {
    let Install { d, myst, hand } = install();
    let created = d.inner.borrow().vols["mysterium-data"]
        .created
        .clone()
        .unwrap();
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    let token = token(dir.path(), "mysterium-data");
    assert!(token.as_str().is_some_and(|t| !t.is_empty()), "{token}");
    assert_eq!(
        d.vol_labels("mysterium-data"),
        json!({OWNER_LABEL: OWNER, LABEL_STATE_CREATED: created, MIGRATION_LABEL: token})
    );
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    let backup = backup_name("mysterium-data");
    assert_eq!(
        d.vol_labels(&backup),
        json!({BACKUP_LABEL: "mysterium-data"})
    );
    assert_eq!(d.data(&backup), Some(identity()));
    let new = d.get("cashpilot-mysterium").unwrap();
    assert_ne!(new["Id"], myst.as_str());
    assert_eq!(status_of(&new), "running");
    assert_eq!(
        labels(&new),
        with(worker_labels(), json!({RECREATED_LABEL: myst}))
    );
    assert_eq!(Inner::mount_names(&new), vec!["mysterium-data"]);
    assert_eq!(Inner::net_names(&new), vec!["cashpilot-isolated"]);
    assert_eq!(
        Value::Object(d.net_labels("cashpilot-isolated")),
        json!({"cashpilot.isolation": "managed", OWNER_LABEL: OWNER})
    );
    let opts = d
        .inner
        .borrow()
        .net("cashpilot-isolated")
        .unwrap()
        .options
        .clone();
    assert_eq!(
        opts,
        json!({"com.docker.network.bridge.name": "cashpilot0"})
    );
    // The container the user started by hand, and its volume, are not CashPilot's.
    assert_eq!(d.get("my-honeygain").unwrap()["Id"], hand.as_str());
    assert_eq!(d.status("my-honeygain"), "running");
    assert_eq!(d.vol_labels("hand-data"), Value::Null);
}

#[test]
fn a_migrated_volume_keeps_the_creation_time_its_backup_fingerprint_reads() {
    let Install { d, .. } = install();
    d.i().vols.get_mut("mysterium-data").unwrap().created = Some("2026-03-26T11:41:03Z".into());
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(
        d.vol_labels("mysterium-data"),
        json!({OWNER_LABEL: OWNER, LABEL_STATE_CREATED: "2026-03-26T11:41:03Z",
               MIGRATION_LABEL: token(dir.path(), "mysterium-data")})
    );
}

#[test]
fn a_second_run_finds_nothing_to_do() {
    let Install { d, .. } = install();
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    let before = d.get("cashpilot-mysterium").unwrap()["Id"].clone();
    let copies = d.copies().len();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], before);
}

#[test]
fn a_stopped_earner_stays_stopped() {
    let d = Fake::new();
    d.volume(
        "earnapp-data",
        files(&[("uuid", "sdk-node-1")]),
        Value::Null,
    );
    d.add(
        "cashpilot-earnapp",
        worker_labels(),
        &[("earnapp-data", "/etc/earnapp")],
        &["bridge"],
        false,
    );
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.status("cashpilot-earnapp"), "exited");
}

#[test]
fn a_backup_that_fails_puts_the_earner_back_to_work_and_counts_once() {
    let Install { d, myst, .. } = install();
    let dir = tmp();
    for _ in 0..2 {
        d.i().fail_copies = 1; // a full disk
        let out = go(&d, dir.path());
        assert_eq!((out.code, out.failures), (1, 1));
        // Nothing was removed, so the same earner earns on its own volume again.
        assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
        assert_eq!(d.status("cashpilot-mysterium"), "running");
    }
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.status("cashpilot-mysterium"), "running");
    assert_eq!(d.data("mysterium-data"), Some(identity()));
}

#[test]
fn one_earner_that_will_not_start_again_does_not_keep_the_others_stopped() {
    let d = Fake::new();
    d.volume("shared", files(&[("f", "1")]), Value::Null);
    let first = d.add(
        "cashpilot-a",
        worker_labels(),
        &[("shared", "/s")],
        &["bridge"],
        true,
    );
    d.add(
        "cashpilot-b",
        worker_labels(),
        &[("shared", "/s")],
        &["bridge"],
        true,
    );
    d.i().fail_copies = 1;
    d.i().start_fails.insert(first.clone());
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    // The backup error and the earner that would not start, each reported.
    assert_eq!(out.failures, 2);
    assert_eq!(d.status("cashpilot-a"), "exited");
    assert_eq!(d.status("cashpilot-b"), "running");
    // The plan stays, so the retry still knows cashpilot-a was running; no backup was verified,
    // so the retry copies the volume again.
    let state = State::new(dir.path());
    assert!(
        state
            .all("volumes")
            .unwrap()
            .iter()
            .all(|r| r["backed_up"] == json!(false))
    );
    assert_eq!(state.all("plans").unwrap().len(), 1);
    d.i().start_fails.clear();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.status("cashpilot-a"), "running");
    assert_eq!(d.status("cashpilot-b"), "running");
}

#[test]
fn after_a_failed_backup_the_retry_copies_what_the_earner_wrote_since() {
    let d = Fake::new();
    d.volume("a-data", files(&[("f", "old")]), Value::Null);
    d.volume("b-data", files(&[("g", "1")]), Value::Null);
    d.add(
        "cashpilot-two",
        worker_labels(),
        &[("a-data", "/a"), ("b-data", "/b")],
        &["bridge"],
        true,
    );
    d.i().fail_copy_from = Some("b-data".into());
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 1);
    assert_eq!(d.status("cashpilot-two"), "running");
    d.i().fail_copy_from = None;
    d.i().data.insert("a-data".into(), files(&[("f", "new")])); // the earner kept working
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.data("a-data"), Some(files(&[("f", "new")])));
}

#[test]
fn a_run_killed_mid_copy_is_finished_by_the_next() {
    for crash_at in [1, 2] {
        let Install { d, .. } = install();
        let dir = tmp();
        d.i().crash_at = Some(crash_at);
        assert_eq!(go(&d, dir.path()).code, KILLED);
        // Whatever the kill left, the identity is whole in one verified place.
        let whole = [
            d.data("mysterium-data"),
            d.data(&backup_name("mysterium-data")),
        ];
        assert!(whole.contains(&Some(identity())), "crash_at={crash_at}");
        assert_eq!(go(&d, dir.path()).code, 0, "crash_at={crash_at}");
        assert_eq!(d.data("mysterium-data"), Some(identity()));
        assert_eq!(d.data(&backup_name("mysterium-data")), Some(identity()));
        assert_eq!(d.vol_labels("mysterium-data")[OWNER_LABEL], OWNER);
        assert_eq!(d.status("cashpilot-mysterium"), "running");
    }
}

#[test]
fn a_run_killed_after_the_container_went_recreates_it() {
    let Install { d, .. } = install();
    let dir = tmp();
    d.i().crash_on_create = true;
    assert_eq!(go(&d, dir.path()).code, KILLED);
    assert!(d.get("cashpilot-mysterium").is_none());
    assert_eq!(go(&d, dir.path()).code, 0);
    let new = d.get("cashpilot-mysterium").unwrap();
    assert_eq!(status_of(&new), "running");
    assert_eq!(Inner::mount_names(&new), vec!["mysterium-data"]);
    assert_eq!(d.data("mysterium-data"), Some(identity()));
}

#[test]
fn a_run_killed_at_every_copy_still_ends_whole() {
    let Install { d, .. } = install();
    let dir = tmp();
    for attempt in 1..6 {
        d.i().crash_at = Some(1);
        if go(&d, dir.path()).code != KILLED {
            break;
        }
        let whole = [
            d.data("mysterium-data"),
            d.data(&backup_name("mysterium-data")),
        ];
        assert!(whole.contains(&Some(identity())), "attempt {attempt}");
    }
    d.i().crash_at = None;
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.data("mysterium-data"), Some(identity()));
}

#[test]
fn a_volume_another_container_shares_is_left_alone() {
    let Install { d, myst, .. } = install();
    d.add(
        "users-backup-job",
        json!({}),
        &[("mysterium-data", "/backup")],
        &["bridge"],
        true,
    );
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.warnings), (0, 1));
    assert_eq!(d.vol_labels("mysterium-data"), Value::Null);
    assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
    assert!(d.copies().is_empty());
}

#[test]
fn a_volume_with_driver_options_is_left_alone() {
    let d = Fake::new();
    d.volume_with(
        "storj-identity",
        files(&[("id", "x")]),
        Value::Null,
        "local",
        json!({"type": "none", "o": "bind", "device": "/mnt/storj"}),
    );
    let c = d.add(
        "cashpilot-storj",
        worker_labels(),
        &[("storj-identity", "/app/identity")],
        &["bridge"],
        true,
    );
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.warnings), (0, 1));
    assert_eq!(d.get("cashpilot-storj").unwrap()["Id"], c.as_str());
    assert!(d.copies().is_empty());
}

#[test]
fn an_owner_label_without_managed_is_still_migrated() {
    let d = Fake::new();
    d.volume("legacy-data", files(&[("state", "old")]), json!({}));
    d.add(
        "cashpilot-legacy",
        json!({OWNER_LABEL: OWNER}),
        &[("legacy-data", "/data")],
        &["bridge"],
        true,
    );
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(
        d.vol_labels("legacy-data").get(OWNER_LABEL),
        Some(&json!(OWNER))
    );
}

#[test]
fn a_fence_shared_with_a_users_container_is_left_alone() {
    let Install { d, hand, .. } = install();
    d.edit(&hand, |c| {
        c["NetworkSettings"]["Networks"]["cashpilot-isolated"] = json!({});
    });
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.warnings), (0, 1));
    assert!(!d.net_labels("cashpilot-isolated").contains_key(OWNER_LABEL));
}

#[test]
fn the_operators_own_bridge_the_earners_are_on_gets_the_label() {
    let d = Fake::new();
    d.network(
        "my-earners",
        json!({}),
        json!({"com.docker.network.bridge.name": "cp-isolated"}),
        json!({}),
    );
    d.add(
        "cashpilot-honeygain",
        worker_labels(),
        &[],
        &["my-earners"],
        true,
    );
    d.add(
        "cashpilot-repocket",
        worker_labels(),
        &[],
        &["bridge"],
        true,
    );
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(Value::Object(d.net_labels("my-earners")), owner());
    let opts = d.inner.borrow().net("my-earners").unwrap().options.clone();
    assert_eq!(
        opts,
        json!({"com.docker.network.bridge.name": "cp-isolated"})
    );
    assert_eq!(
        Inner::net_names(&d.get("cashpilot-honeygain").unwrap()),
        vec!["my-earners"]
    );
    assert!(d.net_labels("bridge").is_empty());
}

#[test]
fn a_pre_3_0_managed_container_keeps_its_network_during_migration() {
    let d = Fake::new();
    d.network("my-earners", json!({}), json!({}), json!({}));
    d.add(
        "cashpilot-legacy",
        json!({"cashpilot.managed": "true"}),
        &[],
        &["my-earners"],
        true,
    );
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.warnings), (0, 0));
    assert_eq!(Value::Object(d.net_labels("my-earners")), owner());
    assert!(
        Inner::net_names(&d.get("cashpilot-legacy").unwrap()).contains(&"my-earners".to_owned())
    );
}

#[test]
fn a_member_with_a_static_address_gets_it_back_before_anyone_else_connects() {
    let d = Fake::new();
    d.network("my-earners", json!({}), json!({}), json!({}));
    d.add(
        "cashpilot-honeygain",
        worker_labels(),
        &[],
        &["my-earners"],
        true,
    );
    let pinned = d.add(
        "cashpilot-repocket",
        worker_labels(),
        &[],
        &["my-earners"],
        true,
    );
    d.edit(&pinned, |c| {
        c["NetworkSettings"]["Networks"]["my-earners"]["IPAMConfig"] =
            json!({"IPv4Address": "172.30.0.9"});
    });
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    let ep =
        d.get("cashpilot-repocket").unwrap()["NetworkSettings"]["Networks"]["my-earners"].clone();
    assert_eq!(ep["IPAMConfig"], json!({"IPv4Address": "172.30.0.9"}));
    let first = d
        .inner
        .borrow()
        .connects
        .iter()
        .find(|(net, _)| net == "my-earners")
        .map(|(_, n)| n.clone());
    assert_eq!(first.as_deref(), Some("cashpilot-repocket"));
}

fn compose_labels(key: &str, owned_too: bool) -> Value {
    let mut l =
        json!({"com.docker.compose.project": "cashpilot", "com.docker.compose.volume": key});
    if owned_too {
        l[OWNER_LABEL] = json!(OWNER);
    }
    l
}

#[test]
fn renamed_compose_volumes_are_copied_once_and_the_old_ones_kept() {
    let d = Fake::new();
    d.volume(
        "cashpilot_cashpilot_fleet",
        files(&[("fleet_key", "enrol")]),
        compose_labels("cashpilot_fleet", false),
    );
    d.volume(
        "cashpilot_cashpilot_fleet_owned",
        Files::new(),
        compose_labels("cashpilot_fleet_owned", true),
    );
    let compose = [
        ("cashpilot_fleet", "cashpilot_fleet_owned"),
        ("cashpilot_worker_data", "cashpilot_worker_data_owned"),
    ];
    let dir = tmp();
    assert_eq!(go_as(&d, dir.path(), &compose, "").code, 0);
    assert_eq!(
        d.data("cashpilot_cashpilot_fleet_owned"),
        Some(files(&[("fleet_key", "enrol")]))
    );
    assert_eq!(
        d.data("cashpilot_cashpilot_fleet"),
        Some(files(&[("fleet_key", "enrol")]))
    );
    d.i().data.insert(
        "cashpilot_cashpilot_fleet_owned".into(),
        files(&[("fleet_key", "rotated since")]),
    );
    let copies = d.copies().len();
    assert_eq!(go_as(&d, dir.path(), &compose, "").code, 0);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(
        d.data("cashpilot_cashpilot_fleet_owned"),
        Some(files(&[("fleet_key", "rotated since")]))
    );
}

#[test]
fn a_leftover_helper_the_worker_cannot_remove_any_more_goes() {
    let d = Fake::new();
    d.add(
        "cashpilot-updater",
        json!({"cashpilot.updater": "true"}),
        &[],
        &["bridge"],
        false,
    );
    let running = d.add(
        "cashpilot-fence",
        json!({"cashpilot.probe": "fence"}),
        &[],
        &["bridge"],
        true,
    );
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert!(
        d.inner
            .borrow()
            .removed
            .contains(&"cashpilot-updater".to_owned())
    );
    assert_eq!(d.get("cashpilot-fence").unwrap()["Id"], running.as_str());
}

#[test]
fn the_recreate_names_an_anonymous_volume_and_keeps_the_image_it_ran() {
    let d = Fake::new();
    d.i().tags.insert("earner:1".into(), "sha256:newer".into());
    let c = d.add("cashpilot-x", worker_labels(), &[], &[], true);
    d.edit(&c, |c| {
        c["HostConfig"]["NetworkMode"] = json!("container:abc");
        c["Mounts"] = json!([{"Type": "volume", "Name": "f".repeat(64), "Destination": "/var/lib/x", "RW": true}]);
    });
    let dir = tmp();
    let m = Migrator::new(&d, State::new(dir.path()), "sha256:worker", "cashpilot", "");
    let body = m.create_body(&d.get(&c).unwrap(), None);
    assert_eq!(body["Image"], "sha256:img");
    assert!(
        body["HostConfig"]["Binds"]
            .as_array()
            .unwrap()
            .contains(&json!(format!("{}:/var/lib/x", "f".repeat(64))))
    );
    assert!(body.get("Hostname").is_none());
    assert_eq!(body["Labels"][OWNER_LABEL], OWNER);
    assert_eq!(body["NetworkingConfig"], json!({"EndpointsConfig": {}}));
}

#[test]
fn the_compose_volume_list_parses_like_the_compose_files_write_it() {
    assert_eq!(
        pairs("a=b, c=d,,bad"),
        vec![
            ("a".to_owned(), "b".to_owned()),
            ("c".to_owned(), "d".to_owned())
        ]
    );
    assert!(pairs("").is_empty());
}

#[test]
fn a_volume_that_only_shares_the_backups_name_is_never_copied_into() {
    let Install { d, myst, .. } = install();
    let stray = backup_name("mysterium-data");
    d.volume(
        &stray,
        files(&[("photos", "the operator's own")]),
        Value::Null,
    );
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 1);
    assert_eq!(
        d.data(&stray),
        Some(files(&[("photos", "the operator's own")]))
    );
    assert!(d.copies().is_empty());
    // Nothing was removed: the earner earns on its own volume, as before.
    assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
    assert_eq!(d.status("cashpilot-mysterium"), "running");
    assert_eq!(d.data("mysterium-data"), Some(identity()));
}

#[test]
fn a_backup_of_another_volume_is_not_reused_either() {
    let Install { d, .. } = install();
    let stray = backup_name("mysterium-data");
    d.volume(
        &stray,
        files(&[("k", "v")]),
        json!({BACKUP_LABEL: "some-other-volume"}),
    );
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 1);
    assert_eq!(d.data(&stray), Some(files(&[("k", "v")])));
}

#[test]
fn the_old_worker_is_stopped_before_its_volume_is_copied() {
    let d = Fake::new();
    d.volume(
        "cashpilot_cashpilot_worker_data",
        files(&[(".worker_key", "k1")]),
        compose_labels("cashpilot_worker_data", false),
    );
    d.volume(
        "cashpilot_cashpilot_worker_data_owned",
        Files::new(),
        compose_labels("cashpilot_worker_data_owned", true),
    );
    d.add(
        "cashpilot-worker",
        json!({}),
        &[("cashpilot_cashpilot_worker_data", "/data")],
        &["bridge"],
        true,
    );
    let me = d.add(
        "cashpilot-migrate",
        json!({}),
        &[("cashpilot_cashpilot_worker_data", "/peek")],
        &["bridge"],
        true,
    );
    let dir = tmp();
    let out = go_as(
        &d,
        dir.path(),
        &[("cashpilot_worker_data", "cashpilot_worker_data_owned")],
        &me,
    );
    assert_eq!(out.code, 0);
    let seen: Vec<String> = d
        .inner
        .borrow()
        .status_at_copy
        .iter()
        .map(|s| s["cashpilot-worker"].clone())
        .collect();
    assert_eq!(seen, vec!["exited"]);
    assert_eq!(d.status("cashpilot-migrate"), "running");
    assert_eq!(
        d.data("cashpilot_cashpilot_worker_data_owned"),
        Some(files(&[(".worker_key", "k1")]))
    );
}

#[test]
fn a_new_compose_volume_without_the_label_is_refused_before_any_copy() {
    let d = Fake::new();
    d.volume(
        "cashpilot_cashpilot_fleet",
        files(&[("fleet_key", "enrol")]),
        compose_labels("cashpilot_fleet", false),
    );
    d.volume(
        "cashpilot_cashpilot_fleet_owned",
        Files::new(),
        compose_labels("cashpilot_fleet_owned", false),
    );
    let dir = tmp();
    assert_eq!(
        go_as(
            &d,
            dir.path(),
            &[("cashpilot_fleet", "cashpilot_fleet_owned")],
            ""
        )
        .code,
        1
    );
    assert!(d.copies().is_empty());
}

fn two_on_a_bridge() -> (Fake, String, String) {
    let d = Fake::new();
    d.network("my-earners", json!({}), json!({}), json!({}));
    let a = d.add("cashpilot-a", worker_labels(), &[], &["my-earners"], true);
    let b = d.add("cashpilot-b", worker_labels(), &[], &["my-earners"], true);
    (d, a, b)
}

#[test]
fn a_stranger_that_joined_before_the_retry_leaves_the_network_whole() {
    let (d, a, b) = two_on_a_bridge();
    let net_id = d.net_id("my-earners");
    d.i().crash_on_disconnect_call = Some(2);
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, KILLED);
    let stranger = d.add("my-own-app", json!({}), &[], &["my-earners"], true);
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.warnings), (0, 1));
    assert_eq!(d.net_id("my-earners"), net_id);
    assert!(!d.net_labels("my-earners").contains_key(OWNER_LABEL));
    for c in [&a, &b, &stranger] {
        assert!(
            Inner::net_names(&d.get(c).unwrap()).contains(&"my-earners".to_owned()),
            "{c}"
        );
    }
}

#[test]
fn a_stranger_that_took_a_members_name_leaves_the_network_whole() {
    let (d, a, b) = two_on_a_bridge();
    let net_id = d.net_id("my-earners");
    d.i().crash_on_disconnect_call = Some(2);
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, KILLED);
    Engine::remove_container(&d, &b).unwrap();
    let stranger = d.add("cashpilot-b", json!({}), &[], &["my-earners"], true);
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.warnings), (0, 1));
    assert_eq!(d.net_id("my-earners"), net_id);
    assert!(!d.net_labels("my-earners").contains_key(OWNER_LABEL));
    for c in [&a, &stranger] {
        assert!(
            Inner::net_names(&d.get(c).unwrap()).contains(&"my-earners".to_owned()),
            "{c}"
        );
    }
}

#[test]
fn a_worker_container_that_joined_before_the_retry_comes_along() {
    let (d, a, b) = two_on_a_bridge();
    d.i().crash_on_disconnect_call = Some(2);
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, KILLED);
    let late = d.add("cashpilot-c", worker_labels(), &[], &["my-earners"], true);
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(Value::Object(d.net_labels("my-earners")), owner());
    for c in [&a, &b, &late] {
        assert!(
            Inner::net_names(&d.get(c).unwrap()).contains(&"my-earners".to_owned()),
            "{c}"
        );
    }
}

#[test]
fn a_network_that_cannot_be_made_again_is_made_by_the_next_run() {
    let (d, a, b) = two_on_a_bridge();
    d.i().create_network_fails = true;
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 1);
    d.i().create_network_fails = false;
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(Value::Object(d.net_labels("my-earners")), owner());
    for c in [&a, &b] {
        assert!(Inner::net_names(&d.get(c).unwrap()).contains(&"my-earners".to_owned()));
    }
}

#[test]
fn a_container_that_took_the_earners_name_is_not_taken_for_it() {
    let Install { d, .. } = install();
    d.i().crash_on_create = true;
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, KILLED);
    let squatter = d.add("cashpilot-mysterium", json!({}), &[], &["bridge"], false);
    assert_eq!(go(&d, dir.path()).code, 1);
    assert_eq!(d.status(&squatter), "exited");
    Engine::remove_container(&d, &squatter).unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    let new = d.get("cashpilot-mysterium").unwrap();
    assert_eq!(status_of(&new), "running");
    assert_eq!(Inner::mount_names(&new), vec!["mysterium-data"]);
}

#[test]
fn a_stopped_worker_container_on_the_network_comes_back_on_it() {
    let d = Fake::new();
    d.network("my-earners", json!({}), json!({}), json!({}));
    d.add("cashpilot-a", worker_labels(), &[], &["my-earners"], true);
    let stopped = d.add("cashpilot-b", worker_labels(), &[], &["my-earners"], false);
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(Value::Object(d.net_labels("my-earners")), owner());
    let c = d.get(&stopped).unwrap();
    assert_eq!(
        c["NetworkSettings"]["Networks"]["my-earners"]["NetworkID"],
        d.net_id("my-earners").as_str()
    );
    assert_eq!(status_of(&c), "exited");
}

#[test]
fn a_stopped_stranger_on_the_network_leaves_it_alone() {
    let d = Fake::new();
    d.network("my-earners", json!({}), json!({}), json!({}));
    d.add("cashpilot-a", worker_labels(), &[], &["my-earners"], true);
    d.add("my-own-app", json!({}), &[], &["my-earners"], false);
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.warnings), (0, 1));
    assert!(!d.net_labels("my-earners").contains_key(OWNER_LABEL));
}

/// A proxied earner in its tunnel's namespace; the tunnel's secrets sit in an anonymous volume.
fn proxied() -> (Fake, String, String) {
    let d = Fake::new();
    let secrets = "a".repeat(64);
    d.volume(&secrets, files(&[("settings", "the proxy")]), Value::Null);
    let tunnel = d.add(
        "cashpilot-tunnel-honeygain-p1",
        worker_labels(),
        &[(&secrets, "/run/secrets")],
        &["bridge"],
        true,
    );
    let earner = d.add("cashpilot-honeygain-p1", worker_labels(), &[], &[], true);
    let mode = format!("container:{tunnel}");
    d.edit(&earner, |c| c["HostConfig"]["NetworkMode"] = json!(mode));
    (d, tunnel, earner)
}

#[test]
fn a_proxied_earner_moves_with_its_tunnel_and_waits_for_it() {
    let (d, tunnel, earner) = proxied();
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    let new_tunnel = d.get("cashpilot-tunnel-honeygain-p1").unwrap();
    let new_earner = d.get("cashpilot-honeygain-p1").unwrap();
    assert_ne!(new_tunnel["Id"], tunnel.as_str());
    assert_eq!(status_of(&new_tunnel), "running");
    assert_ne!(new_earner["Id"], earner.as_str());
    assert_eq!(
        new_earner["HostConfig"]["NetworkMode"],
        format!("container:{}", new_tunnel["Id"].as_str().unwrap()).as_str()
    );
    // Started by the worker once the tunnel's firewall is up, never by the migration.
    assert_ne!(status_of(&new_earner), "running");
}

#[test]
fn a_tunnel_whose_secret_volume_is_a_mount_comes_back_on_that_volume() {
    let d = Fake::new();
    let secrets = "a".repeat(64);
    d.volume(&secrets, files(&[("settings", "the proxy")]), Value::Null);
    let tunnel = d.add(
        "cashpilot-tunnel-p3",
        worker_labels(),
        &[],
        &["bridge"],
        true,
    );
    let s = secrets.clone();
    d.edit(&tunnel, |c| {
        c["HostConfig"]["Mounts"] = json!([{"Target": "/run/cashpilot-secret", "Type": "volume"}]);
        c["Mounts"] = json!([{"Type": "volume", "Name": s, "Destination": "/run/cashpilot-secret", "RW": true}]);
    });
    let earner = d.add("cashpilot-honeygain-p3", worker_labels(), &[], &[], true);
    let mode = format!("container:{tunnel}");
    d.edit(&earner, |c| c["HostConfig"]["NetworkMode"] = json!(mode));
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    let new_tunnel = d.get("cashpilot-tunnel-p3").unwrap();
    assert_ne!(new_tunnel["Id"], tunnel.as_str());
    assert_eq!(status_of(&new_tunnel), "running");
    let mounts: Vec<(String, String)> = new_tunnel["Mounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["Name"].as_str().unwrap().to_owned(),
                m["Destination"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        mounts,
        vec![(secrets.clone(), "/run/cashpilot-secret".to_owned())]
    );
    assert_eq!(d.data(&secrets), Some(files(&[("settings", "the proxy")])));
    assert_ne!(
        d.get("cashpilot-honeygain-p3").unwrap()["Id"],
        earner.as_str()
    );
}

#[test]
fn a_failed_tunnel_backup_restarts_the_tunnel_and_leaves_its_earner_for_the_worker() {
    let (d, tunnel, earner) = proxied();
    d.i().fail_copies = 1;
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 1);
    assert_eq!(d.status(&tunnel), "running");
    assert_eq!(d.status(&earner), "exited");
    assert_eq!(
        d.get("cashpilot-honeygain-p1").unwrap()["Id"],
        earner.as_str()
    );
}

#[test]
fn an_earner_on_two_networks_is_recreated_on_both_on_an_engine_that_takes_one_at_create() {
    for api_version in ["1.44", "1.43"] {
        let d = Fake::new();
        d.i().api_version = api_version.into();
        d.network("first", owner(), json!({}), json!({}));
        d.network("second", owner(), json!({}), json!({}));
        d.volume("two-data", files(&[("f", "1")]), Value::Null);
        let c = d.add(
            "cashpilot-two",
            worker_labels(),
            &[("two-data", "/d")],
            &["first", "second"],
            true,
        );
        d.edit(&c, |c| {
            let second = &mut c["NetworkSettings"]["Networks"]["second"];
            second["IPAMConfig"] =
                json!({"IPv4Address": "10.9.0.5", "LinkLocalIPs": ["169.254.9.5"]});
            second["Links"] = json!(["cashpilot-db:db"]);
            second["DriverOpts"] = json!({"com.example.opt": "1"});
            second["MacAddress"] = json!("02:42:0a:09:00:05");
        });
        let dir = tmp();
        assert_eq!(go(&d, dir.path()).code, 0, "api {api_version}");
        let new = d.get("cashpilot-two").unwrap();
        let mut nets = Inner::net_names(&new);
        nets.sort();
        assert_eq!(nets, vec!["first", "second"]);
        assert_eq!(status_of(&new), "running");
        let ep = &new["NetworkSettings"]["Networks"]["second"];
        assert_eq!(
            ep["IPAMConfig"],
            json!({"IPv4Address": "10.9.0.5", "LinkLocalIPs": ["169.254.9.5"]})
        );
        assert_eq!(ep["Aliases"], json!(["cashpilot-two"]));
        assert_eq!(ep["Links"], json!(["cashpilot-db:db"]));
        assert_eq!(ep["DriverOpts"], json!({"com.example.opt": "1"}));
        // Engines before API 1.44 refuse a MAC address on connect.
        let mac = ep.get("MacAddress").cloned().unwrap_or(Value::Null);
        let want = if api_version == "1.44" {
            json!("02:42:0a:09:00:05")
        } else {
            Value::Null
        };
        assert_eq!(mac, want, "api {api_version}");
    }
}

#[test]
fn a_proxied_earner_with_its_own_volume_moves_in_the_same_plan_as_its_tunnel() {
    for earner_first in [true, false] {
        let d = Fake::new();
        let secrets = "b".repeat(64);
        d.volume(&secrets, files(&[("settings", "the proxy")]), Value::Null);
        d.volume("honeygain-data", files(&[("device", "id")]), Value::Null);
        let add_tunnel = |d: &Fake| {
            d.add(
                "cashpilot-tunnel-honeygain-p1",
                worker_labels(),
                &[(&secrets, "/run/secrets")],
                &["bridge"],
                true,
            )
        };
        let add_earner = |d: &Fake| {
            d.add(
                "cashpilot-honeygain-p1",
                worker_labels(),
                &[("honeygain-data", "/data")],
                &[],
                true,
            )
        };
        let (tunnel, earner) = if earner_first {
            let e = add_earner(&d);
            (add_tunnel(&d), e)
        } else {
            let t = add_tunnel(&d);
            (t, add_earner(&d))
        };
        let mode = format!("container:{tunnel}");
        d.edit(&earner, |c| c["HostConfig"]["NetworkMode"] = json!(mode));
        let dir = tmp();
        assert_eq!(go(&d, dir.path()).code, 0, "earner_first={earner_first}");
        assert_eq!(State::new(dir.path()).all("plans").unwrap().len(), 1);
        let new_tunnel = d.get("cashpilot-tunnel-honeygain-p1").unwrap();
        let new_earner = d.get("cashpilot-honeygain-p1").unwrap();
        assert_eq!(
            new_earner["HostConfig"]["NetworkMode"],
            format!("container:{}", new_tunnel["Id"].as_str().unwrap()).as_str()
        );
        assert_eq!(d.data("honeygain-data"), Some(files(&[("device", "id")])));
    }
}

#[test]
fn earners_the_pre_worker_deploy_path_made_are_adopted_with_the_fence() {
    let Install { d, .. } = install();
    let direct = json!({"cashpilot.managed": "true", "cashpilot.service": "honeygain", OWNER_LABEL: "direct"});
    let old = d.add(
        "cashpilot-honeygain",
        direct.clone(),
        &[],
        &["cashpilot-isolated"],
        true,
    );
    d.volume(
        "earnapp-data",
        files(&[("uuid", "sdk-node-1")]),
        Value::Null,
    );
    let old_vol = d.add(
        "cashpilot-earnapp",
        with(direct.clone(), json!({"cashpilot.service": "earnapp"})),
        &[("earnapp-data", "/etc/earnapp")],
        &["cashpilot-isolated"],
        false,
    );
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.warnings), (0, 0));
    let fence = Value::Object(d.net_labels("cashpilot-isolated"));
    assert!(owned(Some(&fence)));
    let hg = d.get("cashpilot-honeygain").unwrap();
    assert_ne!(hg["Id"], old.as_str());
    assert_eq!(status_of(&hg), "running");
    assert_eq!(
        labels(&hg),
        with(direct, json!({OWNER_LABEL: OWNER, RECREATED_LABEL: old}))
    );
    assert_eq!(Inner::net_names(&hg), vec!["cashpilot-isolated"]);
    let ea = d.get("cashpilot-earnapp").unwrap();
    assert_ne!(ea["Id"], old_vol.as_str());
    assert_ne!(status_of(&ea), "running");
    assert!(owned(Some(&labels(&ea))));
    assert!(owned(Some(&d.vol_labels("earnapp-data"))));
    assert_eq!(
        d.data("earnapp-data"),
        Some(files(&[("uuid", "sdk-node-1")]))
    );
    let copies = d.copies().len();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.get("cashpilot-honeygain").unwrap()["Id"], hg["Id"]);
}

#[test]
fn owner_scoped_proxy_hides_an_unlabelled_pre_3_0_container_from_owner_filter() {
    let d = Fake::new();
    d.add(
        "cashpilot-legacy",
        json!({"cashpilot.managed": "true", "cashpilot.service": "legacy"}),
        &[],
        &["bridge"],
        true,
    );

    let hidden = d
        .containers(true, &json!({"label": [OWNER_LABEL]}))
        .unwrap();
    assert!(hidden.is_empty(), "the owner-scoped proxy must hide it");

    let visible = d.containers(true, &json!({})).unwrap();
    let pending = pending_from_inventory(&visible, &BTreeMap::new());
    assert_eq!(pending.legacy_containers, ["cashpilot-legacy"]);
}

#[test]
fn compose_owned_container_is_not_an_owner_migration_candidate() {
    let labels = json!({
        "cashpilot.managed": "true",
        "cashpilot.deployed-by": "compose",
    });
    assert!(!migration_container(Some(&labels)));
    let container = json!({
        "Name": "/cashpilot-exported",
        "Labels": labels,
        "Mounts": [],
    });
    assert!(pending_from_inventory(&[container], &BTreeMap::new()).is_empty());
}

#[test]
fn a_stranger_in_a_direct_containers_namespace_is_named_with_it() {
    let d = Fake::new();
    let direct = json!({"cashpilot.managed": "true", "cashpilot.service": "honeygain", OWNER_LABEL: "direct"});
    let hg = d.add("cashpilot-honeygain", direct, &[], &["bridge"], true);
    let stranger = d.add("my-sidecar", json!({}), &[], &[], true);
    let mode = format!("container:{hg}");
    d.edit(&stranger, |c| c["HostConfig"]["NetworkMode"] = json!(mode));
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.warnings), (0, 1));
    let msgs: Vec<&String> = out
        .lines
        .iter()
        .filter(|(l, m)| *l == Level::Warning && m.contains("my-sidecar"))
        .map(|(_, m)| m)
        .collect();
    assert_eq!(msgs.len(), 1);
    assert!(
        msgs[0]
            .contains("shares a network namespace with cashpilot-honeygain and was not deployed")
    );
    assert_eq!(d.get("cashpilot-honeygain").unwrap()["Id"], hg.as_str());
}

#[test]
fn a_clean_daemon_ends_with_the_complete_line_and_exit_zero() {
    let d = Fake::new();
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.failures, out.warnings), (0, 0, 0));
    assert_eq!(
        out.lines.last().unwrap(),
        &(
            Level::Info,
            format!(
                "Migration complete: everything the worker uses carries {OWNER_LABEL}={OWNER}."
            )
        )
    );
}

#[test]
fn the_migrator_reaches_docker_at_docker_host_when_set() {
    assert_eq!(
        cli::docker_host(None).unwrap(),
        "unix:///var/run/docker.sock"
    );
    assert_eq!(
        cli::docker_host(Some("")).unwrap(),
        "unix:///var/run/docker.sock"
    );
    assert_eq!(
        cli::docker_host(Some("  ")).unwrap(),
        "unix:///var/run/docker.sock"
    );
    assert_eq!(
        cli::docker_host(Some("unix:///host-run/docker.sock")).unwrap(),
        "unix:///host-run/docker.sock"
    );
}

#[test]
fn a_docker_host_that_is_not_a_unix_socket_is_refused_without_repeating_it() {
    let secret = format!("s{}", std::process::id());
    let login = ["admin", secret.as_str()].join(":");
    for env in [
        format!("tcp://{login}@{}:2376", "docker.example"),
        format!("ssh://{login}@{}", "docker.example"),
        "/host-run/docker.sock".to_owned(),
    ] {
        let refused = cli::docker_host(Some(&env)).unwrap_err();
        assert!(refused.contains("must name a Unix socket"), "{refused}");
        assert!(
            !refused.contains(&env) && !refused.contains(&secret),
            "{refused}"
        );
    }
}

#[test]
fn through_the_proxys_socket_the_migrator_says_it_needs_the_hosts_own() {
    let line = cli::docker_host_is_wrong(
        "Cannot find this container",
        Some("unix:///run/cashpilot-docker/docker.sock"),
    )
    .unwrap();
    assert!(line.contains("DOCKER_HOST=unix:///run/cashpilot-docker/docker.sock"));
    assert!(line.contains("host's own Docker socket, not the socket proxy's"));
    assert_eq!(cli::docker_host_is_wrong("Cannot reach Docker", None), None);
    assert_eq!(
        cli::docker_host_is_wrong("Cannot reach Docker", Some("")),
        None
    );
}

#[test]
fn state_records_are_sorted_json_in_private_files() {
    let dir = tmp();
    let state = State::new(dir.path());
    state
        .put(
            "plans",
            "cashpilot-a+cashpilot-b",
            &json!({"key": "k", "done": false, "a": {"z": 1, "b": 2}}),
        )
        .unwrap();
    let raw =
        std::fs::read_to_string(dir.path().join("plans/cashpilot-a+cashpilot-b.json")).unwrap();
    assert_eq!(
        raw,
        "{\n \"a\": {\n  \"b\": 2,\n  \"z\": 1\n },\n \"done\": false,\n \"key\": \"k\"\n}"
    );
    assert_eq!(
        state
            .get("plans", "cashpilot-a+cashpilot-b")
            .unwrap()
            .unwrap()["key"],
        "k"
    );
    assert_eq!(state.get("plans", "missing").unwrap(), None);
    assert!(state.put("plans", "../escape", &json!({})).is_err());
    state
        .drop_record("plans", "cashpilot-a+cashpilot-b")
        .unwrap();
    state
        .drop_record("plans", "cashpilot-a+cashpilot-b")
        .unwrap();
    assert!(state.all("plans").unwrap().is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        state.put("volumes", "v", &json!({})).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.path().join("volumes")), 0o700);
        assert_eq!(mode(&dir.path().join("volumes/v.json")), 0o600);
    }
}

#[test]
fn a_3x_state_record_is_read_and_finished() {
    // A run of the 3.x migrator killed after the backup: its record, in 3.x's own shape
    // (`json.dumps(indent=1, sort_keys=True)`), is finished by the Rust migrator.
    let Install { d, .. } = install();
    let backup = backup_name("mysterium-data");
    Engine::create_volume(&d, &backup, &json!({BACKUP_LABEL: "mysterium-data"})).unwrap();
    d.i().data.insert(backup.clone(), identity());
    let dir = tmp();
    std::fs::create_dir_all(dir.path().join("volumes")).unwrap();
    let record = format!(
        "{{\n \"backed_up\": true,\n \"backup\": \"{backup}\",\n \"created\": \"\",\n \"digest\": {},\n \"labels\": {{}},\n \"restored\": false,\n \"used_by\": [\n  \"cashpilot-mysterium\"\n ],\n \"volume\": \"mysterium-data\"\n}}",
        fake_digest(&identity())
    );
    std::fs::write(dir.path().join("volumes/mysterium-data.json"), record).unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    // The backup the record verified is never written again: it and the original were read,
    // both still hold the recorded data, and only the restore copied.
    assert_eq!(d.copies(), vec![(backup, "mysterium-data".to_owned())]);
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.vol_labels("mysterium-data")[OWNER_LABEL], OWNER);
}

/// A run killed while it copied the backup back: the original is gone, the plan and the volume
/// record are stored, and the backup is the only whole copy.
fn killed_past_the_cutover() -> (Install, tempfile::TempDir) {
    let inst = install();
    let dir = tmp();
    inst.d.i().crash_at = Some(2);
    assert_eq!(go(&inst.d, dir.path()).code, KILLED);
    assert_eq!(inst.d.vol_labels("mysterium-data")[OWNER_LABEL], OWNER);
    (inst, dir)
}

fn write_3x_volume_record(dir: &Path, backup: &str, digest: &Value) {
    let record = format!(
        "{{\n \"backed_up\": true,\n \"backup\": \"{backup}\",\n \"created\": \"\",\n \"digest\": {digest},\n \"labels\": {{}},\n \"restored\": false,\n \"used_by\": [\n  \"cashpilot-mysterium\"\n ],\n \"volume\": \"mysterium-data\"\n}}"
    );
    std::fs::write(dir.join("volumes/mysterium-data.json"), record).unwrap();
}

#[test]
fn a_3x_record_past_the_cutover_never_takes_a_labelled_volume_it_cannot_show_it_made() {
    // A 3.x record holds no migration id, so the labelled volume a cut short restore left at the
    // name may be anyone's: the worker's own, say. It is never emptied on that record's word.
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    let backup = backup_name("mysterium-data");
    write_3x_volume_record(dir.path(), &backup, &fake_digest(&identity()));
    let half = d.data("mysterium-data");
    let before = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(error_line(&out, "is not the volume this migration made"));
    assert_eq!(d.copies().len(), before);
    assert_eq!(d.data("mysterium-data"), half);
    assert_eq!(d.data(&backup), Some(identity()));
    assert!(d.get("cashpilot-mysterium").is_none());
    // Once the operator removed it, the next run restores the backup into a new one.
    Engine::remove_volume(&d, "mysterium-data").unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(
        d.copies()[before..],
        [(backup, "mysterium-data".to_owned())]
    );
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.status("cashpilot-mysterium"), "running");
}

#[test]
fn past_the_cutover_a_record_without_a_digest_keeps_the_backup_and_the_plan() {
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    let backup = backup_name("mysterium-data");
    let state = State::new(dir.path());
    let whole = state.get("volumes", "mysterium-data").unwrap().unwrap();
    let mut broken = whole.clone();
    broken["digest"] = json!({});
    state.put("volumes", "mysterium-data", &broken).unwrap();
    let before = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(
        out.lines
            .iter()
            .any(|(l, m)| *l == Level::Error && m.contains("holds no digest of its backup"))
    );
    // Nothing was copied either way, and the records that lead back to the data stay.
    assert_eq!(d.copies().len(), before);
    assert_eq!(d.data(&backup), Some(identity()));
    assert!(state.get("volumes", "mysterium-data").unwrap().is_some());
    assert_eq!(state.all("plans").unwrap().len(), 1);
    // With the digest back, the next run finishes.
    state.put("volumes", "mysterium-data", &whole).unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.status("cashpilot-mysterium"), "running");
}

#[test]
fn a_backup_that_changed_since_its_record_is_never_written_again() {
    let backup = backup_name("mysterium-data");
    for gone in [false, true] {
        let Install { d, myst, .. } = install();
        let dir = tmp();
        std::fs::create_dir_all(dir.path().join("volumes")).unwrap();
        // A valid record, but the backup it names no longer holds that data, or is gone.
        write_3x_volume_record(dir.path(), &backup, &fake_digest(&identity()));
        let other = files(&[("other", "data")]);
        if !gone {
            Engine::create_volume(&d, &backup, &json!({BACKUP_LABEL: "mysterium-data"})).unwrap();
            d.i().data.insert(backup.clone(), other.clone());
        }
        // Nothing is removed or copied: the earner earns on, and both volumes are as they were.
        let out = go(&d, dir.path());
        assert_eq!(out.code, 1, "gone={gone}");
        assert!(d.copies().is_empty(), "gone={gone}");
        assert_eq!(
            d.data(&backup),
            (!gone).then(|| other.clone()),
            "gone={gone}"
        );
        assert_eq!(d.data("mysterium-data"), Some(identity()), "gone={gone}");
        assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
        assert_eq!(d.status("cashpilot-mysterium"), "running", "gone={gone}");
        // The operator checks it and removes it and its record, as the error says; the next run
        // takes a new backup.
        if !gone {
            Engine::remove_volume(&d, &backup).unwrap();
        }
        State::new(dir.path())
            .drop_record("volumes", "mysterium-data")
            .unwrap();
        assert_eq!(go(&d, dir.path()).code, 0, "gone={gone}");
        assert_eq!(d.data("mysterium-data"), Some(identity()), "gone={gone}");
        assert_eq!(d.data(&backup), Some(identity()), "gone={gone}");
        assert_eq!(d.status("cashpilot-mysterium"), "running", "gone={gone}");
    }
}

#[test]
fn restore_refuses_a_record_without_a_digest_before_it_removes_the_original() {
    let Install { d, .. } = install();
    let backup = backup_name("mysterium-data");
    Engine::create_volume(&d, &backup, &json!({BACKUP_LABEL: "mysterium-data"})).unwrap();
    d.i().data.insert(backup.clone(), identity());
    let myst = d.get("cashpilot-mysterium").unwrap()["Id"].clone();
    Engine::remove_container(&d, myst.as_str().unwrap()).unwrap();
    let dir = tmp();
    let state = State::new(dir.path());
    state
        .put(
            "volumes",
            "mysterium-data",
            &json!({"volume": "mysterium-data", "backup": backup, "backed_up": true, "restored": false, "digest": {}, "labels": {}, "created": ""}),
        )
        .unwrap();
    let mut m = Migrator::new(&d, State::new(dir.path()), "sha256:worker", "cashpilot", "");
    let fault = m
        .restore("mysterium-data", &BTreeSet::new(), false)
        .unwrap_err();
    assert!(fault.message().contains("holds no digest"), "{fault}");
    // The original is still there, unlabelled, with its data.
    assert_eq!(d.vol_labels("mysterium-data"), Value::Null);
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert!(d.copies().is_empty());
}

#[test]
fn a_volume_that_appears_at_create_is_never_copied_into() {
    let theirs = files(&[("photos", "the operator's own")]);
    // The backup's name, taken between the inspect and the create.
    let Install { d, myst, .. } = install();
    let backup = backup_name("mysterium-data");
    d.i()
        .squat_on_create
        .insert(backup.clone(), (json!({}), theirs.clone()));
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 1);
    assert_eq!(d.data(&backup), Some(theirs.clone()));
    assert!(d.copies().is_empty());
    assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
    assert_eq!(d.status("cashpilot-mysterium"), "running");
    // The volume's own name, taken between the restore's removal and its create.
    let Install { d, .. } = install();
    d.i()
        .squat_on_create
        .insert("mysterium-data".into(), (json!({}), theirs.clone()));
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 1);
    assert_eq!(d.data("mysterium-data"), Some(theirs));
    assert!(
        !d.copies()
            .contains(&(backup.clone(), "mysterium-data".to_owned()))
    );
    assert_eq!(d.data(&backup), Some(identity()));
}

#[test]
fn a_copy_that_prints_no_digest_is_never_taken_as_verified() {
    let Install { d, myst, .. } = install();
    d.i().blank_digest = true;
    let dir = tmp();
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.failures), (1, 1));
    assert!(
        out.lines
            .iter()
            .any(|(l, m)| *l == Level::Error && m.contains("printed no digest"))
    );
    // The backup was not confirmed, so nothing was removed and the earner earns as before.
    assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
    assert_eq!(d.status("cashpilot-mysterium"), "running");
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.vol_labels("mysterium-data"), Value::Null);
}

#[test]
fn a_record_without_a_digest_never_lets_its_backup_be_written() {
    let Install { d, myst, .. } = install();
    let backup = backup_name("mysterium-data");
    Engine::create_volume(&d, &backup, &json!({BACKUP_LABEL: "mysterium-data"})).unwrap();
    d.i().data.insert(backup.clone(), identity());
    let dir = tmp();
    std::fs::create_dir_all(dir.path().join("volumes")).unwrap();
    write_3x_volume_record(dir.path(), &backup, &json!({}));
    // The record proves nothing, and its backup is not this run's to write: the run stops.
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(error_line(&out, "holds no digest of its backup"));
    assert!(d.copies().is_empty());
    assert_eq!(d.data(&backup), Some(identity()));
    assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
    assert_eq!(d.status("cashpilot-mysterium"), "running");
    // Once the operator removed both, as the error says, the next run takes a new backup.
    Engine::remove_volume(&d, &backup).unwrap();
    State::new(dir.path())
        .drop_record("volumes", "mysterium-data")
        .unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.copies()[0], ("mysterium-data".to_owned(), backup.clone()));
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.vol_labels("mysterium-data")[OWNER_LABEL], OWNER);
    let state = State::new(dir.path());
    let record = state.get("volumes", "mysterium-data").unwrap().unwrap();
    assert_eq!(record["digest"], fake_digest(&identity()));
}

/// A plan as a run stores it before it stops anything, for the containers named.
fn save_plan(d: &Fake, dir: &Path, names: &[&str], vols: &[&str]) {
    let containers: Vec<Value> = names.iter().map(|n| d.get(n).unwrap()).collect();
    let running: Map<String, Value> = containers
        .iter()
        .map(|c| {
            (
                c["Id"].as_str().unwrap().to_owned(),
                json!(Inner::running(c)),
            )
        })
        .collect();
    let key = names.join("+");
    State::new(dir)
        .put(
            "plans",
            &key,
            &json!({"key": key, "containers": containers, "running": running, "volumes": vols, "done": false}),
        )
        .unwrap();
}

fn error_line(out: &Outcome, part: &str) -> bool {
    out.lines
        .iter()
        .any(|(l, m)| *l == Level::Error && m.contains(part))
}

#[test]
fn an_older_backup_is_never_restored_nor_written_again() {
    let Install { d, myst, .. } = install();
    let backup = backup_name("mysterium-data");
    let older = files(&[("node.db", "what an earlier run copied")]);
    Engine::create_volume(&d, &backup, &json!({BACKUP_LABEL: "mysterium-data"})).unwrap();
    d.i().data.insert(backup.clone(), older.clone());
    let dir = tmp();
    std::fs::create_dir_all(dir.path().join("volumes")).unwrap();
    // A valid record of an earlier backup; the earner wrote since, so only the original is current.
    write_3x_volume_record(dir.path(), &backup, &fake_digest(&older));
    save_plan(
        &d,
        dir.path(),
        &["cashpilot-mysterium"],
        &["mysterium-data"],
    );
    d.i()
        .volume_errors
        .insert("mysterium-data".into(), vec!["daemon busy".into()]);
    for _ in 0..2 {
        let out = go(&d, dir.path());
        assert_eq!(out.code, 1);
        // The first run reports the failed inspect, and each run that the original changed since
        // that backup: the older data is never restored, and the backup never written.
        assert!(error_line(&out, "changed since its backup"));
        assert!(d.copies().is_empty());
        assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
        assert_eq!(d.status("cashpilot-mysterium"), "running");
        assert_eq!(d.data("mysterium-data"), Some(identity()));
        assert_eq!(d.data(&backup), Some(older.clone()));
        assert_eq!(d.vol_labels("mysterium-data"), Value::Null);
    }
    // The operator removes the older backup and its record, as the error says.
    Engine::remove_volume(&d, &backup).unwrap();
    State::new(dir.path())
        .drop_record("volumes", "mysterium-data")
        .unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_ne!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
    assert_eq!(d.status("cashpilot-mysterium"), "running");
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.data(&backup), Some(identity()));
    assert_eq!(d.vol_labels("mysterium-data")[OWNER_LABEL], OWNER);
}

#[test]
fn an_inspect_that_fails_twice_still_restarts_the_earners_and_reports_the_first_error() {
    let Install { d, myst, .. } = install();
    let dir = tmp();
    save_plan(
        &d,
        dir.path(),
        &["cashpilot-mysterium"],
        &["mysterium-data"],
    );
    d.i().volume_errors.insert(
        "mysterium-data".into(),
        vec!["inspect failed first".into(), "inspect failed again".into()],
    );
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(error_line(
        &out,
        "cashpilot-mysterium: inspect failed first"
    ));
    assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
    assert_eq!(d.status("cashpilot-mysterium"), "running");
    // Nothing was backed up or removed, so the plan went with the rollback.
    assert!(State::new(dir.path()).all("plans").unwrap().is_empty());
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.vol_labels("mysterium-data")[OWNER_LABEL], OWNER);
    assert_eq!(d.status("cashpilot-mysterium"), "running");
}

#[test]
fn after_the_cutover_a_volume_that_took_the_name_never_overwrites_the_backup() {
    let theirs = files(&[("photos", "the operator's own")]);
    let Install { d, .. } = install();
    let backup = backup_name("mysterium-data");
    // The volume's own name, taken between the restore's removal and its create.
    d.i()
        .squat_on_create
        .insert("mysterium-data".into(), (json!({}), theirs.clone()));
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 1);
    let state = State::new(dir.path());
    let record = state.get("volumes", "mysterium-data").unwrap().unwrap();
    assert_eq!(record["cut_over"], json!(true));
    // The retry finds an unlabelled volume under the original's name: it is not the original.
    let before = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(error_line(&out, "is not the volume whose data"));
    assert_eq!(d.copies().len(), before);
    assert_eq!(d.data(&backup), Some(identity()));
    assert_eq!(d.data("mysterium-data"), Some(theirs));
    let record = state.get("volumes", "mysterium-data").unwrap().unwrap();
    assert_eq!(record["digest"], fake_digest(&identity()));
    assert_eq!(state.all("plans").unwrap().len(), 1);
    // Once that volume is moved away, the next run finishes from the backup.
    Engine::remove_volume(&d, "mysterium-data").unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.vol_labels("mysterium-data")[OWNER_LABEL], OWNER);
    assert_eq!(d.status("cashpilot-mysterium"), "running");
}

#[test]
fn a_3x_record_knows_its_original_by_its_creation_time() {
    let backup = backup_name("mysterium-data");
    for (created, theirs) in [
        (
            "2026-12-01T08:00:00Z",
            files(&[("photos", "the operator's own")]),
        ),
        ("2024-03-01T10:00:00Z", identity()),
    ] {
        let Install { d, myst, .. } = install();
        let dir = tmp();
        save_plan(
            &d,
            dir.path(),
            &["cashpilot-mysterium"],
            &["mysterium-data"],
        );
        Engine::create_volume(&d, &backup, &json!({BACKUP_LABEL: "mysterium-data"})).unwrap();
        d.i().data.insert(backup.clone(), identity());
        State::new(dir.path())
            .put(
                "volumes",
                "mysterium-data",
                &json!({"volume": "mysterium-data", "backup": backup, "backed_up": true, "restored": false,
                        "digest": fake_digest(&identity()), "labels": {}, "created": "2024-03-01T10:00:00Z",
                        "used_by": ["cashpilot-mysterium"]}),
            )
            .unwrap();
        // A 3.x run removed the earner and its volume; an unlabelled volume has the name now.
        Engine::remove_container(&d, &myst).unwrap();
        {
            let mut i = d.i();
            i.vols.get_mut("mysterium-data").unwrap().created = Some(created.into());
            i.data.insert("mysterium-data".into(), theirs.clone());
        }
        let out = go(&d, dir.path());
        if created.starts_with("2026") {
            assert_eq!(out.code, 1);
            assert!(error_line(&out, "is not the volume whose data"));
            assert!(d.copies().is_empty());
            assert_eq!(d.data(&backup), Some(identity()));
            assert_eq!(d.data("mysterium-data"), Some(theirs));
        } else {
            // The same creation time: it is the original. It holds the recorded data, so the
            // backup is never written again: only the restore copied.
            assert_eq!(out.code, 0);
            assert_eq!(d.copies(), [(backup.clone(), "mysterium-data".to_owned())]);
            assert_eq!(d.data("mysterium-data"), Some(identity()));
            assert_eq!(d.vol_labels("mysterium-data")[OWNER_LABEL], OWNER);
        }
    }
}

#[test]
fn restore_checks_the_backup_against_its_record_before_it_removes_the_original() {
    let Install { d, myst, .. } = install();
    let backup = backup_name("mysterium-data");
    Engine::create_volume(&d, &backup, &json!({BACKUP_LABEL: "mysterium-data"})).unwrap();
    // The backup changed after it was verified.
    d.i()
        .data
        .insert(backup.clone(), files(&[("node.db", "something else")]));
    Engine::remove_container(&d, &myst).unwrap();
    let dir = tmp();
    let state = State::new(dir.path());
    state
        .put(
            "volumes",
            "mysterium-data",
            &json!({"volume": "mysterium-data", "backup": backup, "backed_up": true, "restored": false,
                    "digest": fake_digest(&identity()), "labels": {}, "created": ""}),
        )
        .unwrap();
    let mut m = Migrator::new(&d, State::new(dir.path()), "sha256:worker", "cashpilot", "");
    let fault = m
        .restore("mysterium-data", &BTreeSet::new(), false)
        .unwrap_err();
    assert!(
        fault.message().contains("no longer holds what was copied"),
        "{fault}"
    );
    assert_eq!(d.inner.borrow().digests, vec![backup.clone()]);
    assert_eq!(d.vol_labels("mysterium-data"), Value::Null);
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert!(d.copies().is_empty());
    let record = state.get("volumes", "mysterium-data").unwrap().unwrap();
    assert!(record.get("cut_over").is_none());
}

#[test]
fn reconnect_attaches_the_container_it_checked_not_whoever_holds_the_name_now() {
    let (d, a, b) = two_on_a_bridge();
    // Right after the migrator checks cashpilot-b, the name passes to a container of the operator's.
    d.i().rename_on_inspect = Some("cashpilot-b".into());
    let dir = tmp();
    assert_eq!(go(&d, dir.path()).code, 0);
    let net = d.net_id("my-earners");
    for c in [&a, &b] {
        assert_eq!(
            d.get(c).unwrap()["NetworkSettings"]["Networks"]["my-earners"]["NetworkID"],
            net.as_str(),
            "{c}"
        );
    }
    let stranger = d.get("cashpilot-b").unwrap();
    assert_ne!(stranger["Id"], b.as_str());
    assert!(!Inner::net_names(&stranger).contains(&"my-earners".to_owned()));
}

#[test]
fn a_volume_taken_before_the_retry_puts_the_saved_plan_back() {
    let Install { d, myst, .. } = install();
    let dir = tmp();
    d.i().crash_at = Some(1);
    assert_eq!(go(&d, dir.path()).code, KILLED);
    assert_eq!(d.status("cashpilot-mysterium"), "exited");
    let job = d.add(
        "users-backup-job",
        json!({}),
        &[("mysterium-data", "/backup")],
        &["bridge"],
        true,
    );
    let out = go(&d, dir.path());
    // As a fresh plan: a warning, and the earner earns on its own volume again.
    assert_eq!((out.code, out.failures, out.warnings), (0, 0, 1));
    assert_eq!(d.get("cashpilot-mysterium").unwrap()["Id"], myst.as_str());
    assert_eq!(d.status("cashpilot-mysterium"), "running");
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.vol_labels("mysterium-data"), Value::Null);
    assert!(State::new(dir.path()).all("plans").unwrap().is_empty());
    Engine::remove_container(&d, &job).unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.data("mysterium-data"), Some(identity()));
    assert_eq!(d.vol_labels("mysterium-data")[OWNER_LABEL], OWNER);
    assert_eq!(d.status("cashpilot-mysterium"), "running");
}

#[test]
fn a_failed_backup_after_a_partial_removal_keeps_the_plan_of_the_removed_earner() {
    let d = Fake::new();
    d.volume("shared", files(&[("f", "1")]), Value::Null);
    let first = d.add(
        "cashpilot-a",
        worker_labels(),
        &[("shared", "/s")],
        &["bridge"],
        true,
    );
    d.add(
        "cashpilot-b",
        worker_labels(),
        &[("shared", "/s")],
        &["bridge"],
        true,
    );
    let dir = tmp();
    save_plan(&d, dir.path(), &["cashpilot-a", "cashpilot-b"], &["shared"]);
    // A run killed while it removed the earners: only the plan still holds cashpilot-a.
    Engine::remove_container(&d, &first).unwrap();
    d.i().fail_copies = 1;
    assert_eq!(go(&d, dir.path()).code, 1);
    assert_eq!(d.status("cashpilot-b"), "running");
    assert_eq!(State::new(dir.path()).all("plans").unwrap().len(), 1);
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.status("cashpilot-a"), "running");
    assert_eq!(d.status("cashpilot-b"), "running");
    assert_eq!(d.data("shared"), Some(files(&[("f", "1")])));
}

/// After the restore removed the original, an unlabelled volume took its name. A retry must
/// keep the backup, the record and the plan and touch neither volume, whatever the creation
/// times say, unless the record proves that volume is the original. `legacy` drops the record's
/// `cut_over` mark, as a 3.x record never has one; `transient` makes the retry's first inspect
/// of the volume fail, so the rollback decides about the record. Once that volume is moved
/// away, the next run finishes from the backup.
fn a_volume_that_took_the_name_after_the_cutover(
    created: Option<&str>,
    live: Option<&str>,
    legacy: bool,
    transient: bool,
) {
    let Install { d, .. } = install();
    let vol = "mysterium-data";
    let backup = backup_name(vol);
    let dir = tmp();
    let theirs = files(&[("photos", "the operator's own")]);
    d.i().vols.get_mut(vol).unwrap().created = created.map(String::from);
    d.i()
        .squat_on_create
        .insert(vol.into(), (json!({}), theirs.clone()));
    assert_eq!(go(&d, dir.path()).code, 1);
    let state = State::new(dir.path());
    let mut record = state.get("volumes", vol).unwrap().unwrap();
    assert_eq!(record["cut_over"], json!(true));
    if legacy {
        record.as_object_mut().unwrap().remove("cut_over");
        state.put("volumes", vol, &record).unwrap();
    }
    d.i().vols.get_mut(vol).unwrap().created = live.map(String::from);
    let copies = d.copies().len();
    if transient {
        d.i()
            .volume_errors
            .insert(vol.into(), vec!["daemon busy".into()]);
        assert_eq!(go(&d, dir.path()).code, 1);
        assert!(state.get("volumes", vol).unwrap().is_some());
        assert_eq!(state.all("plans").unwrap().len(), 1);
    }
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(&backup), Some(identity()));
    assert_eq!(d.data(vol), Some(theirs));
    let kept = state.get("volumes", vol).unwrap().unwrap();
    assert_eq!(kept["digest"], fake_digest(&identity()));
    assert_eq!(state.all("plans").unwrap().len(), 1);
    assert!(d.get("cashpilot-mysterium").is_none());
    Engine::remove_volume(&d, vol).unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.data(vol), Some(identity()));
    assert_eq!(d.vol_labels(vol)[OWNER_LABEL], OWNER);
    assert_eq!(d.status("cashpilot-mysterium"), "running");
}

#[test]
fn a_3x_record_without_a_creation_time_never_takes_a_volume_that_took_the_name_for_the_original() {
    a_volume_that_took_the_name_after_the_cutover(None, Some("2026-12-01T08:00:00Z"), true, false);
}

#[test]
fn a_3x_record_never_takes_a_volume_without_a_creation_time_for_the_original() {
    a_volume_that_took_the_name_after_the_cutover(Some("2024-03-01T10:00:00Z"), None, true, false);
}

#[test]
fn a_3x_record_with_another_creation_time_keeps_the_backup() {
    a_volume_that_took_the_name_after_the_cutover(
        Some("2024-03-01T10:00:00Z"),
        Some("2026-12-01T08:00:00Z"),
        true,
        false,
    );
}

#[test]
fn a_recorded_cutover_wins_over_equal_creation_times() {
    a_volume_that_took_the_name_after_the_cutover(
        Some("2026-12-01T08:00:00Z"),
        Some("2026-12-01T08:00:00Z"),
        false,
        false,
    );
}

#[test]
fn a_rollback_after_a_failed_inspect_keeps_an_unproven_3x_record() {
    a_volume_that_took_the_name_after_the_cutover(None, None, true, true);
}

#[test]
fn a_restore_cut_short_after_its_copy_never_empties_the_volume_for_a_changed_backup() {
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    let vol = "mysterium-data";
    let backup = backup_name(vol);
    // The copy back finished, but the run was killed before it saved `restored`; the backup
    // changed since.
    let changed = files(&[("node.db", "changed since the copy")]);
    d.i().data.insert(vol.into(), identity());
    d.i().data.insert(backup.clone(), changed.clone());
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(vol), Some(identity()));
    assert_eq!(d.data(&backup), Some(changed));
    let state = State::new(dir.path());
    let record = state.get("volumes", vol).unwrap().unwrap();
    assert_eq!(record["restored"], json!(false));
    assert_eq!(record["digest"], fake_digest(&identity()));
    assert_eq!(state.all("plans").unwrap().len(), 1);
}

#[test]
fn an_outsider_on_a_volume_past_the_cutover_stops_the_retry_before_any_copy() {
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    let vol = "mysterium-data";
    let backup = backup_name(vol);
    // No earner of the plan is left; another container mounts the half-restored volume and
    // writes to it.
    let outside = d.add("outside", json!({}), &[(vol, "/data")], &["bridge"], true);
    let theirs = files(&[("new", "written by the other container")]);
    d.i().data.insert(vol.into(), theirs.clone());
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(vol), Some(theirs));
    assert_eq!(d.data(&backup), Some(identity()));
    assert_eq!(d.status("outside"), "running");
    let state = State::new(dir.path());
    assert!(state.get("volumes", vol).unwrap().is_some());
    assert_eq!(state.all("plans").unwrap().len(), 1);
    // Once that container is gone, the next run finishes from the backup.
    Engine::remove_container(&d, &outside).unwrap();
    assert_eq!(go(&d, dir.path()).code, 0);
    assert_eq!(d.data(vol), Some(identity()));
    assert_eq!(d.status("cashpilot-mysterium"), "running");
}

#[test]
fn a_removal_cut_short_carries_on_from_the_recorded_creation_time() {
    let Install { d, .. } = install();
    let vol = "mysterium-data";
    let backup = backup_name(vol);
    let dir = tmp();
    // Killed before Docker removed the original; the earner is gone, and the mark is set only
    // once the original is.
    d.i().crash_on_remove_volume = Some(vol.into());
    assert_eq!(go(&d, dir.path()).code, KILLED);
    assert!(d.get("cashpilot-mysterium").is_none());
    let state = State::new(dir.path());
    assert_eq!(
        state.get("volumes", vol).unwrap().unwrap()["cut_over"],
        json!(false)
    );
    assert_eq!(d.vol_labels(vol), Value::Null);
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 0);
    // Its creation time, labels and data are the recorded ones: only the restore copied.
    assert_eq!(d.copies()[copies..], [(backup.clone(), vol.to_owned())]);
    assert_eq!(d.data(vol), Some(identity()));
    assert_eq!(d.data(&backup), Some(identity()));
    assert_eq!(d.vol_labels(vol)[OWNER_LABEL], OWNER);
    assert_eq!(d.status("cashpilot-mysterium"), "running");
}

#[test]
fn a_volume_made_again_by_hand_before_the_cutover_never_overwrites_the_backup() {
    let Install { d, myst, .. } = install();
    let vol = "mysterium-data";
    let backup = backup_name(vol);
    let dir = tmp();
    save_plan(&d, dir.path(), &["cashpilot-mysterium"], &[vol]);
    Engine::create_volume(&d, &backup, &json!({BACKUP_LABEL: vol})).unwrap();
    d.i().data.insert(backup.clone(), identity());
    State::new(dir.path())
        .put(
            "volumes",
            vol,
            &json!({"volume": vol, "backup": backup, "backed_up": true, "restored": false,
                    "cut_over": false, "digest": fake_digest(&identity()), "labels": {},
                    "created": "2024-03-01T10:00:00Z", "used_by": ["cashpilot-mysterium"]}),
        )
        .unwrap();
    // The earner is gone and the original was replaced by hand before the restore marked it.
    Engine::remove_container(&d, &myst).unwrap();
    let theirs = files(&[("photos", "the operator's own")]);
    {
        let mut i = d.i();
        i.vols.get_mut(vol).unwrap().created = Some("2026-12-01T08:00:00Z".into());
        i.data.insert(vol.into(), theirs.clone());
    }
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(d.copies().is_empty());
    assert_eq!(d.data(&backup), Some(identity()));
    assert_eq!(d.data(vol), Some(theirs));
    assert_eq!(State::new(dir.path()).all("plans").unwrap().len(), 1);
}

/// The real [`Engine`] against a daemon on a Unix socket: it asks for the API version on
/// connect (docker-py `version="auto"`), inspects each listed container, removes with `force`,
/// and a delete of something already gone is `NotFound`, which stops the step as in 3.x.
#[cfg(unix)]
#[test]
fn the_docker_engine_speaks_docker_py_semantics_over_the_socket() {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::Path as UrlPath;
    use axum::http::{StatusCode, Uri};
    use axum::routing::{delete, get};
    use cashpilot_worker_runtime::docker::DockerClient;
    use cashpilot_worker_runtime::owner_migrate::engine::{DockerEngine, MIGRATOR_TIMEOUT};

    assert_eq!(MIGRATOR_TIMEOUT, std::time::Duration::from_secs(900));
    let dir = tmp();
    let sock = dir.path().join("docker.sock");
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&seen);
    let app = Router::new()
        .route(
            "/version",
            get(|| async { axum::Json(json!({"ApiVersion": "1.47", "Version": "27.0.0"})) }),
        )
        .route(
            "/containers/json",
            get(|| async { axum::Json(json!([{"Id": "c1"}, {"Id": "c2"}])) }),
        )
        .route(
            "/containers/{id}/json",
            get(|UrlPath(id): UrlPath<String>| async move {
                axum::Json(
                    json!({"Id": id, "Name": format!("/{id}"), "State": {"Status": "running"}}),
                )
            }),
        )
        .route(
            "/containers/{id}",
            delete(move |uri: Uri| {
                let log = Arc::clone(&log);
                async move {
                    log.lock().unwrap().push(uri.to_string());
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/volumes/{name}",
            delete(|| async {
                (
                    StatusCode::NOT_FOUND,
                    axum::Json(json!({"message": "get gone: no such volume"})),
                )
            }),
        );
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let server_sock = sock.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::UnixListener::bind(&server_sock).unwrap();
            ready_tx.send(()).unwrap();
            let _ = axum::serve(listener, app).await;
        });
    });
    ready_rx.recv().unwrap();

    let client = DockerClient::from_host(&format!("unix://{}", sock.display())).unwrap();
    let engine = DockerEngine::connect(client).unwrap();
    assert_eq!(engine.api_version(), "1.47");
    let listed = engine.containers(true, &json!({"label": ["x"]})).unwrap();
    let names: Vec<&str> = listed.iter().map(|c| c["Name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["/c1", "/c2"]);
    engine.remove_container("c1").unwrap();
    assert_eq!(seen.lock().unwrap().as_slice(), ["/containers/c1?force=1"]);
    assert!(matches!(
        engine.remove_volume("gone"),
        Err(EngineError::NotFound(_))
    ));
}

// -- retries the reviews of #1475 found, each ending with every volume kept -------------------
//
// Every case below ends with the identity whole, no backup written over, no other container's
// data wiped and no unrelated container touched. Where the migration cannot show that the state
// is what it left, it stops with everything kept, and that is what the case asserts.

const V: &str = "mysterium-data";
const N: &str = "cashpilot-mysterium";
const T: &str = "2026-12-01T08:00:00Z";

/// After the restore removed the original, an unlabelled volume took the name while it made the
/// new one. `created` is the original's creation time and `live` the one the retry reads;
/// `legacy` drops the record's `cut_over` mark, as 3.x never writes one; `transient` fails the
/// retry's first inspect of the volume.
fn review_collision(created: Option<&str>, live: Option<&str>, legacy: bool, transient: bool) {
    let Install { d, .. } = install();
    let backup = backup_name(V);
    let dir = tmp();
    let theirs = files(&[("photos", "unrelated data")]);
    d.i().vols.get_mut(V).unwrap().created = created.map(String::from);
    d.i()
        .squat_on_create
        .insert(V.into(), (json!({}), theirs.clone()));
    assert_eq!(go(&d, dir.path()).code, 1);
    let state = State::new(dir.path());
    let mut record = state.get("volumes", V).unwrap().unwrap();
    assert_eq!(record["cut_over"], json!(true));
    if legacy {
        record.as_object_mut().unwrap().remove("cut_over");
        state.put("volumes", V, &record).unwrap();
    }
    d.i().vols.get_mut(V).unwrap().created = live.map(String::from);
    let copies = d.copies().len();
    if transient {
        d.i()
            .volume_errors
            .insert(V.into(), vec!["temporary".into()]);
        assert_eq!(go(&d, dir.path()).code, 1);
        assert!(state.get("volumes", V).unwrap().is_some());
        assert_eq!(state.all("plans").unwrap().len(), 1);
    }
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    // Not the original, or (the same creation time) not holding the recorded data.
    assert!(
        error_line(&out, "is not the volume whose data")
            || error_line(&out, "changed since its backup")
    );
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(&backup), Some(identity()));
    assert_eq!(d.data(V), Some(theirs));
    assert_eq!(
        state.get("volumes", V).unwrap().unwrap()["digest"],
        fake_digest(&identity())
    );
    assert_eq!(state.all("plans").unwrap().len(), 1);
}

#[test]
fn review_legacy_no_recorded_time() {
    review_collision(None, Some(T), true, false);
}

#[test]
fn review_legacy_no_live_time() {
    review_collision(Some("2024-03-01T10:00:00Z"), None, true, false);
}

#[test]
fn review_legacy_unequal_times() {
    review_collision(Some("2024-03-01T10:00:00Z"), Some(T), true, false);
}

#[test]
fn review_marked_equal_times() {
    review_collision(Some(T), Some(T), false, false);
}

#[test]
fn review_rollback_forgets_legacy_record() {
    review_collision(None, None, true, true);
}

#[test]
fn review_corrupt_backup_after_completed_copy_prior_to_record() {
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    let backup = backup_name(V);
    // The helper finished the copy back, but the run was killed before it saved `restored`;
    // then the backup changed.
    let changed = files(&[("bad", "changed since copy")]);
    d.i().data.insert(V.into(), identity());
    d.i().data.insert(backup.clone(), changed.clone());
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(V), Some(identity()));
    assert_eq!(d.data(&backup), Some(changed));
}

#[test]
fn review_outside_writer_during_retry_after_removal() {
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    d.add("outside", json!({}), &[(V, "/data")], &["bridge"], true);
    let theirs = files(&[("new", "outside data")]);
    d.i().data.insert(V.into(), theirs.clone());
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(V), Some(theirs));
    assert_eq!(d.data(&backup_name(V)), Some(identity()));
    assert_eq!(d.status("outside"), "running");
}

#[test]
fn review_kill_after_mark_before_removal() {
    // A record marked past the cutover while the original is still there is not a state the
    // migration leaves: it sets the mark once the original is gone. So the unlabelled volume at
    // the name is never taken for the original, and the run stops with both kept.
    let Install { d, myst, .. } = install();
    let dir = tmp();
    save_plan(&d, dir.path(), &[N], &[V]);
    let mut m = Migrator::new(&d, State::new(dir.path()), "sha256:worker", "cashpilot", "");
    Engine::stop(&d, &myst).unwrap();
    m.back_up(V, &[N.into()], &BTreeSet::from([myst.clone()]))
        .unwrap();
    Engine::remove_container(&d, &myst).unwrap();
    let state = State::new(dir.path());
    let mut record = state.get("volumes", V).unwrap().unwrap();
    record["cut_over"] = json!(true);
    state.put("volumes", V, &record).unwrap();
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(error_line(&out, "already removed the original"));
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(V), Some(identity()));
    assert_eq!(d.data(&backup_name(V)), Some(identity()));
    assert_eq!(state.all("plans").unwrap().len(), 1);
}

/// A real backup saved `cut_over: false`, then the earner went: the state a run killed between
/// the removal of the containers and the restore leaves. `t` is the original's creation time.
fn probe_pre(t: Option<&str>) -> (Fake, tempfile::TempDir) {
    let Install { d, myst, .. } = install();
    let dir = tmp();
    d.i().vols.get_mut(V).unwrap().created = t.map(String::from);
    save_plan(&d, dir.path(), &[N], &[V]);
    Engine::stop(&d, &myst).unwrap();
    let mut m = Migrator::new(&d, State::new(dir.path()), "sha256:worker", "cashpilot", "");
    m.back_up(V, &[N.into()], &BTreeSet::from([myst.clone()]))
        .unwrap();
    Engine::remove_container(&d, &myst).unwrap();
    assert_eq!(
        State::new(dir.path()).get("volumes", V).unwrap().unwrap()["cut_over"],
        false
    );
    (d, dir)
}

/// A person replaces the volume at the name.
fn probe_replace(d: &Fake, data: Files, labels: Value, time: Option<&str>) {
    Engine::remove_volume(d, V).unwrap();
    d.volume(V, data, labels);
    d.i().vols.get_mut(V).unwrap().created = time.map(String::from);
}

/// The plan and the records stay, and the backup holds the identity.
fn kept_for_the_operator(d: &Fake, dir: &Path) {
    let state = State::new(dir);
    assert_eq!(state.all("plans").unwrap().len(), 1);
    assert_eq!(
        state.get("volumes", V).unwrap().unwrap()["digest"],
        fake_digest(&identity())
    );
    assert_eq!(d.data(&backup_name(V)), Some(identity()));
}

#[test]
fn probe_false_missing_time() {
    let (d, dir) = probe_pre(None);
    let other = files(&[("other", "data")]);
    probe_replace(&d, other.clone(), json!({}), Some(T));
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(error_line(&out, "is not the volume whose data"));
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(V), Some(other));
    kept_for_the_operator(&d, dir.path());
}

#[test]
fn probe_false_equal_time() {
    // The same creation time on another volume, which Docker's stamp makes all but impossible:
    // the data still has to be the recorded data before anything is removed.
    let (d, dir) = probe_pre(Some(T));
    let other = files(&[("other", "data")]);
    probe_replace(&d, other.clone(), json!({}), Some(T));
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(error_line(&out, "changed since its backup"));
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(V), Some(other));
    kept_for_the_operator(&d, dir.path());
}

#[test]
fn probe_legacy_equal_time() {
    review_collision(Some(T), Some(T), true, false);
}

#[test]
fn probe_fresh_id() {
    // A new worker container took the earner's name and mounts an unrelated volume of the
    // recorded name. The saved plan refuses it, and no new plan is made beside it.
    let (Install { d, myst, .. }, dir) = killed_past_the_cutover();
    write_3x_volume_record(dir.path(), &backup_name(V), &fake_digest(&identity()));
    let other = files(&[("other", "data")]);
    probe_replace(&d, other.clone(), json!({}), None);
    let id = d.add(N, worker_labels(), &[(V, "/data")], &["bridge"], true);
    assert_ne!(id, myst);
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    let plans = State::new(dir.path()).all("plans").unwrap();
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0]["containers"][0]["Id"], myst.as_str());
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(&backup_name(V)), Some(identity()));
    assert_eq!(d.data(V), Some(other));
    assert_eq!(d.status(&id), "running");
}

#[test]
fn probe_rename() {
    // The earner, by the id the plan saved, still mounts the original under another name: that
    // is the original, and the verified 3.x backup is used as it is.
    let Install { d, myst, .. } = install();
    let dir = tmp();
    save_plan(&d, dir.path(), &[N], &[V]);
    d.edit(&myst, |c| c["Name"] = json!("/moved"));
    d.volume(&backup_name(V), identity(), json!({BACKUP_LABEL: V}));
    std::fs::create_dir_all(dir.path().join("volumes")).unwrap();
    write_3x_volume_record(dir.path(), &backup_name(V), &fake_digest(&identity()));
    let out = go(&d, dir.path());
    assert_eq!(out.code, 0, "{:?}", out.lines);
    assert_eq!(d.copies(), [(backup_name(V), V.to_owned())]);
    assert_eq!(d.data(&backup_name(V)), Some(identity()));
    assert_eq!(d.data(V), Some(identity()));
    assert_eq!(d.status(N), "running");
}

#[test]
fn probe_name_matching_old_id() {
    // An unrelated container is named after the removed earner's full id; Docker resolves a
    // name too, so the answer is held against the id itself.
    let (Install { d, myst, .. }, dir) = killed_past_the_cutover();
    let id = d.add(&myst, json!({}), &[], &["bridge"], true);
    let out = go(&d, dir.path());
    assert_eq!(out.code, 0, "{:?}", out.lines);
    assert!(
        d.get(&id).is_some(),
        "removed an unrelated container named after the old id"
    );
    assert_eq!(d.status(&id), "running");
    assert_eq!(d.data(V), Some(identity()));
    assert_eq!(d.status(N), "running");
}

#[test]
fn probe_backup_mounted() {
    let (d, dir) = probe_pre(Some(T));
    let b = backup_name(V);
    d.add("outside", json!({}), &[(&b, "/data")], &["bridge"], true);
    let extra = files(&[("operator", "only copy")]);
    d.i().data.insert(b.clone(), extra.clone());
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(&b), Some(extra));
    assert_eq!(d.data(V), Some(identity()));
    assert_eq!(d.status("outside"), "running");
}

#[test]
fn probe_owned_replacement() {
    // Another worker-labelled volume, with another identity, took the half restored name: it
    // lacks this migration's id, so it is never emptied.
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    let theirs = files(&[("another", "identity")]);
    probe_replace(&d, theirs.clone(), owner(), Some(T));
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(error_line(&out, "is not the volume this migration made"));
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(V), Some(theirs));
    assert!(d.get(N).is_none());
    kept_for_the_operator(&d, dir.path());
}

#[test]
fn probe_identical_stranger() {
    // The same data under another project's label, after the migration removed the original.
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    probe_replace(&d, identity(), json!({"project": "other"}), Some(T));
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.vol_labels(V), json!({"project": "other"}));
    assert_eq!(d.data(V), Some(identity()));
    kept_for_the_operator(&d, dir.path());
}

/// A run killed while it recreated the earner: the volume is restored and recorded so.
fn probe_restored() -> (Fake, tempfile::TempDir) {
    let Install { d, .. } = install();
    let dir = tmp();
    d.i().crash_on_create = true;
    assert_eq!(go(&d, dir.path()).code, KILLED);
    assert_eq!(
        State::new(dir.path()).get("volumes", V).unwrap().unwrap()["restored"],
        true
    );
    (d, dir)
}

#[test]
fn probe_restored_outside() {
    // The volume this migration restored, which another container uses now: it is only mounted
    // again, never copied into.
    let (d, dir) = probe_restored();
    let before = d.copies();
    let extra = files(&[("operator", "new")]);
    d.add("outside", json!({}), &[(V, "/data")], &["bridge"], true);
    d.i().data.insert(V.into(), extra.clone());
    let out = go(&d, dir.path());
    assert_eq!(out.code, 0, "{:?}", out.lines);
    assert_eq!(d.copies(), before);
    assert_eq!(d.data(V), Some(extra));
    assert_eq!(d.status("outside"), "running");
    assert_eq!(d.status(N), "running");
}

#[test]
fn probe_restored_replaced_outside() {
    // The restored volume was replaced by one this migration did not make: the earner is never
    // recreated on it.
    let (d, dir) = probe_restored();
    let extra = files(&[("operator", "new")]);
    probe_replace(&d, extra.clone(), owner(), Some(T));
    d.add("outside", json!({}), &[(V, "/data")], &["bridge"], true);
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(V), Some(extra));
    assert!(
        d.get(N).is_none(),
        "started the earner on an unrelated volume"
    );
    kept_for_the_operator(&d, dir.path());
}

#[test]
fn probe_partial_backup_mounted() {
    // Killed while it copied into the backup; another container then mounted that half copy and
    // wrote to it. It is never emptied while mounted, and the earner earns on its own volume.
    let Install { d, myst, .. } = install();
    let dir = tmp();
    d.i().crash_at = Some(1);
    assert_eq!(go(&d, dir.path()).code, KILLED);
    let b = backup_name(V);
    d.add("outside", json!({}), &[(&b, "/data")], &["bridge"], true);
    let extra = files(&[("recent", "outside data")]);
    d.i().data.insert(b.clone(), extra.clone());
    let out = go(&d, dir.path());
    assert_eq!((out.code, out.failures, out.warnings), (0, 0, 1));
    assert!(d.copies().is_empty());
    assert_eq!(d.data(&b), Some(extra));
    assert_eq!(d.data(V), Some(identity()));
    assert_eq!(d.get(N).unwrap()["Id"], myst.as_str());
    assert_eq!(d.status(N), "running");
    assert_eq!(d.status("outside"), "running");
}

#[test]
fn probe_known_other_same_tree() {
    // Another known creation time and another project's label, with the same data: not the
    // original, whatever the data says.
    let (d, dir) = probe_pre(Some("2023-10-01T01:02:03Z"));
    probe_replace(&d, identity(), json!({"project": "other"}), Some(T));
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.vol_labels(V), json!({"project": "other"}));
    assert_eq!(d.data(V), Some(identity()));
    kept_for_the_operator(&d, dir.path());
}

#[test]
fn probe_false_rollback() {
    let (d, dir) = probe_pre(None);
    let other = files(&[("other", "data")]);
    probe_replace(&d, other.clone(), json!({}), Some(T));
    d.i()
        .volume_errors
        .insert(V.into(), vec!["intermittent".into()]);
    let copies = d.copies().len();
    assert_eq!(go(&d, dir.path()).code, 1);
    assert!(State::new(dir.path()).get("volumes", V).unwrap().is_some());
    assert_eq!(go(&d, dir.path()).code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(V), Some(other));
    kept_for_the_operator(&d, dir.path());
}

#[test]
fn probe_unlink() {
    // The plan cannot be dropped: the rollback logs it and the caller still gets the first error.
    let Install { d, myst, .. } = install();
    let dir = tmp();
    save_plan(&d, dir.path(), &[N], &[V]);
    let state = State::new(dir.path());
    let mut plan = state.get("plans", N).unwrap().unwrap();
    state.drop_record("plans", N).unwrap();
    std::fs::create_dir(dir.path().join("plans").join(format!("{N}.json"))).unwrap();
    let mut m = Migrator::new(&d, state, "sha256:worker", "cashpilot", "");
    d.i()
        .volume_errors
        .insert(V.into(), vec!["first inspect".into()]);
    let err = m.run_plan(&mut plan).unwrap_err();
    assert!(format!("{err:?}").contains("first inspect"));
    assert!(
        m.log
            .lines
            .iter()
            .any(|(_, s)| s.contains("could not be dropped"))
    );
    assert_eq!(d.status(&myst), "running");
    assert_eq!(d.data(V), Some(identity()));
}

#[test]
fn probe_late_user() {
    // A writer mounts the half restored volume while the backup is read: the copy, read right
    // after, sees it and stops.
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    d.i().after_digest = Some((backup_name(V), V.to_owned(), true));
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.status("new-writer"), "running");
    assert_eq!(d.data(V), Some(files(&[("recent", "outside data")])));
    kept_for_the_operator(&d, dir.path());
}

#[test]
fn probe_live_backup_writer() {
    // The volume holds the whole copy already, and a container that mounts the backup writes to
    // it: the run stops before it reads either.
    let (Install { d, .. }, dir) = killed_past_the_cutover();
    d.i().data.insert(V.into(), identity());
    let b = backup_name(V);
    d.add(
        "backup-user",
        json!({}),
        &[(&b, "/backup")],
        &["bridge"],
        true,
    );
    d.i().after_digest = Some((b.clone(), b.clone(), false));
    let copies = d.copies().len();
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert_eq!(d.copies().len(), copies);
    assert_eq!(d.data(V), Some(identity()));
    assert_eq!(d.data(&b), Some(identity()));
}

#[test]
fn probe_recovery_writer() {
    // The stated limit: Docker has no lock on a volume, so a writer that mounts the original,
    // writes and goes again between the last read and the removal is not seen. The identity is
    // whole in the backup and the new volume; that one write is lost. The operator steps say to
    // stop every other container on these volumes before the migration runs.
    let Install { d, .. } = install();
    let dir = tmp();
    d.i().crash_on_remove_volume = Some(V.into());
    assert_eq!(go(&d, dir.path()).code, KILLED);
    d.i().after_digest = Some((V.into(), V.into(), false));
    d.i().skip_reads = 1;
    let out = go(&d, dir.path());
    assert_eq!(out.code, 0, "{:?}", out.lines);
    assert!(d.i().after_digest.is_none(), "the write happened");
    assert_eq!(d.data(V), Some(identity()));
    assert_eq!(d.data(&backup_name(V)), Some(identity()));
}

#[test]
fn probe_recovery_writer_early() {
    let Install { d, .. } = install();
    let dir = tmp();
    d.i().crash_on_remove_volume = Some(V.into());
    assert_eq!(go(&d, dir.path()).code, KILLED);
    d.i().after_digest = Some((V.into(), V.into(), false));
    let out = go(&d, dir.path());
    assert_eq!(out.code, 1);
    assert!(error_line(&out, "changed since its backup"));
    assert_eq!(d.data(V), Some(files(&[("recent", "outside data")])));
    assert_eq!(d.data(&backup_name(V)), Some(identity()));
}

/// A saved plan, killed first at the removal of the original if `recovery`, and traced.
fn traced(recovery: bool) -> (Fake, tempfile::TempDir) {
    let Install { d, .. } = install();
    let dir = tmp();
    save_plan(&d, dir.path(), &[N], &[V]);
    if recovery {
        d.i().crash_on_remove_volume = Some(V.into());
        assert_eq!(go(&d, dir.path()).code, KILLED);
    }
    d.i().state_dir = Some(dir.path().to_owned());
    d.i().trace = true;
    (d, dir)
}

/// What every run killed anywhere leaves behind: the next run ends whole.
fn finished_whole(d: &Fake, dir: &Path, n: usize) {
    let out = go(d, dir);
    assert_eq!(out.code, 0, "{n} {:?}", out.lines);
    assert_eq!(d.data(V), Some(identity()), "{n}");
    assert_eq!(d.data(&backup_name(V)), Some(identity()), "{n}");
    assert_eq!(d.status(N), "running", "{n}");
    assert_eq!(d.vol_labels(V)[OWNER_LABEL], OWNER, "{n}");
}

#[test]
fn probe_boundaries() {
    for recovery in [false, true] {
        let (d, dir) = traced(recovery);
        assert_eq!(go(&d, dir.path()).code, 0);
        let trace = d.i().events.clone();
        assert!(trace.len() > 40, "recovery={recovery} {trace:?}");
        for n in 1..=trace.len() {
            let (d, dir) = traced(recovery);
            d.i().kill = n;
            assert_eq!(go(&d, dir.path()).code, KILLED, "{n}");
            assert_eq!(d.i().events, trace[..n]);
            assert!(
                d.data(V) == Some(identity()) || d.data(&backup_name(V)) == Some(identity()),
                "lost both at {n}"
            );
            finished_whole(&d, dir.path(), n);
        }
    }
}

/// A record is written to a temporary file and renamed into place, so a kill leaves it either
/// as it was or as it is now. Each kill before an engine call already sees every record written
/// since the call before; this puts the state folder back as it was before that earlier call,
/// which is a kill right after it, before the records that follow it were renamed into place.
#[test]
fn probe_state_writes() {
    for recovery in [false, true] {
        let (d, dir) = traced(recovery);
        assert_eq!(go(&d, dir.path()).code, 0);
        let calls = d.i().events.len();
        let mut tried = 0;
        for n in 2..=calls + 1 {
            let (d, dir) = traced(recovery);
            if n <= calls {
                d.i().kill = n;
                assert_eq!(go(&d, dir.path()).code, KILLED, "{n}");
            } else {
                assert_eq!(go(&d, dir.path()).code, 0);
            }
            let before = d.i().snapshots[n - 2].clone();
            if before == read_tree(dir.path()) {
                continue;
            }
            tried += 1;
            write_tree(dir.path(), &before);
            d.i().trace = false;
            assert!(
                d.data(V) == Some(identity()) || d.data(&backup_name(V)) == Some(identity()),
                "lost both at {n}"
            );
            finished_whole(&d, dir.path(), n);
        }
        // The fence network's record and its end, the volume record when the backup starts and
        // once it is verified, the cutover and restore marks, and the plan's end; after a kill
        // at the removal, the last three.
        assert_eq!(tried, if recovery { 3 } else { 7 }, "recovery={recovery}");
    }
}
