//! What an earlier version can do and this one cannot yet. Who uses that keeps the earlier
//! version: this one stops nothing, writes nothing in its folder, and says why.
//!
//! [`look`] is the one question about the folder. The start asks it before this process notes itself
//! there and before it takes a lock, at each start: a user can go back to the earlier version, use
//! such a thing there, and come back. A setup asks the same before it replaces the program, so it
//! never puts a program there that then refuses to start. What cannot be read refuses too, because
//! nobody knows then what would be lost.

use super::Stop;
use super::failure::before_a_setup;
use super::flow;
use super::native_node::{Node, nodes, own_home};
use super::old_vm::{self, GuardState, VmHost};
use super::preflight::{self, Preflight};
use super::start::{DataState, data_state_and_settings, temp_folder_stop, unfinished_takeover};
use super::texts;
use crate::config::DesktopConfig;
use crate::crypto::{NativeRegistry, load_native_registry};
use crate::helper::helper_args;
use crate::paths::TargetOs;
use crate::takeover::{
    HelperRegistrar, TakeoverRecord, available_disk_space, helper_folder_for, read_takeover_record,
};
use crate::task_read::Step;
use crate::upgrade::{ReadError, with_database_in_place};
use crate::vm_roles::WINVM_PRODUCT_DATA_DIR;
use cashpilot_store_desktop::DATABASE_NAME;
use rusqlite::{Connection, OptionalExtension};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The reason of a refusal because of a [`Feature`].
pub const REASON: &str = "feature_missing";
/// The same when the answer could not be read.
pub const REASON_UNKNOWN: &str = "feature_unknown";

/// Something of an earlier version that a takeover would break.
pub struct Feature {
    /// Its name in the table of what is not ready, where it has one.
    pub name: &'static str,
    /// `false` once this version can do it. The row is not asked then.
    pub missing: bool,
    used: fn(&Installation<'_>) -> Result<bool, Stop>,
    why: fn() -> String,
    /// What the user can do. Not "switch it off or remove it" where that costs more than it ends.
    next: fn() -> String,
}

/// The one list. A row is switched off when this version has the feature.
pub const FEATURES: &[Feature] = &[
    Feature {
        name: "secureVm",
        // On Linux this version manages the VM, and it keeps no list of what runs there: the VM
        // itself says it. So neither the VM nor an old row may ever keep the app from a start. A
        // record of the takeover that is lost makes a folder of this version look like an old one.
        missing: !cfg!(target_os = "linux"),
        used: |i| Ok(i.rows.secure_vm || (i.config.is_some() && i.secure_vm_is_here()?)),
        why: texts::uses_the_secure_vm,
        next: texts::keep_the_earlier_version_or_switch_off,
    },
    Feature {
        name: "serverCommands",
        missing: true,
        used: |i| Ok(i.config.is_some_and(takes_server_commands)),
        why: texts::takes_server_commands,
        next: texts::keep_the_earlier_version_or_switch_off,
    },
    Feature {
        name: "route",
        missing: true,
        used: |i| Ok(i.rows.through_a_proxy),
        why: texts::uses_proxied_copies,
        next: texts::keep_the_earlier_version_or_switch_off,
    },
    Feature {
        name: "stateBackups",
        missing: true,
        used: |i| Ok(i.rows.service_backup),
        why: texts::has_service_backups,
        next: texts::keep_the_earlier_version_or_switch_off,
    },
    Feature {
        name: "stateRestore",
        missing: true,
        used: |i| Ok(i.rows.unfinished_restore),
        why: texts::has_an_unfinished_restore,
        next: texts::keep_the_earlier_version_or_switch_off,
    },
];

struct Installation<'a> {
    /// `None`: this version worked here before. Then only the tables are asked, because this
    /// version never writes there what is asked for. The rest does not tell who made it: a user of
    /// this version can join a server too, and has no earlier version to go back to.
    config: Option<&'a DesktopConfig>,
    rows: Rows,
    vm: &'a dyn VmHost,
}

/// What the tables of the earlier version say.
#[derive(Default)]
struct Rows {
    secure_vm: bool,
    through_a_proxy: bool,
    service_backup: bool,
    unfinished_restore: bool,
    /// The services that run without Docker. This version has such services too.
    without_docker: Vec<String>,
}

/// A folder that this version may open, and what it found there.
pub struct Look {
    /// It has the data of an earlier version, which this one would take over now.
    pub earlier: bool,
    pub(super) record: Option<TakeoverRecord>,
    pub(super) data: DataState,
    /// An earlier takeover did not finish.
    pub(super) unfinished: bool,
    /// What runs without Docker, or why it cannot be taken over. In a folder of this version that
    /// matters only when an earlier version was opened again: this one has the same list.
    pub(super) nodes: Result<Vec<Node>, Stop>,
    /// The list that they are in.
    pub(super) list: NativeRegistry,
}

/// Whether this version may work in `app_dir`. It only reads. A folder that no version has used is
/// free.
pub fn look(app_dir: &Path, env: &BTreeMap<String, String>, vm: &dyn VmHost) -> Result<Look, Stop> {
    look_for(FEATURES, app_dir, env, vm)
}

/// [`look`] for who only needs to know whether this version may write there.
pub fn check(app_dir: &Path, vm: &dyn VmHost) -> Result<bool, Stop> {
    look(app_dir, &own_home(), vm).map(|found| found.earlier)
}

/// What a setup asks before it replaces the program of the earlier version. The background helper
/// of the account may work in another folder than `app_dir`, and it loses its program too. `true`:
/// see [`Look::earlier`].
/// The takeover reads that folder in the same way: from the arguments that the helper starts with,
/// and without a folder there from the environment that the service manager gives it.
pub fn check_upgrade(
    app_dir: &Path,
    env: &BTreeMap<String, String>,
    registrar: &dyn HelperRegistrar,
    vm: &dyn VmHost,
) -> Result<bool, Stop> {
    let earlier = before_a_start(app_dir, env, vm)?;
    // One read of the task on Windows: the setup waits only two minutes for the whole answer.
    let _step = Step::open();
    let not_known = |why| unknown(why, texts::keep_the_earlier_version());
    if registrar.registered_exe().map_err(not_known)?.is_none() {
        return Ok(earlier);
    }
    let other = folder_of_the_helper(registrar).map_err(not_known)?;
    Ok(before_a_start(&other, env, vm)? || earlier)
}

fn folder_of_the_helper(registrar: &dyn HelperRegistrar) -> Result<PathBuf, String> {
    let args = registrar
        .registered_args()?
        .ok_or("nobody can say with which arguments the background helper starts")?;
    // A folder among the arguments decides alone, so the environment is not asked then.
    let env = if args == helper_args(None) {
        registrar
            .registered_helper_env()?
            .ok_or("the environment of the background helper cannot be read")?
    } else {
        BTreeMap::new()
    };
    helper_folder_for(TargetOs::current(), &args, &env)
}

/// [`look`], and what the start tries before it copies old data. It also makes that copy when only
/// the helper of the earlier version is left to replace. The key is not asked for: that
/// can open a question of the system, and nobody may be there to answer it.
fn before_a_start(
    app_dir: &Path,
    env: &BTreeMap<String, String>,
    vm: &dyn VmHost,
) -> Result<bool, Stop> {
    let found = look(app_dir, env, vm)?;
    if found.earlier || found.unfinished || matches!(found.data, DataState::NeedsUpdate(_)) {
        preflight::check(&Preflight {
            app_dir,
            keychain: None,
            free: &available_disk_space,
            read_only: true,
        })?;
    }
    Ok(found.earlier)
}

/// The refusal as one text for a person who runs a setup.
pub fn message(stop: &Stop) -> String {
    before_a_setup(&stop.cause, &stop.next)
}

fn look_for(
    features: &[Feature],
    app_dir: &Path,
    env: &BTreeMap<String, String>,
    vm: &dyn VmHost,
) -> Result<Look, Stop> {
    flow::check_folder(app_dir)?;
    if let Some(stop) = flow::marker_stop(app_dir) {
        return Err(stop);
    }
    let record = read_takeover_record(app_dir)
        .map_err(|why| Stop::new("unsafe_folder", why, texts::data_folder_unreadable()))?;
    let recorded_id = record.as_ref().and_then(|rec| rec.client_id.as_deref());
    let (data, settings) = data_state_and_settings(app_dir, env, recorded_id)?;
    let unfinished = unfinished_takeover(app_dir)?;
    // Also in a folder that looks new: a list that cannot be read does not count as data.
    let list = load_native_registry(app_dir)
        .map_err(|why| unknown(why, texts::keep_the_earlier_version()))?
        .unwrap_or_default();
    let used = data != DataState::Fresh;
    // This version worked here before.
    let ours = record.as_ref().is_some_and(TakeoverRecord::is_ours);
    let mut found = Ok(Vec::new());
    if used {
        if !ours {
            known_mode(&settings.config)?;
        }
        let installation = Installation {
            config: (!ours).then_some(&settings.config),
            rows: read_rows(app_dir)?,
            vm,
        };
        for feature in features.iter().filter(|f| f.missing) {
            if (feature.used)(&installation)? {
                return Err(Stop::new(REASON, (feature.why)(), (feature.next)()));
            }
        }
        let rows = &installation.rows.without_docker;
        found = nodes(app_dir, env, TargetOs::current(), list.clone(), rows);
        if !ours {
            found = Ok(found?);
        }
    }
    Ok(Look {
        earlier: used && !ours,
        record,
        data,
        unfinished,
        nodes: found,
        list,
    })
}

pub(super) fn unknown(cause: String, next: String) -> Stop {
    Stop::new(REASON_UNKNOWN, cause, next)
}

/// Go `joined` and `serverCommandsState`: a follower takes commands unless the switch is off. A
/// pairing of 1.x that was not carried over yet has it off until the user turns it on.
fn takes_server_commands(config: &DesktopConfig) -> bool {
    config.mode == "follower"
        && !config.server_commands_off
        && (config.server_commands_chosen || !config.pairing_revision.is_empty())
}

/// A version that is not known here may take commands in a way of its own.
fn known_mode(config: &DesktopConfig) -> Result<(), Stop> {
    match config.mode.as_str() {
        "" | "lead" | "follower" => Ok(()),
        other => Err(unknown(
            format!("config.json has a mode that this version does not know ({other:?})"),
            texts::keep_the_earlier_version(),
        )),
    }
}

/// The state of the data was read before this, so what is wrong with the database was found.
fn read_rows(app_dir: &Path) -> Result<Rows, Stop> {
    let path = app_dir.join("data").join(DATABASE_NAME);
    if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.len() > 0) {
        return Ok(Rows::default());
    }
    with_database_in_place(&path, &|conn| {
        let read = conn.unchecked_transaction()?;
        Ok(Rows {
            secure_vm: any_row(&read, "securevm_placements")?,
            through_a_proxy: any_row(&read, "proxied_copies")? || any_row(&read, "routes")?,
            service_backup: any_service_backup(&read)?,
            unfinished_restore: any_row(&read, "restore_holds")?,
            without_docker: services_without_docker(&read)?,
        })
    })
    .map_err(|e| match e {
        ReadError::Scratch(why) => temp_folder_stop(&why),
        ReadError::Unsupported(why) | ReadError::Failed(why) => Stop::new(
            "database_unreadable",
            why,
            texts::database_is_damaged(&path),
        ),
    })
}

/// An older version does not have every table, and it never used what the table is for.
fn any_row(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    any_row_that(conn, table, "TRUE")
}

/// With `manual` the user only said that a backup exists. Every other kind is one that the earlier
/// version made or put back.
fn any_service_backup(conn: &Connection) -> rusqlite::Result<bool> {
    any_row_that(conn, "state_backups", "method IS NOT 'manual'")
}

fn services_without_docker(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    if !is_there(conn, "deployments")? {
        return Ok(Vec::new());
    }
    let mut rows = conn.prepare("SELECT slug FROM deployments WHERE runtime = 'native'")?;
    rows.query_map([], |r| r.get(0))?.collect()
}

fn is_there(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    let there = "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1";
    let there: Option<i64> = conn.query_row(there, [table], |r| r.get(0)).optional()?;
    Ok(there.is_some())
}

fn any_row_that(conn: &Connection, table: &str, holds: &str) -> rusqlite::Result<bool> {
    if !is_there(conn, table)? {
        return Ok(false);
    }
    let any = format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE {holds})");
    conn.query_row(&any, [], |r| r.get(0))
}

impl Installation<'_> {
    /// Installed counts too: the VM and its network guard need a version that manages them.
    fn secure_vm_is_here(&self) -> Result<bool, Stop> {
        let not_known = |why| unknown(why, texts::keep_the_earlier_version());
        if self.vm.other_system_vm().map_err(not_known)? {
            return Ok(true);
        }
        match old_vm::guard_state(self.vm) {
            GuardState::Present => Ok(true),
            GuardState::Unknown(why) => Err(not_known(why)),
            GuardState::Absent => {
                (self.vm.folder_exists(WINVM_PRODUCT_DATA_DIR)).map_err(not_known)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CONFIG_FILE;
    use crate::takeover::{
        RegistrationStatus, RewriteResult, TakeoverRecord, TakeoverState, write_takeover_record,
    };

    /// What the system says about a Secure VM.
    #[derive(Default)]
    struct Vm {
        folder: bool,
        elsewhere: Option<Result<bool, String>>,
        task: Option<String>,
    }

    impl VmHost for Vm {
        fn folder_exists(&self, _: &str) -> Result<bool, String> {
            match &self.task {
                Some(why) => Err(why.clone()),
                None => Ok(self.folder),
            }
        }
        fn task_exists(&self, _: &str) -> Result<bool, String> {
            self.task.clone().map_or(Ok(false), Err)
        }
        fn is_file(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn task_program(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn other_system_vm(&self) -> Result<bool, String> {
            self.elsewhere.clone().unwrap_or(Ok(false))
        }
    }

    struct Folder(tempfile::TempDir);

    impl Folder {
        fn new(config: &str, sql: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(CONFIG_FILE), config).unwrap();
            let data = dir.path().join("data");
            std::fs::create_dir(&data).unwrap();
            cashpilot_store_desktop::Store::open(&data)
                .unwrap()
                .close()
                .unwrap();
            let db = Connection::open(data.join(DATABASE_NAME)).unwrap();
            db.execute_batch(sql).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            self.0.path()
        }

        /// Every file with its bytes.
        fn all(&self) -> BTreeMap<PathBuf, Vec<u8>> {
            let (mut all, mut folders) = (BTreeMap::new(), vec![self.path().to_owned()]);
            while let Some(folder) = folders.pop() {
                for entry in std::fs::read_dir(folder).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        folders.push(path);
                    } else {
                        let bytes = std::fs::read(&path).unwrap();
                        all.insert(path, bytes);
                    }
                }
            }
            all
        }
    }

    const NO_ENV: BTreeMap<String, String> = BTreeMap::new();
    const LEAD: &str = r#"{"mode":"lead"}"#;
    const COMMANDS: &str = r#"{"mode":"follower","pairingRevision":"r1"}"#;

    fn table(name: &str, rows: usize) -> String {
        let insert = match name {
            "securevm_placements" => "(slug,state,install_id) VALUES ('NR','placed','i')",
            "proxied_copies" => "(slug,proxy_id,created_at) VALUES ('NR',1,'then')",
            "routes" => "(slug,proxy_id,created_at) VALUES ('NR',1,'then')",
            "restore_holds" => "(slug,started_at) VALUES ('NR','then')",
            "exported_backups" => "(slug,sha256,exported_at) VALUES ('x','NR','then')",
            other => panic!("{other}"),
        };
        let row = |n: usize| {
            format!(
                "INSERT INTO {name}{};",
                insert.replace("NR", &n.to_string())
            )
        };
        (0..rows).map(row).collect()
    }

    fn backups(kinds: &[&str]) -> String {
        let row = |(n, kind): (usize, &&str)| {
            format!("INSERT INTO state_backups(slug,method,confirmed_at) VALUES ('{n}',{kind},'');")
        };
        kinds.iter().enumerate().map(row).collect()
    }

    /// The click on "I have a backup" is no use of the backups of the earlier version.
    #[test]
    fn a_backup_counts_when_the_earlier_version_made_it_or_put_it_back() {
        let why = |kinds: &[&str]| {
            let folder = Folder::new(LEAD, &backups(kinds));
            why(&folder, &Vm::default())
        };
        let refused = Some((REASON, texts::has_service_backups()));
        assert_eq!(why(&[]), None);
        assert_eq!(why(&["'manual'", "'manual'"]), None);
        for kind in ["'export'", "'restore'", "'of a later version'", "''"] {
            assert_eq!(why(&["'manual'", kind]), refused, "{kind}");
        }
    }

    /// The list of a system where this version manages the Secure VM, or of one where it does not.
    fn features(manages_the_vm: bool) -> Vec<Feature> {
        let of = |f: &Feature| Feature {
            missing: match f.name {
                "secureVm" => !manages_the_vm,
                _ => f.missing,
            },
            ..*f
        };
        FEATURES.iter().map(of).collect()
    }

    /// [`super::check`] where this version cannot manage the VM, so that each system tests it.
    fn check(app_dir: &Path, vm: &dyn VmHost) -> Result<bool, Stop> {
        look_for(&features(false), app_dir, &NO_ENV, vm).map(|found| found.earlier)
    }

    /// Whatever a user of the Linux VM does, the next start works: also when the record of the
    /// takeover is lost or damaged, which makes the folder look like one of an earlier version.
    #[test]
    fn the_secure_vm_never_locks_out_where_this_version_manages_it() {
        let secure_vm = FEATURES.iter().find(|f| f.name == "secureVm").unwrap();
        assert_eq!(secure_vm.missing, !cfg!(target_os = "linux"));
        let managed = features(true);
        let starts = |folder: &Folder, vm: &Vm, what: &str| {
            let found = look_for(&managed, folder.path(), &NO_ENV, vm);
            assert!(found.is_ok(), "{what}: {:?}", found.err().map(|s| s.cause));
        };
        for vm in [
            Vm::default(),
            Vm {
                elsewhere: Some(Ok(true)),
                ..Vm::default()
            },
            Vm {
                elsewhere: Some(Err("no answer".to_owned())),
                ..Vm::default()
            },
        ] {
            for rows in [0, 1] {
                let folder = Folder::new(LEAD, &table("securevm_placements", rows));
                starts(&folder, &vm, "no record");
                let record = folder.path().join(crate::takeover::TAKEOVER_STATE_REL);
                std::fs::write(&record, "{").unwrap();
                starts(&folder, &vm, "a damaged record");
                for (state, ours) in [
                    (TakeoverState::Done, false),
                    (TakeoverState::Refused, true),
                    (TakeoverState::Refused, false),
                ] {
                    note(&folder, state, ours);
                    starts(&folder, &vm, "a record");
                }
            }
        }
        // Everything else that this version cannot do still keeps the earlier one.
        let folder = Folder::new(LEAD, &table("routes", 1));
        assert!(look_for(&managed, folder.path(), &NO_ENV, &Vm::default()).is_err());
    }

    fn why(folder: &Folder, vm: &Vm) -> Option<(&'static str, String)> {
        let before = folder.all();
        let stop = check(folder.path(), vm).err();
        assert_eq!(folder.all(), before, "something was written");
        stop.map(|stop| {
            // The user can end what is named, but not what nobody could read.
            let without_docker = stop.cause.starts_with(&texts::runs_without_docker());
            let next = match stop.reason {
                REASON if without_docker => texts::keep_the_earlier_version(),
                REASON => texts::keep_the_earlier_version_or_switch_off(),
                _ => stop.next.clone(),
            };
            assert!(!next.is_empty() && stop.next == next);
            // What is wrong with it stands behind that, in brackets.
            let cause = if without_docker {
                texts::runs_without_docker()
            } else {
                stop.cause
            };
            (stop.reason, cause)
        })
    }

    /// Each feature refuses, and nothing in the folder changes. Everyone else goes on.
    #[test]
    fn what_this_version_cannot_do_keeps_the_earlier_one() {
        let none = Vm::default();
        let missing = |text: fn() -> String| Some((REASON, text()));
        let uses = |config: &str, sql: &str| why(&Folder::new(config, sql), &none);
        for (sql, text) in [
            (
                "securevm_placements",
                texts::uses_the_secure_vm as fn() -> String,
            ),
            ("proxied_copies", texts::uses_proxied_copies),
            ("routes", texts::uses_proxied_copies),
            ("restore_holds", texts::has_an_unfinished_restore),
        ] {
            assert_eq!(uses(LEAD, &table(sql, 1)), missing(text), "{sql}");
            assert_eq!(uses(LEAD, &table(sql, 0)), None, "{sql} is empty");
        }
        assert_eq!(uses(COMMANDS, ""), missing(texts::takes_server_commands));
        for free in [
            LEAD,
            r#"{"mode":"follower","pairingRevision":"r1","serverCommandsOff":true,"serverCommandsChosen":true}"#,
            // A pairing of 1.x: the switch is off until the user turns it on.
            r#"{"mode":"follower"}"#,
            // Everyone has these.
            r#"{"mode":"lead","activityEnabled":true}"#,
        ] {
            assert_eq!(uses(free, &table("exported_backups", 3)), None, "{free}");
        }
    }

    fn native(folder: &Folder, list: &str) {
        let _ = std::fs::create_dir(folder.path().join("native"));
        std::fs::write(folder.path().join("native/state.json"), list).unwrap();
    }

    /// The list and the database can each lack what the other has.
    #[test]
    fn a_service_without_docker_counts_from_the_list_and_from_the_database() {
        let none = Vm::default();
        let refused = Some((REASON, texts::runs_without_docker()));
        let row = |runtime: &str| {
            let columns = "slug,container_id,name,image,status,runtime,created_at,updated_at";
            let row = format!("'x{runtime}','','x','i','running','{runtime}','then','then'");
            format!("INSERT INTO deployments({columns}) VALUES ({row});")
        };
        let folder = Folder::new(LEAD, &(row("docker") + &row("")));
        assert_eq!(why(&folder, &none), None);
        for (list, answer) in [
            ("{}", None),
            (r#"{"entries":{}}"#, None),
            (r#"{"entries":null}"#, None),
            (
                r#"{"entries":{"x":{"desired":"running","pid":4}}}"#,
                refused.clone(),
            ),
            (
                r#"{"entries":{"x":{"desired":"stopped","pid":0}}}"#,
                refused.clone(),
            ),
            (r#"{"entries":{"x":{}}}"#, refused.clone()),
        ] {
            native(&folder, list);
            assert_eq!(why(&folder, &none), answer, "{list}");
        }
        assert_eq!(why(&Folder::new(LEAD, &row("native")), &none), refused);
        // This version has such services too, and looks after them by the same list.
        for sql in ["", &row("native")] {
            let folder = Folder::new(LEAD, sql);
            if sql.is_empty() {
                native(&folder, r#"{"entries":{"x":{}}}"#);
            }
            note(&folder, TakeoverState::Done, true);
            assert_eq!(why(&folder, &none), None, "{sql}");
        }
    }

    /// The list can hold the login of a service, so no text repeats a part of it.
    #[test]
    fn a_list_that_cannot_be_read_refuses_and_is_not_repeated() {
        let secret = format!("fixture-{}", 7);
        for list in [
            "{".to_owned(),
            "null".to_owned(),
            String::new(),
            format!(r#"{{"entries":{{"x":{{"pid":"{secret}"}}}}}}"#),
            format!(r#"{{"entries":{{}},"{secret}":1}}"#),
        ] {
            let folder = Folder::new(LEAD, "");
            native(&folder, &list);
            let (reason, cause) = why(&folder, &Vm::default()).expect(&list);
            assert_eq!(reason, REASON_UNKNOWN, "{list}");
            assert!(
                cause.contains("state.json") && !cause.contains(&secret),
                "{cause}"
            );
        }
    }

    /// Only 2.x takes over the data of 1.x, so 1.x must not lose its program.
    #[test]
    fn the_data_of_desktop_1x_keep_their_program() {
        let none = Vm::default();
        let key = |why: Option<(&'static str, String)>| why.map(|(reason, _)| reason);
        let fleet = format!(r#"{{"mode":"lead","fleetApiKey":"fixture-{}"}}"#, 7);
        let paired = r#"{"mode":"follower","upstreamUrl":"https://example.invalid"}"#;
        for config in [&fleet, paired, r#"{"firstRunComplete":true}"#] {
            let folder = Folder::new(config, "");
            assert_eq!(key(why(&folder, &none)), Some("desktop_1x"), "{config}");
        }
        // Its database, with no settings at all.
        for name in ["desktop.db", "data/desktop.db"] {
            let folder = tempfile::tempdir().unwrap();
            std::fs::create_dir(folder.path().join("data")).unwrap();
            std::fs::write(folder.path().join(name), "x").unwrap();
            let stop = check(folder.path(), &none).unwrap_err();
            assert_eq!(stop.reason, "desktop_1x", "{name}");
            assert_eq!(stop.next, texts::folder_of_desktop_1x());
        }
    }

    /// The VM is there although no service is in it.
    #[test]
    fn an_installed_secure_vm_counts_on_every_system() {
        let folder = Folder::new(LEAD, "");
        let there = Some((REASON, texts::uses_the_secure_vm()));
        for vm in [
            Vm {
                folder: true,
                ..Vm::default()
            },
            Vm {
                elsewhere: Some(Ok(true)),
                ..Vm::default()
            },
        ] {
            assert_eq!(why(&folder, &vm), there);
        }
    }

    /// Unknown is never "no".
    #[test]
    fn an_answer_that_cannot_be_read_refuses() {
        let none = Vm::default();
        let folder = Folder::new(LEAD, "");
        let unknown = |vm: &Vm| why(&folder, vm).unwrap();
        let no_answer = || "no answer".to_owned();
        for vm in [
            Vm {
                elsewhere: Some(Err(no_answer())),
                ..Vm::default()
            },
            Vm {
                task: Some(no_answer()),
                ..Vm::default()
            },
        ] {
            assert_eq!(unknown(&vm), (REASON_UNKNOWN, no_answer()));
        }
        // A later version may have one more way to take commands.
        for mode in ["leader", "Follower", " "] {
            let folder = Folder::new(&format!(r#"{{"mode":"{mode}"}}"#), "");
            assert_eq!(why(&folder, &none).unwrap().0, REASON_UNKNOWN, "{mode}");
        }
    }

    /// Nothing of an earlier version is there, so nothing can be lost.
    #[test]
    fn a_new_folder_is_free() {
        let vm = Vm {
            folder: true,
            ..Vm::default()
        };
        let new = tempfile::tempdir().unwrap();
        assert!(!check(new.path(), &vm).unwrap());
        assert!(!check(&new.path().join("none"), &vm).unwrap());
        assert_eq!(std::fs::read_dir(new.path()).unwrap().count(), 0);
        assert!(check(Folder::new(LEAD, "").path(), &Vm::default()).unwrap());
    }

    fn note(folder: &Folder, state: TakeoverState, ours: bool) {
        let record = TakeoverRecord {
            state,
            reason: "ok".to_owned(),
            detail: String::new(),
            at: String::new(),
            at_ms: None,
            registration: RegistrationStatus::Unchanged,
            client_id: None,
            daemon_waits: false,
            undecryptable_rows: 0,
            ours,
            news: false,
        };
        write_takeover_record(folder.path(), &record).unwrap();
    }

    /// Who only uses this version is never locked out: not by a server that they joined with it,
    /// not by a Secure VM of somebody else, not after a start that was refused.
    #[test]
    fn a_folder_of_this_version_stays_free() {
        let vm = Vm {
            folder: true,
            ..Vm::default()
        };
        let empty: String = TABLES.iter().map(|name| table(name, 0)).collect();
        let empty = empty + &backups(&["'manual'"]);
        let folder = Folder::new(COMMANDS, &empty);
        note(&folder, TakeoverState::Refused, false);
        assert!(check(folder.path(), &vm).is_err(), "it never took over");
        for (state, ours) in [(TakeoverState::Done, false), (TakeoverState::Refused, true)] {
            note(&folder, state, ours);
            assert!(!check(folder.path(), &vm).unwrap());
            let other = Folder::new(r#"{"mode":"of a later version"}"#, "");
            note(&other, state, ours);
            assert!(!check(other.path(), &vm).unwrap());
        }
    }

    const TABLES: [&str; 4] = [
        "securevm_placements",
        "proxied_copies",
        "routes",
        "restore_holds",
    ];

    /// The user went back to the earlier version, used it, and came back.
    #[test]
    fn what_was_begun_in_the_earlier_version_later_counts_too() {
        let with_row = |name: &&str| ((*name).to_owned(), table(name, 1));
        let mut later: Vec<_> = TABLES.iter().map(with_row).collect();
        later.push(("state_backups".to_owned(), backups(&["'export'"])));
        for (name, sql) in later {
            let folder = Folder::new(LEAD, &sql);
            note(&folder, TakeoverState::Done, false);
            let (reason, _) = why(&folder, &Vm::default()).expect(&name);
            assert_eq!(reason, REASON, "{name}");
        }
    }

    /// The registration of the background helper, as a setup finds it.
    struct Registered {
        args: Result<Option<Vec<String>>, String>,
        env: Result<Option<BTreeMap<String, String>>, String>,
    }

    impl Registered {
        /// It starts with this folder among its arguments, and with this one in its environment.
        fn new(named: Option<&Folder>, in_env: Option<&Folder>) -> Self {
            let text = |folder: &Folder| folder.path().to_str().unwrap().to_owned();
            let var = |folder| (crate::paths::DATA_DIR_ENV.to_owned(), text(folder));
            Self {
                args: Ok(Some(helper_args(named.map(Folder::path)))),
                env: Ok(Some(in_env.map(var).into_iter().collect())),
            }
        }

        fn none() -> Self {
            Self {
                args: Ok(None),
                env: Ok(None),
            }
        }
    }

    impl HelperRegistrar for Registered {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            let none = matches!((&self.args, &self.env), (Ok(None), Ok(None)));
            Ok((!none).then(|| "/old/program".to_owned()))
        }
        fn registered_args(&self) -> Result<Option<Vec<String>>, String> {
            self.args.clone()
        }
        fn registered_helper_env(&self) -> Result<Option<BTreeMap<String, String>>, String> {
            self.env.clone()
        }
        fn rewrite_in_place(
            &self,
            _: &str,
            _: &[String],
            _: bool,
        ) -> Result<RewriteResult, String> {
            unreachable!("a setup only asks")
        }
    }

    /// What a setup hears that works in `folder`: the data of an earlier version, or a refusal.
    fn ask(folder: &Path, registered: &Registered) -> Result<bool, &'static str> {
        check_upgrade(folder, &NO_ENV, registered, &Vm::default()).map_err(|stop| stop.reason)
    }

    /// The helper loses its program too, so its folder is asked as well as the usual one.
    #[test]
    fn a_setup_also_asks_the_folder_of_the_helper() {
        let (free, used) = (Folder::new(LEAD, ""), Folder::new(COMMANDS, ""));
        let new = tempfile::tempdir().unwrap();
        assert_eq!(ask(new.path(), &Registered::none()), Ok(false));
        assert_eq!(ask(free.path(), &Registered::none()), Ok(true));
        assert_eq!(ask(used.path(), &Registered::none()), Err(REASON));
        for (named, in_env, answer) in [
            (Some(&free), None, Ok(true)),
            (Some(&used), None, Err(REASON)),
            (None, Some(&free), Ok(true)),
            (None, Some(&used), Err(REASON)),
            // The argument decides, as in the helper itself.
            (Some(&free), Some(&used), Ok(true)),
            (Some(&used), Some(&free), Err(REASON)),
        ] {
            let registered = Registered::new(named, in_env);
            assert_eq!(ask(new.path(), &registered), answer);
            assert_eq!(ask(free.path(), &registered), answer);
        }
    }

    /// A helper is registered, and nobody can say where it works.
    #[test]
    fn a_setup_refuses_when_the_folder_of_the_helper_is_not_known() {
        let free = Folder::new(LEAD, "");
        let denied = || "denied".to_owned();
        let of =
            |folder: &str| BTreeMap::from([("CASHPILOT_DESKTOP_DATA_DIR".into(), folder.into())]);
        let bare = |env| Registered {
            env,
            ..Registered::new(None, None)
        };
        let starts_with = |args| Registered {
            args,
            ..Registered::new(None, Some(&free))
        };
        for (what, registered) in [
            ("no answer about the environment", bare(Err(denied()))),
            ("no word about the environment", bare(Ok(None))),
            (
                "nothing in the environment",
                bare(Ok(Some(BTreeMap::new()))),
            ),
            ("a relative folder", bare(Ok(Some(of("data"))))),
            ("a blank folder", bare(Ok(Some(of(" "))))),
            ("no answer about the arguments", starts_with(Err(denied()))),
            ("no word about the arguments", starts_with(Ok(None))),
            ("no arguments", starts_with(Ok(Some(Vec::new())))),
            (
                "other arguments",
                starts_with(Ok(Some(vec!["--window".into()]))),
            ),
        ] {
            assert_eq!(ask(free.path(), &registered), Err(REASON_UNKNOWN), "{what}");
        }
    }

    /// A feature that is ready is switched off in one place.
    #[test]
    fn a_row_that_is_off_is_not_asked() {
        let folder = Folder::new(LEAD, &table("proxied_copies", 1));
        let ready: Vec<Feature> = FEATURES
            .iter()
            .map(|f| Feature {
                missing: f.name != "route",
                ..*f
            })
            .collect();
        look_for(&ready, folder.path(), &NO_ENV, &Vm::default()).unwrap();
        assert!(check(folder.path(), &Vm::default()).is_err());
    }
}
