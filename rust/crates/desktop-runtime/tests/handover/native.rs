//! A Mysterium node that the earlier version runs without Docker. The list is one that the
//! program of version 2.3 wrote, with another place for the folder.

use super::*;
use cashpilot_desktop_runtime::handover::native_node::may_start;
use cashpilot_desktop_runtime::takeover::TakeoverRecord;

const LIST: &str = include_str!("../support/mysterium_of_2x.json");
const NODE: u32 = 60;
const PROGRAM: &str = if cfg!(windows) { "myst.exe" } else { "myst" };
const KEYSTORE: &str = ".mysterium/keystore";
const ADDRESS: &str = "00112233445566778899aabbccddeeff00112233";
const KEY_FILE: &str =
    "UTC--2025-01-02T03-04-05.000000006Z--00112233445566778899aabbccddeeff00112233";

fn key_of(address: &str) -> String {
    format!(
        r#"{{"address":"{address}","crypto":{{"ciphertext":"{}"}},"version":3}}"#,
        "f".repeat(8)
    )
}

fn remember(address: &str) -> String {
    format!(r#"{{"identity":{{"address":"0x{address}"}}}}"#)
}

fn program(app: &Path) -> PathBuf {
    app.join("native").join("mysterium").join(PROGRAM)
}

fn json_text(text: &str) -> String {
    let quoted = serde_json::to_string(text).unwrap();
    quoted[1..quoted.len() - 1].to_owned()
}

/// The list as the earlier version writes it. It keeps the entry of a service that was stopped.
fn list_of(app: &Path, pid: u32) -> String {
    let desired = if pid == 0 { "stopped" } else { "running" };
    LIST.replace(
        "@APP@/native/mysterium/myst",
        &json_text(&program(app).display().to_string()),
    )
    .replace("@PID@", &pid.to_string())
    .replace(
        r#""desired": "running""#,
        &format!(r#""desired": "{desired}""#),
    )
}

fn node_process(app: &Path, home: &Path) -> ProcIdentity {
    ProcIdentity {
        exe_path: program(app).display().to_string(),
        role: ObservedProcessRole::Unknown,
        env_vars: home_env(home),
        ..helper_process(None)
    }
}

fn home_env(home: &Path) -> Env {
    let home = home.display().to_string();
    ["HOME", "USERPROFILE"]
        .map(|name| (name.to_owned(), home.clone()))
        .into()
}

/// Give the earlier version of `world` such a node, with an identity in a home folder.
pub fn with_node(world: &World, runs: bool) {
    // The program has another name there, and the takeover looks for it by that name.
    if cfg!(windows) {
        world.set(|is| is.os = Some(TargetOs::Windows));
    }
    let home = tempfile::tempdir().unwrap();
    let keys = home.path().join(KEYSTORE);
    fs::create_dir_all(&keys).unwrap();
    fs::write(keys.join(KEY_FILE), key_of(ADDRESS)).unwrap();
    fs::write(keys.join("remember.json"), remember(ADDRESS)).unwrap();
    // The node passes over these, and Finder writes one that is no text.
    for no_text in [".DS_Store", "Archive.zip"] {
        fs::write(keys.join(no_text), [0xff, 0xfe]).unwrap();
    }
    fs::create_dir(keys.join("old")).unwrap();
    let path = home.path().to_owned();
    world.env.set(home_env(&path)).unwrap();
    world.home.set(home).unwrap();

    let list: serde_json::Value = serde_json::from_str(&list_of(&world.app, NODE)).unwrap();
    let sum = list["entries"]["mysterium"]["sha256"].as_str().unwrap();
    put(world, &format!("native/mysterium/{PROGRAM}"), "a program");
    put(world, "native/mysterium/.verified-sha256", sum);
    put(
        world,
        NATIVE,
        &list_of(&world.app, if runs { NODE } else { 0 }),
    );
    let columns = "slug,container_id,name,image,status,runtime,created_at,updated_at";
    let row = "'mysterium','','MystNodes','','running','native','then','then'";
    sql(
        world,
        &format!("INSERT INTO deployments({columns}) VALUES ({row})"),
    );
    if runs {
        world.set(|is| is.processes.insert(NODE, node_process(&world.app, &path)));
    }
}

fn node_world(runs: bool) -> (tempfile::TempDir, Arc<World>) {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    with_node(&world, runs);
    (tmp, world)
}

fn home(world: &World) -> &Path {
    world.home.get().unwrap().path()
}

fn nodes_that_run(world: &World) -> usize {
    world.get(|is| {
        let runs = |id: &&ProcIdentity| id.exe_path.ends_with(PROGRAM);
        is.processes.values().filter(runs).count()
    })
}

/// This version notes with each process that it started it.
fn started_by_this_version(world: &World) {
    let list = fs::read_to_string(world.app.join(NATIVE)).unwrap();
    if list.contains(r#""mysterium""#) {
        change_entry(world, |e| e["ownGroup"] = true.into());
    }
}

/// A finished takeover, and then the earlier version starts its node in the same folder again. It
/// has no background earning, so nothing but the node tells of it.
fn only_the_node_is_back() -> (tempfile::TempDir, Arc<World>) {
    let (tmp, world) = node_world(true);
    world.done();
    world.set(|is| {
        is.registration = None;
        is.events.clear();
        let running = node_process(&world.app, home(&world));
        is.processes.insert(NODE, running);
    });
    (tmp, world)
}

fn identity(world: &World) -> BTreeMap<String, Vec<u8>> {
    picture(&home(world).join(KEYSTORE), &|rel| {
        [".DS_Store", "Archive.zip", "old"].contains(&rel)
    })
}

/// The copies of the identity in `backups/`.
fn kept(app: &Path) -> Vec<BTreeMap<String, Vec<u8>>> {
    let ours = |dir: &PathBuf| {
        let name = dir.file_name().unwrap().to_string_lossy();
        name.starts_with("identity-mysterium-")
    };
    let dirs = copy_folders(app).into_iter().filter(ours);
    dirs.map(|dir| picture(&dir, &|_| false)).collect()
}

/// The takeover ends the node once, after the copy of its identity, and starts none. What the user
/// wanted stays in the list, and this version may start by it only now.
#[test]
fn a_node_is_ended_once_and_keeps_its_list_and_its_identity() {
    for runs in [true, false] {
        let (_tmp, world) = node_world(runs);
        let (list, keys) = (fs::read(world.app.join(NATIVE)).unwrap(), identity(&world));
        assert!(may_start(&world.app).is_err(), "before the takeover");
        let steps = world.check().planned_steps.join("\n");
        assert!(steps.contains("identity of mysterium"), "{steps}");

        let kept_before_the_first_stop: Rc<RefCell<Option<bool>>> = Rc::default();
        let (note, at, wanted) = (
            kept_before_the_first_stop.clone(),
            world.clone(),
            keys.clone(),
        );
        let out = hooked(
            move |point| {
                if point.starts_with("fenced") {
                    *note.borrow_mut() = Some(kept(&at.app) == [wanted.clone()]);
                    assert_eq!(nodes_that_run(&at), usize::from(runs));
                }
                Ok(())
            },
            || world.done(),
        );
        assert_eq!(kept_before_the_first_stop.take(), Some(true));
        assert!(out.migrated);
        assert_eq!(nodes_that_run(&world), 0);
        let stops = world.events().iter().filter(|e| e.ends_with(" 60")).count();
        assert_eq!(stops, usize::from(runs), "{:?}", world.events());
        assert_eq!(fs::read(world.app.join(NATIVE)).unwrap(), list);
        assert_eq!(
            (identity(&world), kept(&world.app)),
            (keys.clone(), vec![keys])
        );
        assert_eq!(may_start(&world.app), Ok(()));
        assert_taken_over(&world, "a node");
    }
}

/// Nothing else of the earlier version is left: no helper, and data that is up to date. The node
/// is a reason to take over all the same.
#[test]
fn a_node_alone_is_taken_over_too() {
    let (tmp, world) = current_folder(false);
    fs::remove_file(tmp.path().join(RECORD)).unwrap();
    with_node(&world, true);
    assert!(world.done().migrated);
    assert_eq!((nodes_that_run(&world), kept(tmp.path()).len()), (0, 1));
}

/// This version writes the same list and looks after its node itself. No later start ends it, and
/// nothing about it refuses.
#[test]
fn a_node_of_this_version_is_left_alone() {
    let (_tmp, world) = node_world(true);
    world.done();
    let running = node_process(&world.app, home(&world));
    world.set(|is| is.processes.insert(NODE, running));
    started_by_this_version(&world);
    assert!(!world.done().migrated);
    assert_eq!(nodes_that_run(&world), 1);
    for (name, make) in DOUBTS_IN_THE_FILES.iter().chain(DOUBTS_IN_THE_PROCESSES) {
        let (_tmp, world) = node_world(true);
        world.done();
        let running = node_process(&world.app, home(&world));
        world.set(|is| is.processes.insert(NODE, running));
        make(&world);
        if *name == NO_ENTRY {
            continue;
        }
        // The note of a start says it too, before the start is confirmed.
        if *name != NOT_CONFIRMED {
            started_by_this_version(&world);
        }
        assert!(!world.done().migrated, "{name}");
        assert_eq!(may_start(&world.app), Ok(()), "{name}");
    }
}

/// The user went back to the earlier version and then opens this one again. The node can be one
/// that the earlier version started, so it is taken over like the first time.
#[test]
fn a_node_of_an_earlier_version_that_came_back_is_taken_over_again() {
    let back = || {
        let (tmp, world) = node_world(true);
        world.done();
        let running = node_process(&world.app, home(&world));
        world.set(|is| is.processes.insert(NODE, running));
        world.set(|is| is.registration = old_computer().registration);
        world.set(supervise);
        (tmp, world)
    };
    let (_tmp, world) = back();
    fs::write(key(&world, "UTC--2"), key_of(&"cd".repeat(20))).unwrap();
    assert!(world.done().migrated);
    assert_eq!((nodes_that_run(&world), kept(&world.app).len()), (0, 2));
    assert_eq!(may_start(&world.app), Ok(()));

    // Also when it has written nothing yet: it looks after the node of the list from now on.
    let (_tmp, world) = back();
    started_by_this_version(&world);
    assert!(world.done().migrated);
    assert_eq!(nodes_that_run(&world), 0);

    for (name, make) in DOUBTS_IN_THE_FILES.iter().chain(DOUBTS_IN_THE_PROCESSES) {
        let (_tmp, world) = back();
        make(&world);
        let processes = world.get(|is| is.processes.clone());
        world.refused();
        assert_eq!(world.get(|is| is.processes.clone()), processes, "{name}");
        assert!(may_start(&world.app).is_err(), "{name}");
    }
}

/// The same without background earning: only the list and the node itself say that the earlier
/// version was there. Nothing starts a second node while it runs, not even in this process.
#[test]
fn a_node_that_came_back_alone_is_taken_over_again() {
    let (_tmp, world) = only_the_node_is_back();
    fs::write(key(&world, "UTC--2"), key_of(&"cd".repeat(20))).unwrap();
    let steps = world.check().planned_steps.join("\n");
    assert!(steps.contains("stop mysterium"), "{steps}");
    let (at, points) = (world.clone(), Rc::new(Cell::new(0)));
    let seen = points.clone();
    let out = hooked(
        move |point| {
            seen.set(seen.get() + 1);
            assert!(may_start(&at.app).is_err(), "{point}");
            Ok(())
        },
        || world.done(),
    );
    assert!(points.get() > 10);
    assert!(out.migrated);
    assert_eq!((nodes_that_run(&world), kept(&world.app).len()), (0, 2));
    assert_eq!(may_start(&world.app), Ok(()));
    assert!(!world.done().migrated, "once is enough");

    // The earlier version drops what this one notes for a start that is not confirmed.
    let doubts = DOUBTS_IN_THE_FILES.iter().chain(DOUBTS_IN_THE_PROCESSES);
    for (name, make) in doubts.filter(|(name, _)| *name != NOT_CONFIRMED) {
        let (_tmp, world) = only_the_node_is_back();
        make(&world);
        let processes = world.get(|is| is.processes.clone());
        assert_eq!(world.check().exit_code, 1, "{name}");
        world.refused();
        assert_eq!(world.get(|is| is.processes.clone()), processes, "{name}");
        assert!(may_start(&world.app).is_err(), "{name}");
        // The next process has only the record to go by.
        let record = read_takeover_record(&world.app).unwrap().unwrap();
        assert_eq!((record.state, record.ours), (TakeoverState::Refused, true));
    }
}

/// The earlier version has started the node and stopped it again, or its process is gone. The
/// identity can be another one since then, so it gets a copy. Nothing about it locks the user out.
#[test]
fn an_identity_of_the_earlier_version_gets_a_copy_also_when_the_node_is_stopped() {
    for pid in [0, NODE] {
        let back = || {
            let (tmp, world) = only_the_node_is_back();
            world.set(|is| is.processes.remove(&NODE));
            put(&world, NATIVE, &list_of(&world.app, pid));
            (tmp, world)
        };
        let (_tmp, world) = back();
        let first = identity(&world);
        fs::write(key(&world, "UTC--2"), key_of(&"cd".repeat(20))).unwrap();
        let steps = world.check().planned_steps.join("\n");
        assert!(steps.contains("identity of mysterium"), "{steps}");
        for _ in 0..2 {
            assert!(!world.done().migrated);
            let copies = kept(&world.app);
            assert_eq!(copies.len(), 2, "{pid}");
            assert!(copies.contains(&first) && copies.contains(&identity(&world)));
            assert_eq!(may_start(&world.app), Ok(()));
        }
        for (name, make) in DOUBTS_IN_THE_FILES {
            let (_tmp, world) = back();
            make(&world);
            world.done();
            assert_eq!(may_start(&world.app), Ok(()), "{name}");
        }

        // A copy that was not written is no copy.
        let (_tmp, world) = back();
        fs::write(key(&world, "UTC--2"), key_of(&"cd".repeat(20))).unwrap();
        let full = |point: &str| match point.starts_with("publish identity-") {
            true => Err(Error::new(ErrorKind::StorageFull, "disk full")),
            false => Ok(()),
        };
        hooked(full, || world.refused());
        assert!(may_start(&world.app).is_err());
        world.done();
        assert_eq!(kept(&world.app).len(), 2);
    }
}

/// The earlier version removed its service while the node did not end. Nothing says what runs
/// there, so no second one starts beside it, and a new start of the computer ends it.
#[test]
fn a_node_that_is_in_no_list_keeps_the_folder_closed() {
    let no_entry = |w: &World| put(w, NATIVE, r#"{"entries":{}}"#);
    let no_list = |w: &World| fs::remove_file(w.app.join(NATIVE)).unwrap();
    let removed: [&dyn Fn(&World); 2] = [&no_entry, &no_list];
    for remove in removed {
        for (taken_over, only_a_name) in
            [(true, false), (true, true), (false, false), (false, true)]
        {
            let (_tmp, world) = match taken_over {
                true => only_the_node_is_back(),
                false => node_world(true),
            };
            sql(&world, "DELETE FROM deployments");
            remove(&world);
            if only_a_name {
                change_process(&world, |id| id.exe_path = PROGRAM.to_owned());
                world.set(|is| is.unreadable = Some(NODE));
            }
            assert_eq!(world.check().exit_code, 1);
            let out = world.refused();
            assert_eq!(out.reason, "feature_unknown", "{}", out.detail);
            let steps = texts::restart_this_computer();
            assert!(out.detail.contains(&steps), "{}", out.detail);
            assert_eq!(
                world.events().iter().filter(|e| e.ends_with(" 60")).count(),
                0
            );
            assert!(may_start(&world.app).is_err());
            world.set(|is| is.processes.remove(&NODE));
            world.done();
            assert_eq!(may_start(&world.app), Ok(()));
        }
    }
}

/// A folder of this version that is refused says so to everybody who asks later, and the next
/// start after the repair opens it again with all that its record knew.
#[test]
fn a_refused_folder_starts_no_service_until_it_is_repaired() {
    let (_tmp, world) = node_world(false);
    world.done();
    let before = TakeoverRecord {
        news: true,
        undecryptable_rows: 3,
        ..read_takeover_record(&world.app).unwrap().unwrap()
    };
    assert!(before.client_id.is_some());
    put(&world, RECORD, &serde_json::to_string(&before).unwrap());
    let list = fs::read_to_string(world.app.join(NATIVE)).unwrap();
    for _ in 0..2 {
        put(&world, NATIVE, "{");
        for role in [CallerRole::Window, CallerRole::Daemon] {
            let out = world.with(role, |ctx| run(ctx).unwrap());
            assert_eq!(out.state, TakeoverState::Refused);
            assert!(out.detail.contains("native/state.json"), "{}", out.detail);
            assert!(may_start(&world.app).is_err());
            let rec = read_takeover_record(&world.app).unwrap().unwrap();
            assert_eq!((rec.state, rec.ours), (TakeoverState::Refused, true));
            assert_eq!(rec.detail, out.detail);
            assert_eq!(
                (rec.client_id, rec.news, rec.undecryptable_rows),
                (before.client_id.clone(), true, 3)
            );
        }
        put(&world, NATIVE, &list);
        assert!(!world.done().migrated);
        assert_eq!(may_start(&world.app), Ok(()));
        let rec = read_takeover_record(&world.app).unwrap().unwrap();
        assert_eq!(
            (rec.client_id, rec.news, rec.undecryptable_rows),
            (before.client_id.clone(), true, 3)
        );
    }
}

/// The folder belongs to a removal that did not finish, so nothing is written there. The process
/// that was refused starts nothing all the same.
#[test]
fn a_folder_that_is_being_removed_is_left_as_it_is_and_starts_nothing() {
    let (_tmp, world) = node_world(false);
    world.done();
    put(
        &world,
        cashpilot_desktop_runtime::paths::ERASE_MARKER_FILE,
        "",
    );
    let before = picture(&world.app, &|_| false);
    assert_eq!(world.refused().reason, "uninstall_in_progress");
    assert_eq!(picture(&world.app, &|_| false), before);
    assert!(may_start(&world.app).is_err());
}

/// The refusal cannot be noted: the record still says that all is well. The process that was
/// refused knows better.
#[test]
fn a_refusal_that_cannot_be_noted_counts_all_the_same() {
    let (_tmp, world) = node_world(false);
    world.done();
    let list = fs::read_to_string(world.app.join(NATIVE)).unwrap();
    put(&world, NATIVE, "{");
    let full = |point: &str| match point == "write takeover.json" {
        true => Err(Error::new(ErrorKind::StorageFull, "disk full")),
        false => Ok(()),
    };
    hooked(full, || world.refused());
    let state = || read_takeover_record(&world.app).unwrap().unwrap().state;
    assert_eq!(state(), TakeoverState::Done);
    assert!(may_start(&world.app).is_err());
    put(&world, NATIVE, &list);
    world.done();
    assert_eq!(may_start(&world.app), Ok(()));
}

/// The clock is set while the node ends. The system then names another start time, and the stop
/// leaves the node alone. The mark says that it is still the same one.
#[test]
fn a_node_ends_also_when_the_clock_is_set() {
    for times in [1, 2] {
        let (_tmp, world) = node_world(true);
        let at = world.clone();
        hooked(
            move |point| {
                if point.starts_with("end ") {
                    at.set(|is| {
                        is.marks.insert(NODE, 1);
                        is.clock_changes = times;
                    });
                }
                Ok(())
            },
            || world.done(),
        );
        let stops = |e: &String| e.ends_with(" 60");
        assert_eq!(world.events().iter().filter(|e| stops(e)).count(), 1);
        assert_eq!(nodes_that_run(&world), 0);
        assert_eq!(may_start(&world.app), Ok(()));
    }
}

/// The node has ended by itself, and its number has gone to another program, or to a new node. That
/// one never gets the signal.
#[test]
fn what_got_the_number_of_the_node_is_never_ended() {
    for is_a_node in [false, true] {
        let (_tmp, world) = node_world(true);
        let at = world.clone();
        let out = hooked(
            move |point| {
                if point.starts_with("end ") {
                    let mut other = node_process(&at.app, home(&at));
                    other.start_time_ms += 1;
                    if !is_a_node {
                        other.exe_path = "/usr/bin/other".to_owned();
                    }
                    at.set(|is| {
                        is.marks.insert(NODE, 1);
                        is.takes_the_number = Some(other);
                    });
                }
                Ok(())
            },
            || world.start(),
        );
        let signals = world.events();
        assert!(!signals.iter().any(|e| e.ends_with(" 60")), "{signals:?}");
        assert!(world.get(|is| is.processes.contains_key(&NODE)));
        let done = out.state == TakeoverState::Done;
        assert_eq!(
            (done, may_start(&world.app).is_ok()),
            (!is_a_node, !is_a_node)
        );
    }
}

/// Windows does not show the home folder of another program, only who runs it. When it does not
/// say that either, nobody knows which identity the node uses.
#[test]
fn a_node_of_an_unknown_owner_is_not_touched_on_windows() {
    for unknown in [true, false] {
        let (tmp, world) = current_folder(false);
        fs::remove_file(tmp.path().join(RECORD)).unwrap();
        with_node(&world, true);
        change_process(&world, |id| id.env_known = false);
        world.set(|is| {
            is.os = Some(TargetOs::Windows);
            is.owners_unknown = unknown;
        });
        let out = world.start();
        let expected = match unknown {
            true => (TakeoverState::Refused, 1),
            false => (TakeoverState::Done, 0),
        };
        assert_eq!(
            (out.state, nodes_that_run(&world)),
            expected,
            "{}",
            out.detail
        );
        assert_eq!(may_start(&world.app).is_err(), unknown);
    }
}

/// While the node ends, the user opens the earlier version, or something starts the node again.
#[test]
fn what_starts_while_the_node_ends_keeps_the_takeover_open() {
    for opens_the_window in [true, false] {
        let (_tmp, world) = node_world(true);
        let at = world.clone();
        let out = hooked(
            move |point| {
                if point.starts_with("end ") {
                    let new = if opens_the_window {
                        ProcIdentity {
                            role: ObservedProcessRole::Window,
                            ..helper_process(None)
                        }
                    } else {
                        node_process(&at.app, home(&at))
                    };
                    at.set(|is| is.processes.insert(77, new));
                }
                Ok(())
            },
            || world.refused(),
        );
        assert!(!out.detail.is_empty());
        assert!(may_start(&world.app).is_err(), "{opens_the_window}");
        world.set(|is| is.processes.remove(&77));
        world.done();
        assert_eq!(may_start(&world.app), Ok(()));
    }
}

const NO_ENTRY: &str = "a service without an entry";
const NOT_CONFIRMED: &str = "a start that was not confirmed";

type Doubt = (&'static str, fn(&World));

fn change_entry(world: &World, change: impl FnOnce(&mut serde_json::Value)) {
    let mut list: serde_json::Value =
        serde_json::from_slice(&fs::read(world.app.join(NATIVE)).unwrap()).unwrap();
    change(&mut list["entries"]["mysterium"]);
    put(world, NATIVE, &list.to_string());
}

fn change_process(world: &World, change: impl FnOnce(&mut ProcIdentity)) {
    world.set(|is| change(is.processes.get_mut(&NODE).unwrap()));
}

fn key(world: &World, name: &str) -> PathBuf {
    home(world).join(KEYSTORE).join(name)
}

/// What the files say. The setup of this version asks for it too, before it replaces a program.
const DOUBTS_IN_THE_FILES: &[Doubt] = &[
    ("no identity", |w| {
        fs::remove_dir_all(home(w).join(".mysterium")).unwrap()
    }),
    ("an identity without its key", |w| {
        fs::remove_file(key(w, KEY_FILE)).unwrap()
    }),
    ("a keystore with nothing in it", |w| {
        fs::remove_file(key(w, KEY_FILE)).unwrap();
        fs::remove_file(key(w, "remember.json")).unwrap()
    }),
    ("a damaged key", |w| {
        fs::write(key(w, KEY_FILE), "{").unwrap()
    }),
    ("a key without its secret part", |w| {
        fs::write(key(w, KEY_FILE), format!(r#"{{"address":"{ADDRESS}"}}"#)).unwrap()
    }),
    ("a key that is no text", |w| {
        fs::write(key(w, "UTC--2"), [0xff, 0xfe]).unwrap()
    }),
    ("a second key that is damaged", |w| {
        fs::write(key(w, "UTC--2"), "").unwrap()
    }),
    ("the key of another identity", |w| {
        fs::write(key(w, "remember.json"), remember(&"ab".repeat(20))).unwrap()
    }),
    ("a damaged note of the identity", |w| {
        fs::write(key(w, "remember.json"), "{").unwrap()
    }),
    ("another folder in the settings", |w| {
        let path = home(w).join(".mysterium/config-mainnet.toml");
        fs::write(path, "data-dir = \"/elsewhere\"\n").unwrap()
    }),
    ("another folder in the arguments", |w| {
        change_entry(w, |e| e["args"][0] = "--data-dir=/elsewhere".into())
    }),
    ("other settings in the arguments", |w| {
        change_entry(w, |e| e["args"][0] = "--config-dir".into())
    }),
    ("another home in the settings of the service", |w| {
        change_entry(w, |e| e["env"][0] = "HOME=/elsewhere".into())
    }),
    ("a program in another place", |w| {
        let other = w.app.join("native").join(PROGRAM);
        fs::write(&other, "a program").unwrap();
        change_entry(w, |e| e["binPath"] = other.display().to_string().into())
    }),
    ("a program that is gone", |w| {
        fs::remove_file(program(&w.app)).unwrap()
    }),
    ("a program that is not the installed one", |w| {
        put(w, "native/mysterium/.verified-sha256", "00")
    }),
    ("no checksum", |w| {
        put(w, "native/mysterium/.verified-sha256", "");
        change_entry(w, |e| e["sha256"] = "".into())
    }),
    ("no word whether it shall run", |w| {
        change_entry(w, |e| e["desired"] = "".into())
    }),
    (NOT_CONFIRMED, |w| {
        change_entry(w, |e| e["starting"] = true.into())
    }),
    ("an entry of another name", |w| {
        change_entry(w, |e| e["slug"] = "other".into())
    }),
    ("an entry without a service", |w| {
        sql(w, "DELETE FROM deployments")
    }),
    (NO_ENTRY, |w| put(w, NATIVE, r#"{"entries":{}}"#)),
    ("one more service", |w| deployment(w, "native")),
];

/// What the running programs say.
const DOUBTS_IN_THE_PROCESSES: &[Doubt] = &[
    ("a node that is not in the list", |w| {
        change_entry(w, |e| e["pid"] = 61.into())
    }),
    ("a node that runs although it was stopped", |w| {
        put(w, NATIVE, &list_of(&w.app, 0))
    }),
    ("a second node", |w| {
        let other = node_process(&w.app, home(w));
        w.set(|is| is.processes.insert(61, other));
    }),
    ("a node with another home", |w| {
        change_process(w, |id| id.env_vars = home_env(&w.app))
    }),
    // On Windows nothing shows the home, so there the account that runs the node decides.
    ("a node whose home cannot be read", |w| {
        change_process(w, |id| id.env_known = false);
        w.set(|is| is.owners_unknown = true)
    }),
    ("a node that cannot be read", |w| {
        w.set(|is| is.unreadable = Some(NODE))
    }),
    ("a node of which only the name is known", |w| {
        change_process(w, |id| id.exe_path = PROGRAM.to_owned());
        w.set(|is| is.unreadable = Some(NODE))
    }),
];

/// Whoever refuses here has changed nothing: the earlier version runs on, with its node.
#[test]
fn every_doubt_keeps_the_earlier_version_and_its_node() {
    let files = DOUBTS_IN_THE_FILES
        .iter()
        .map(|doubt| (doubt, Some("feature_missing")));
    let processes = DOUBTS_IN_THE_PROCESSES.iter().map(|doubt| (doubt, None));
    for ((name, make), setup) in files.chain(processes) {
        for role in [CallerRole::Window, CallerRole::Daemon] {
            let (_tmp, world) = node_world(true);
            make(&world);
            let now = || {
                let computer = world.get(|is| {
                    (
                        is.registration.clone(),
                        is.processes.clone(),
                        is.events.clone(),
                    )
                });
                // The start notes itself and its answer before it looks at the processes.
                let ours = |rel: &str| {
                    setup.is_none() && [".takeover.run", ".takeover.lock", RECORD].contains(&rel)
                };
                (
                    computer,
                    picture(&world.app, &ours),
                    picture(home(&world), &|_| false),
                )
            };
            let before = now();
            assert_eq!(world.setup_refusal(), setup, "{name}");
            assert_eq!(world.check().exit_code, 1, "{name}");
            let out = world.with(role, |ctx| run(ctx).unwrap());
            assert_eq!(out.state, TakeoverState::Refused, "{name}");
            assert_eq!(out.reason, setup.unwrap_or("feature_unknown"), "{name}");
            reads_well(&out.detail);
            assert!(
                out.detail.contains("has not changed anything"),
                "{name}: {}",
                out.detail
            );
            assert!(
                !out.detail.contains("somebody@"),
                "{name}: a login in {}",
                out.detail
            );
            assert_eq!(before, now(), "{name}: something changed");
            assert!(may_start(&world.app).is_err(), "{name}");
        }
    }
}

/// The computer and the folder as a kill leaves them, in a new place. The place is in the list and
/// in the name of the program.
fn moved(world: &World, folder: &Path) -> Computer {
    copy_tree(&world.app, folder);
    let mut is = world.is.lock().unwrap().clone();
    let old = program(&world.app).display().to_string();
    let new = program(folder).display().to_string();
    for id in is.processes.values_mut().filter(|id| id.exe_path == old) {
        id.exe_path.clone_from(&new);
    }
    let list = fs::read_to_string(folder.join(NATIVE)).unwrap();
    fs::write(
        folder.join(NATIVE),
        list.replace(&json_text(&old), &json_text(&new)),
    )
    .unwrap();
    is
}

/// A kill at every point. While the node of the earlier version can still run, no program may
/// start one by the list, and the next start brings the takeover to its end.
#[test]
fn no_kill_ever_leaves_a_list_that_starts_a_second_node() {
    kills_at_every_point(node_world(true), true);
}

/// The same when the node came back after a first takeover. The record of that one says until the
/// new one has begun that a service may start, so each program takes over before it asks.
#[test]
fn no_kill_stops_the_takeover_of_a_node_that_came_back() {
    kills_at_every_point(only_the_node_is_back(), false);
}

fn kills_at_every_point((_tmp, world): (tempfile::TempDir, Arc<World>), is_first: bool) {
    let kills = tempfile::tempdir().unwrap();
    let found: Rc<RefCell<Vec<Kill>>> = Rc::default();
    let (seen, at, into) = (found.clone(), world.clone(), kills.path().to_owned());
    hooked(
        move |point| {
            let mut seen = seen.borrow_mut();
            let folder = into.join(seen.len().to_string());
            let computer = moved(&at, &folder);
            seen.push((point.to_owned(), folder, computer));
            Ok(())
        },
        || world.done(),
    );
    let found = found.take();
    let wanted = ["fenced", "stopped", "end", "committed", "installed"];
    for wanted in wanted
        .into_iter()
        .filter(|w| is_first || !["committed", "installed"].contains(w))
    {
        let there = found
            .iter()
            .any(|(point, ..)| point.split(' ').next() == Some(wanted));
        assert!(there, "no kill at {wanted}");
    }
    let (found, env) = (Mutex::new(found), home_env(home(&world)));
    let keys = identity(&world);
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                while let Some((point, folder, computer)) = take(&found) {
                    let next = World::new(&folder, computer);
                    next.env.set(env.clone()).unwrap();
                    let begun = is_first || folder.join(".takeover.run/fenced-from.json").exists();
                    if begun && nodes_that_run(&next) > 0 {
                        assert!(may_start(&folder).is_err(), "{point}: a second node");
                    }
                    next.done();
                    assert_eq!(nodes_that_run(&next), 0, "{point}");
                    assert_eq!(may_start(&folder), Ok(()), "{point}");
                    assert_eq!(kept(&folder), std::slice::from_ref(&keys), "{point}");
                    fs::remove_dir_all(&folder).unwrap();
                }
            });
        }
    });
}

/// A step that fails instead of a kill. The second try works.
#[test]
fn no_failure_ever_leaves_a_list_that_starts_a_second_node() {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| while node_fail_at(next.fetch_add(1, Ordering::SeqCst)) {});
        }
    });
    assert!(next.load(Ordering::SeqCst) > 40);
}

fn node_fail_at(nth: usize) -> bool {
    let (_tmp, world) = node_world(true);
    let failed: Rc<RefCell<Option<String>>> = Rc::default();
    let (mut count, note) = (0, failed.clone());
    let out = hooked(
        move |point| {
            count += 1;
            if count == nth + 1 {
                *note.borrow_mut() = Some(point.to_owned());
                return Err(Error::new(ErrorKind::StorageFull, "disk full"));
            }
            Ok(())
        },
        || world.with(CallerRole::Window, run),
    );
    let Some(point) = failed.take() else {
        return false;
    };
    if nodes_that_run(&world) > 0 {
        assert!(may_start(&world.app).is_err(), "{point}: a second node");
    }
    if out.is_ok_and(|out| out.detail.contains("has not changed anything")) {
        assert_eq!(nodes_that_run(&world), 1, "{point}");
    }
    world.done();
    assert_eq!(nodes_that_run(&world), 0, "{point}");
    assert_eq!(may_start(&world.app), Ok(()), "{point}");
    assert_eq!(kept(&world.app), [identity(&world)], "{point}");
    true
}

/// The node ignores every signal. The takeover stays open, so nothing starts another one, and it
/// goes on once the node is gone.
#[test]
fn a_node_that_does_not_end_keeps_the_takeover_open() {
    let (_tmp, world) = node_world(true);
    let at = world.clone();
    let out = hooked(
        move |point| {
            if point.starts_with("end ") {
                at.set(|is| is.stubborn = true);
            }
            Ok(())
        },
        || world.refused(),
    );
    assert_eq!(out.reason, "feature_unknown", "{}", out.detail);
    assert!(
        out.detail.contains(&texts::restart_this_computer()),
        "{}",
        out.detail
    );
    let stops: Vec<_> = world
        .events()
        .into_iter()
        .filter(|e| e.ends_with(" 60"))
        .collect();
    assert_eq!(stops, ["Term 60", "Kill 60"]);
    assert_eq!(nodes_that_run(&world), 1);
    assert!(may_start(&world.app).is_err());
    world.set(|is| {
        is.stubborn = false;
        is.processes.remove(&NODE);
    });
    world.done();
    assert_eq!(may_start(&world.app), Ok(()));
}

/// Before the stop the identity is looked at again. One that changed meanwhile gets a copy of its
/// own, and the first copy stays.
#[test]
fn an_identity_that_changed_since_its_copy_is_kept_too() {
    let (_tmp, world) = node_world(true);
    let first = identity(&world);
    let at = world.clone();
    hooked(
        move |point| {
            if point.starts_with("end ") {
                let other = "cd".repeat(20);
                fs::write(key(&at, "UTC--2"), key_of(&other)).unwrap();
            }
            Ok(())
        },
        || world.done(),
    );
    let copies = kept(&world.app);
    assert_eq!(copies.len(), 2);
    assert!(copies.contains(&first) && copies.contains(&identity(&world)));
}

/// A damaged copy of an earlier try is never taken for the identity, and never written over.
#[test]
fn a_damaged_copy_of_the_identity_is_not_used_again() {
    let (_tmp, world) = node_world(true);
    let next = killed_at_node(&world);
    let dir = copy_folders(&next.app);
    fs::write(dir[0].join(KEY_FILE), "damaged").unwrap();
    next.done();
    let copies = kept(&next.app);
    assert_eq!(copies.len(), 2);
    assert!(copies.contains(&identity(&next)));
    assert!(copies.iter().any(|copy| copy[KEY_FILE] == b"damaged"));
}

/// A link in `backups/` leads to files that somebody can change or take away. It is no copy.
#[cfg(unix)]
#[test]
fn a_link_is_no_copy_of_the_identity() {
    let (_tmp, world) = node_world(true);
    let next = killed_at_node(&world);
    let (dir, elsewhere) = (
        copy_folders(&next.app).remove(0),
        tempfile::tempdir().unwrap(),
    );
    let moved = elsewhere.path().join("moved");
    fs::rename(&dir, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &dir).unwrap();
    next.done();
    let is_real = |dir: &PathBuf| fs::symlink_metadata(dir).unwrap().is_dir();
    let real: Vec<_> = copy_folders(&next.app)
        .into_iter()
        .filter(|dir| is_real(dir) && dir.display().to_string().contains("identity-mysterium-"))
        .collect();
    assert_eq!(real.len(), 1);
    assert_eq!(picture(&real[0], &|_| false), identity(&next));
}

/// A key in the copy that is another file by a second name or a link changes with that one. It is no
/// copy: it stays as it is, and the identity gets a copy of its own.
#[test]
fn a_key_that_changes_with_another_file_is_no_copy() {
    for way in [
        "a second name",
        "a link to the key of the node",
        "the key of the node is a link to it",
        "a link to another place",
    ] {
        if cfg!(not(unix)) && way != "a second name" {
            continue;
        }
        let (_tmp, world) = node_world(true);
        let next = killed_at_node(&world);
        let copy = copy_folders(&next.app).remove(0).join(KEY_FILE);
        let used = home(&next).join(KEYSTORE).join(KEY_FILE);
        let place = tempfile::tempdir().unwrap();
        let elsewhere = place.path().join("key");
        fs::copy(&copy, &elsewhere).unwrap();
        let (real, other) = match way {
            "the key of the node is a link to it" => (&copy, &used),
            "a link to another place" => (&elsewhere, &copy),
            _ => (&used, &copy),
        };
        fs::remove_file(other).unwrap();
        #[cfg(unix)]
        if way != "a second name" {
            std::os::unix::fs::symlink(real, other).unwrap();
        }
        if way == "a second name" {
            fs::hard_link(real, other).unwrap();
        }
        next.done();

        fs::write(real, "lost").unwrap();
        let keys: Vec<_> = copy_folders(&next.app)
            .into_iter()
            .map(|dir| dir.join(KEY_FILE))
            .filter_map(|file| fs::read_to_string(file).ok())
            .collect();
        let count = |text: &str| keys.iter().filter(|key| *key == text).count();
        assert_eq!(count(&key_of(ADDRESS)), 1, "{way}: the key is lost");
        assert_eq!(count("lost"), 1, "{way}: the refused copy did not stay");
    }
}

/// The same folder, after a first try that ended right after the copy of the identity.
fn killed_at_node(world: &Arc<World>) -> Arc<World> {
    world.set(|is| is.fence_fails = true);
    world.refused();
    assert_eq!((nodes_that_run(world), kept(&world.app).len()), (1, 1));
    world.set(|is| is.fence_fails = false);
    world.clone()
}

/// A refusal in a folder of this version is no answer about an open takeover, so nothing starts.
#[test]
fn only_a_finished_takeover_lets_a_service_start() {
    let (_tmp, world) = node_world(false);
    world.done();
    let record = read_takeover_record(&world.app).unwrap().unwrap();
    let write = |rec: &TakeoverRecord| put(&world, RECORD, &serde_json::to_string(rec).unwrap());
    let refused = TakeoverRecord {
        state: TakeoverState::Refused,
        ours: true,
        ..record.clone()
    };
    write(&refused);
    assert!(may_start(&world.app).is_err());
    write(&record);
    assert_eq!(may_start(&world.app), Ok(()));
    put(&world, ".takeover.run/fenced-from.json", "[]");
    assert!(may_start(&world.app).is_err());
    fs::remove_file(world.app.join(".takeover.run/fenced-from.json")).unwrap();
    put(&world, RECORD, "{");
    assert!(may_start(&world.app).is_err());
}

/// The user reads what is the matter and to open the app again. That is true for each reason: the
/// next start puts it right, or it says itself what is in the way.
#[test]
fn a_service_that_may_not_start_says_so_and_a_new_start_helps() {
    let not_finished = |w: &World| put(w, ".takeover.run/fenced-from.json", "[]");
    let no_record = |w: &World| fs::remove_file(w.app.join(RECORD)).unwrap();
    let refused = |w: &World| {
        let record = read_takeover_record(&w.app).unwrap().unwrap();
        let record = TakeoverRecord {
            state: TakeoverState::Refused,
            ours: true,
            ..record
        };
        put(w, RECORD, &serde_json::to_string(&record).unwrap());
    };
    let damaged = |w: &World| put(w, RECORD, "{");
    type Reason<'a> = (&'a dyn Fn(&World), String);
    let reasons: [Reason; 4] = [
        (&not_finished, texts::takeover_not_finished()),
        (&no_record, texts::folder_not_checked()),
        (&refused, texts::folder_not_checked()),
        (&damaged, texts::folder_not_checked()),
    ];
    for (make, text) in reasons {
        for in_the_way in [false, true] {
            let (_tmp, world) = node_world(false);
            world.done();
            make(&world);
            assert_eq!(may_start(&world.app), Err(text.clone()));
            if in_the_way {
                let window = ProcIdentity {
                    role: ObservedProcessRole::Window,
                    ..helper_process(None)
                };
                world.set(|is| is.processes.insert(77, window));
                let out = world.refused();
                reads_well(&out.detail);
                assert!(may_start(&world.app).is_err(), "{text}");
                world.set(|is| is.processes.remove(&77));
            }
            world.done();
            assert_eq!(may_start(&world.app), Ok(()), "{text}");
        }
    }

    // What cannot be read has its cause and the steps for it.
    let (_tmp, world) = node_world(false);
    world.done();
    no_record(&world);
    fs::create_dir(world.app.join(RECORD)).unwrap();
    let text = may_start(&world.app).unwrap_err();
    assert!(text.ends_with(&texts::data_folder_unreadable()), "{text}");
}

/// Nothing of an earlier version was ever on this computer, or this version made the folder before
/// it knew such services and left no record. The first start writes one, so a service may start.
#[test]
fn a_new_user_may_start_a_service_after_the_first_start() {
    let new = tempfile::tempdir().unwrap();
    let app = new.path().join("CashPilot");
    let world = World::new(&app, Computer::default());
    assert!(may_start(&app).is_err(), "before the first start");
    assert!(!world.done().migrated);
    assert_eq!(may_start(&app), Ok(()));
    world.done();
    assert_eq!(may_start(&app), Ok(()), "the second start");

    for registered in [false, true] {
        let (tmp, world) = current_folder(registered);
        fs::remove_file(tmp.path().join(RECORD)).unwrap();
        assert!(may_start(tmp.path()).is_err(), "no record");
        world.done();
        assert_eq!(may_start(tmp.path()), Ok(()), "registered: {registered}");
    }
}

/// On macOS and Linux the node ends together with the helper of the earlier version. Whatever fails
/// after that, all that the earlier version needs to start it again is as it was, and so is what
/// the next try of this version needs.
#[test]
fn a_failure_after_the_node_ended_leaves_all_that_starts_it_again() {
    for at in [
        "stopped",
        "publish",
        "commit",
        "installed",
        "end ",
        "write takeover.json",
    ] {
        let (_tmp, world) = node_world(true);
        let needed = |world: &World| {
            let native = picture(&world.app.join("native"), &|_| false);
            (native, identity(world))
        };
        let before = needed(&world);
        let (now, failed) = (world.clone(), Rc::new(Cell::new(false)));
        let (did, mut ended) = (failed.clone(), false);
        let out = hooked(
            move |point| {
                // Not the note at the beginning: the last thing that can fail is `Done`.
                if !ended && point.starts_with("stopped") && at != "end " {
                    now.set(|is| is.processes.remove(&NODE));
                    ended = true;
                }
                if (ended || at == "end ") && point.starts_with(at) && !did.replace(true) {
                    return Err(Error::new(ErrorKind::StorageFull, "disk full"));
                }
                Ok(())
            },
            || world.start(),
        );
        assert!(failed.get(), "{at}: no such point");
        assert_eq!(out.state, TakeoverState::Refused, "{at}");
        assert_eq!(needed(&world), before, "{at}");
        assert!(may_start(&world.app).is_err(), "{at}");
        world.done();
        assert_eq!(needed(&world), before, "{at}");
        assert_eq!(
            (nodes_that_run(&world), may_start(&world.app)),
            (0, Ok(())),
            "{at}"
        );
    }
}
