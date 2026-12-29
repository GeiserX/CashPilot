//! What removing a service takes with it, read off its containers (Go
//! `internal/runtime/removal.go`). The question to the user and the removal itself go by the same
//! plan, so an answer covers only what it named.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::i18n::say;

/// One place a deployed service keeps data on this machine (mirrors Go `runtime.DataMount`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataMount {
    /// Path inside the container.
    pub target: String,
    /// Named volume or host folder for a bind mount.
    pub source: String,
    /// True for a Docker volume (the only kind a removal can delete).
    pub volume: bool,
    /// Marks data that cannot be recovered if destroyed.
    pub critical: bool,
    /// Plain description of what is lost if deleted.
    pub holds: String,
    /// It has the name of an unnamed volume and goes with its container. Docker keeps it when
    /// something else uses it, so nobody says before that it is deleted.
    #[serde(default)]
    pub uncertain: bool,
}

/// What a container that a removal takes is to the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakenRole {
    /// The service's own container, or the one set aside when nothing has its name.
    Service,
    /// The one that a deploy set aside beside it.
    SetAside,
    /// Copy N, or the one set aside when nothing has its name.
    Copy,
    /// The one that a deploy set aside beside copy N.
    CopySetAside,
    /// The earner of a copy through a proxy.
    ProxiedEarner,
    /// The tunnel of a copy through a proxy.
    Tunnel,
    /// The container that a tunnel reaches its proxy through. Go removes it with the tunnel and
    /// does not say so.
    Gate,
    /// One that only the note about an unfinished deploy names. Go does not know it.
    Noted,
}

/// One mount of a container that a removal takes.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct TakenMount {
    /// `volume` or `bind`, as Docker says it.
    pub kind: String,
    /// The name of a volume.
    pub name: String,
    pub source: String,
    pub target: String,
}

/// One container that a removal takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenContainer {
    pub role: TakenRole,
    /// 1 is the service itself.
    pub instance: u32,
    pub id: String,
    pub mounts: Vec<TakenMount>,
}

/// Checked preview of what a removal would delete (mirrors Go `runtime.RemovalPlan`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalPlan {
    pub slug: String,
    pub name: String,
    /// The service's own container. The removal takes no other one in its place.
    #[serde(default)]
    pub container_id: String,
    /// The volumes that the answer about the data decides, on every container the removal takes.
    #[serde(default)]
    pub volumes: Vec<DataMount>,
    /// The folders of the user. They are never deleted.
    #[serde(default)]
    pub binds: Vec<DataMount>,
    /// False when the service is absent from the catalog, treating every volume as critical.
    #[serde(default)]
    pub catalog_known: bool,
    /// Every volume that may still be there after the removal, when the data is kept.
    #[serde(default)]
    pub left_when_kept: Vec<String>,
    /// The same when the data is deleted.
    #[serde(default)]
    pub left_when_deleted: Vec<String>,
    /// Some volume is surely still there after the removal, also when the data is deleted.
    #[serde(skip)]
    pub keeps_data: bool,
    /// It runs through a proxy, and its data stays whatever is answered.
    #[serde(default)]
    pub routed: bool,
    /// Names every container the removal takes and what each mounts. Empty: there is none.
    #[serde(default)]
    pub fingerprint: String,
    #[serde(skip)]
    pub taken: Vec<TakenContainer>,
    /// What the catalog marks as unrecoverable, by container path. `None`: it does not know the
    /// service.
    #[serde(skip)]
    pub critical_targets: Option<BTreeMap<String, String>>,
}

/// What the removal does to one volume. The worst that any container brings counts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fate {
    Kept,
    Maybe,
    Gone,
}

/// Docker and Podman give a volume without a name one of 64 hex digits.
fn is_unnamed(volume: &str) -> bool {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    volume.len() == 64 && volume.bytes().all(hex)
}

/// Without the slash at the end, so that a path of the catalog and one of Docker compare equal.
fn clean_target(path: &str) -> &str {
    match path.trim() {
        "/" => "/",
        path => path.trim_end_matches('/'),
    }
}

impl TakenContainer {
    fn volumes(&self) -> impl Iterator<Item = &str> {
        let volumes = self.mounts.iter().filter(|m| m.is_volume());
        volumes.map(|m| m.name.as_str())
    }

    /// Whether its unnamed volumes go with it, and which volumes are deleted by name after it.
    /// `own`: the volumes that only this copy has.
    fn takes(&self, delete_data: bool, own: &[String]) -> (bool, Vec<&str>) {
        match self.role {
            TakenRole::Service if delete_data => (true, self.volumes().collect()),
            TakenRole::SetAside => (delete_data, Vec::new()),
            TakenRole::Copy if delete_data => {
                let its_own = |name: &&str| own.iter().any(|o| o == name);
                (false, self.volumes().filter(its_own).collect())
            }
            // They have only the login of the proxy, in an unnamed one.
            TakenRole::Tunnel | TakenRole::Gate => (true, Vec::new()),
            _ => (false, Vec::new()),
        }
    }
}

impl TakenMount {
    fn is_volume(&self) -> bool {
        self.kind == "volume" && !self.name.is_empty()
    }
}

/// The volumes that only copy N of the service has.
pub type OwnCopyVolumes<'a> = &'a dyn Fn(u32) -> Vec<String>;

impl RemovalPlan {
    /// The plan for a removal of `slug` that takes `taken`.
    pub fn of(
        slug: &str,
        name: &str,
        critical: Option<&BTreeMap<String, String>>,
        taken: Vec<TakenContainer>,
    ) -> Self {
        let own = taken.iter().find(|c| c.role == TakenRole::Service);
        let plan = Self {
            slug: slug.to_owned(),
            name: name.to_owned(),
            container_id: own.map(|c| c.id.clone()).unwrap_or_default(),
            catalog_known: critical.is_some(),
            critical_targets: critical.cloned(),
            taken,
            ..Self::default()
        };
        plan.settle(&|_| Vec::new())
    }

    /// Say what is deleted and what stays, for both answers (Go `Settle`).
    pub fn settle(mut self, own: OwnCopyVolumes<'_>) -> Self {
        let kept = self.fates(false, own);
        let deleted = self.fates(true, own);
        self.left_when_kept = left_of(&kept);
        self.left_when_deleted = left_of(&deleted);
        self.keeps_data = deleted.values().any(|fate| *fate == Fate::Kept);
        let critical = |target: &str| match &self.critical_targets {
            None => Some(say("go.runtime.removal.unknownHolds", &[])),
            Some(map) => {
                let marked = map.iter().find(|(path, _)| clean_target(path) == target);
                marked.map(|(_, holds)| holds.clone())
            }
        };
        let mut volumes: BTreeMap<&str, DataMount> = BTreeMap::new();
        let mut binds: BTreeMap<&str, DataMount> = BTreeMap::new();
        for m in self.taken.iter().flat_map(|c| &c.mounts) {
            let target = clean_target(&m.target).to_owned();
            let (source, seen, uncertain) = if m.is_volume() {
                let fate = deleted[m.name.as_str()];
                if kept[m.name.as_str()] == fate {
                    continue;
                }
                (&m.name, &mut volumes, fate == Fate::Maybe)
            } else if m.kind == "bind" && !m.source.is_empty() {
                (&m.source, &mut binds, false)
            } else {
                continue;
            };
            let volume = m.is_volume();
            // Nobody asks about a folder, so an unknown service does not mark it.
            let holds = critical(&target).filter(|_| volume || self.catalog_known);
            let entry = seen.entry(source).or_insert_with(|| DataMount {
                target: target.clone(),
                source: source.clone(),
                volume,
                uncertain,
                ..DataMount::default()
            });
            if let Some(holds) = holds.filter(|_| !entry.critical) {
                (entry.target, entry.critical, entry.holds) = (target, true, holds);
            }
        }
        let sorted = |seen: BTreeMap<&str, DataMount>| {
            let mut all: Vec<DataMount> = seen.into_values().collect();
            all.sort_by(|a, b| (&a.target, &a.source).cmp(&(&b.target, &b.source)));
            all
        };
        (self.volumes, self.binds) = (sorted(volumes), sorted(binds));
        self.fingerprint = self.fingerprint_of_taken();
        self
    }

    fn fates(&self, delete_data: bool, own: OwnCopyVolumes<'_>) -> BTreeMap<String, Fate> {
        let mut all = BTreeMap::new();
        for c in &self.taken {
            let (unnamed, named) = c.takes(delete_data, &own(c.instance));
            for name in c.volumes() {
                let fate = if named.contains(&name) {
                    Fate::Gone
                } else if unnamed && is_unnamed(name) {
                    Fate::Maybe
                } else {
                    Fate::Kept
                };
                let worst = all.entry(name.to_owned()).or_insert(fate);
                *worst = fate.max(*worst);
            }
        }
        all
    }

    fn fingerprint_of_taken(&self) -> String {
        if self.taken.is_empty() {
            return String::new();
        }
        let of_container = |c: &TakenContainer| {
            let mounts: BTreeSet<&TakenMount> = c.mounts.iter().collect();
            format!("{:?}", (&c.id, c.role, c.instance, mounts))
        };
        let parts: BTreeSet<String> = self.taken.iter().map(of_container).collect();
        let sum = Sha256::digest(format!("{:?}", (self.routed, parts)));
        sum.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Report whether deleting data would destroy any critical volume (mirrors Go `HasCritical`).
    pub fn has_critical(&self) -> bool {
        self.volumes.iter().any(|v| v.critical)
    }

    /// Why the data is not deleted without the second yes: each volume and what it holds (Go
    /// `criticalRefusal`).
    pub fn critical_refusal(&self) -> String {
        let named = |v: &DataMount| format!("{} ({}): {}", v.source, v.target, v.holds);
        let critical = self.volumes.iter().filter(|v| v.critical).map(named);
        let volumes = critical.collect::<Vec<_>>().join("; ");
        say(
            "go.runtime.removal.critical",
            &[("slug", &self.slug), ("volumes", &volumes)],
        )
    }

    /// The volumes that are deleted by name after the service's own container, when the user
    /// wants the data to go.
    pub fn service_volumes(&self) -> Vec<String> {
        let own = self.taken.iter().filter(|c| c.role == TakenRole::Service);
        own.flat_map(|c| c.volumes().map(str::to_owned)).collect()
    }

    /// Those of `volumes` that copy `instance` had when the plan was made.
    pub fn volumes_of_copy(&self, instance: u32, volumes: Vec<String>) -> Vec<String> {
        let copy = |c: &&TakenContainer| c.role == TakenRole::Copy && c.instance == instance;
        let had: BTreeSet<&str> = self
            .taken
            .iter()
            .filter(copy)
            .flat_map(TakenContainer::volumes)
            .collect();
        let named = volumes.into_iter().filter(|v| had.contains(v.as_str()));
        named.collect()
    }

    /// Whether the container `id` is one of those that the user confirmed.
    pub fn names(&self, id: &str) -> bool {
        self.taken.iter().any(|c| c.id == id)
    }

    /// Whether the user was told that the unnamed volumes of the set-aside container `id` can go.
    pub fn names_set_aside(&self, id: &str) -> bool {
        let is = |c: &TakenContainer| c.role == TakenRole::SetAside && c.id == id;
        self.taken.iter().any(is)
    }
}

fn left_of(fates: &BTreeMap<String, Fate>) -> Vec<String> {
    let left = fates.iter().filter(|(_, fate)| **fate != Fate::Gone);
    left.map(|(name, _)| name.clone()).collect()
}

/// What a removal left, read on the connection that it ran on (Go `services.RemovalResult`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalResult {
    /// Those of the asked volumes that are still there.
    pub volumes_present: Vec<String>,
    /// False: nobody knows which volumes are there.
    pub checked: bool,
    /// `docker`, `podman`, or empty when the engine did not say.
    pub cli: String,
    /// Which engine it was, for the commands that the user types.
    pub engine: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNNAMED: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn volume(name: &str, target: &str) -> TakenMount {
        TakenMount {
            kind: "volume".to_owned(),
            name: name.to_owned(),
            source: format!("/var/lib/docker/volumes/{name}/_data"),
            target: target.to_owned(),
        }
    }

    fn taken(role: TakenRole, instance: u32, id: &str, mounts: &[TakenMount]) -> TakenContainer {
        TakenContainer {
            role,
            instance,
            id: id.to_owned(),
            mounts: mounts.to_vec(),
        }
    }

    fn plan(containers: Vec<TakenContainer>) -> RemovalPlan {
        let keys = BTreeMap::from([("/keys/".to_owned(), "the identity".to_owned())]);
        RemovalPlan::of("demo", "cashpilot-demo", Some(&keys), containers)
    }

    fn named(plan: &RemovalPlan) -> Vec<(&str, bool, bool)> {
        let volumes = plan.volumes.iter();
        volumes
            .map(|v| (v.source.as_str(), v.critical, v.uncertain))
            .collect()
    }

    /// Each kind of container has its own rule, and a volume of two containers goes by the worse.
    #[test]
    fn a_plan_names_what_each_container_takes_with_it() {
        use TakenRole::*;
        let one = |role, instance| plan(vec![taken(role, instance, "a", &[volume("v", "/d")])]);
        assert_eq!(named(&one(Service, 1)), [("v", false, false)]);
        for role in [SetAside, Copy, CopySetAside, ProxiedEarner, Tunnel, Noted] {
            let plan = one(role, 2);
            assert_eq!(named(&plan), [], "{role:?}");
            assert_eq!(plan.left_when_deleted, ["v"], "{role:?}");
            assert!(plan.keeps_data, "{role:?}");
        }
        let both = plan(vec![
            taken(Noted, 1, "a", &[volume("v", "/d")]),
            taken(Service, 1, "b", &[volume("v", "/d")]),
        ]);
        assert_eq!(both.left_when_kept, ["v"]);
        assert!(both.left_when_deleted.is_empty() && !both.keeps_data);
        // Unnamed: only the service's own is deleted by its name.
        let unnamed = |role| plan(vec![taken(role, 1, "a", &[volume(UNNAMED, "/d")])]);
        assert_eq!(named(&unnamed(Service)), [(UNNAMED, false, false)]);
        assert_eq!(named(&unnamed(SetAside)), [(UNNAMED, false, true)]);
        assert_eq!(unnamed(SetAside).left_when_deleted, [UNNAMED]);
        assert!(!unnamed(SetAside).keeps_data && !unnamed(Tunnel).keeps_data);
        for role in [Copy, CopySetAside, ProxiedEarner, Tunnel, Noted] {
            assert_eq!(named(&unnamed(role)), [], "{role:?}");
        }
    }

    #[test]
    fn only_the_own_volumes_of_a_copy_go() {
        let copy = taken(
            TakenRole::Copy,
            2,
            "b",
            &[volume("own-2", "/d"), volume("shared", "/s")],
        );
        let plan = plan(vec![taken(TakenRole::Service, 1, "a", &[]), copy])
            .settle(&|n| vec![format!("own-{n}"), "not-mounted".to_owned()]);
        assert_eq!(named(&plan), [("own-2", false, false)]);
        assert_eq!(plan.left_when_deleted, ["shared"]);
        let asked = || vec!["own-2".to_owned(), "not-mounted".to_owned()];
        assert_eq!(plan.volumes_of_copy(2, asked()), ["own-2"]);
        assert!(plan.volumes_of_copy(3, asked()).is_empty());
    }

    /// Data that cannot be made again is found on a set-aside container too, and by a path with
    /// or without a slash at its end. Without the catalog every volume counts.
    #[test]
    fn critical_data_is_found_on_every_container() {
        let aside = taken(TakenRole::SetAside, 1, "b", &[volume(UNNAMED, "/keys")]);
        let own = taken(TakenRole::Service, 1, "a", &[volume("cache", "/cache")]);
        let plan = plan(vec![own.clone(), aside]);
        assert_eq!(
            named(&plan),
            [("cache", false, false), (UNNAMED, true, true)]
        );
        let refusal = plan.critical_refusal();
        assert!(refusal.contains(UNNAMED) && refusal.contains("the identity"));
        assert!(!refusal.contains("cache"), "{refusal}");
        let unknown = RemovalPlan::of("demo", "cashpilot-demo", None, vec![own]);
        assert_eq!(named(&unknown), [("cache", true, false)]);
        assert!(!unknown.catalog_known);
    }

    #[test]
    fn the_fingerprint_changes_with_each_container_and_each_mount() {
        let own = || taken(TakenRole::Service, 1, "a", &[volume("v", "/d")]);
        let copy = |n| taken(TakenRole::Copy, n, "b", &[]);
        let first = plan(vec![own(), copy(2)]).fingerprint;
        assert_eq!(first.len(), 64);
        assert_eq!(first, plan(vec![copy(2), own()]).fingerprint);
        for other in [
            vec![own()],
            vec![own(), copy(3)],
            vec![own(), copy(2), copy(3)],
            vec![own(), taken(TakenRole::Copy, 2, "c", &[])],
            vec![own(), taken(TakenRole::Noted, 2, "b", &[])],
            vec![own(), taken(TakenRole::Copy, 2, "b", &[volume("w", "/d")])],
        ] {
            assert_ne!(first, plan(other).fingerprint);
        }
        let mut routed = plan(vec![own(), copy(2)]);
        routed.routed = true;
        assert_ne!(first, routed.settle(&|_| Vec::new()).fingerprint);
        assert_eq!(plan(Vec::new()).fingerprint, "");
    }
}
