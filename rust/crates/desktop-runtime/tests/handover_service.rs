//! What the service managers of the three systems say about the helper, and what is kept.

use cashpilot_desktop_runtime::helper::{
    LaunchdJob, keep_windows_task_switches, launchd_has_disabled, loaded_job_pid,
    render_windows_task_xml, systemd_unit_is_enabled, unload_job_with, windows_task_is_enabled,
};
use cashpilot_desktop_runtime::takeover::try_new_file;
use std::cell::{Cell, RefCell};

const OWN: &str = "/Applications/New/cashpilot-desktop";

fn print(pid: u32) -> String {
    format!(
        "gui/501/cloud.cashpilot.desktop.helper = {{\n\tactive count = 1\n\tstate = running\n\n\tprogram = /Applications/Old/cashpilot-desktop\n\targuments = {{\n\t\t/Applications/Old/cashpilot-desktop\n\t\t--daemon\n\t}}\n\n\tpid = {pid}\n\tspawn type = daemon (3)\n\tendpoints = {{\n\t\tpid = 9\n\t}}\n}}\n"
    )
}

/// launchd runs these processes for the job, one after the other, at each look.
struct Launchd {
    pids: Vec<u32>,
    looks: Cell<usize>,
    events: RefCell<Vec<String>>,
}

impl LaunchdJob for Launchd {
    fn print(&self) -> Result<(bool, String, String), String> {
        if self.events.borrow().iter().any(|e| e == "bootout") {
            let gone = "Could not find service in domain for user gui: 501";
            return Ok((false, String::new(), gone.to_owned()));
        }
        let look = self.looks.replace(self.looks.get() + 1);
        let pid = self.pids[look.min(self.pids.len() - 1)];
        Ok((true, print(pid), String::new()))
    }
    fn bootout(&self) -> Result<(), String> {
        self.events.borrow_mut().push("bootout".to_owned());
        Ok(())
    }
}

fn unload(pids: &[u32]) -> (Result<bool, String>, Vec<String>) {
    let launchd = Launchd {
        pids: pids.to_vec(),
        looks: Cell::new(0),
        events: RefCell::default(),
    };
    let result = unload_job_with(
        &launchd,
        OWN,
        false,
        &|_| Ok(()),
        &|pid| match pid {
            41 => Ok(()),
            other => Err(format!("{other} is not proven")),
        },
        &|| {
            launchd.events.borrow_mut().push("note".to_owned());
            Ok(())
        },
    );
    (result, launchd.events.take())
}

/// The unload ends the process launchd runs at that moment, so exactly that one is proven.
#[test]
fn a_job_is_unloaded_only_while_it_runs_the_proven_process() {
    assert_eq!(
        unload(&[41]),
        (Ok(true), vec!["note".into(), "bootout".into()])
    );
    assert_eq!(unload(&[42]), (Err("42 is not proven".into()), vec![]));
    // It was started again between the note and the unload.
    assert_eq!(
        unload(&[41, 42]),
        (Err("42 is not proven".into()), vec!["note".into()])
    );
}

#[test]
fn the_process_of_a_job_is_read_or_refused() {
    assert_eq!(loaded_job_pid(&print(41)), Ok(Some(41)));
    let quiet = print(41)
        .replace("\tpid = 41\n", "")
        .replace("state = running", "state = not running");
    assert_eq!(loaded_job_pid(&quiet), Ok(None));
    assert!(loaded_job_pid(&print(41).replace("\tpid = 41\n", "")).is_err());
    assert!(loaded_job_pid(&print(41).replace("pid = 41", "pid = ?")).is_err());
}

#[test]
fn a_job_turned_off_in_launchd_is_seen() {
    let label = "cloud.cashpilot.desktop.helper";
    for (state, off) in [
        ("disabled", true),
        ("true", true),
        ("enabled", false),
        ("false", false),
    ] {
        let text = format!(
            "\tdisabled services = {{\n\t\t\"cloud.other\" => disabled\n\t\t\"{label}\" => {state}\n\t}}\n"
        );
        assert_eq!(launchd_has_disabled(&text, label), off, "{state}");
    }
    assert!(!launchd_has_disabled(
        "\tdisabled services = {\n\t}\n",
        label
    ));
}

#[test]
fn a_unit_turned_off_in_systemd_is_seen() {
    for on in ["enabled\n", "enabled-runtime\n"] {
        assert_eq!(systemd_unit_is_enabled(on, ""), Ok(true));
    }
    for off in ["disabled\n", "masked\n", "masked-runtime\n"] {
        assert_eq!(systemd_unit_is_enabled(off, ""), Ok(false));
    }
    assert!(systemd_unit_is_enabled("", "Failed to connect to bus").is_err());
}

/// A task, or its start at sign-in, that the user turned off stays off when the task gets
/// another program.
#[test]
fn a_task_turned_off_in_windows_stays_off_in_the_new_registration() {
    let task = |exe: &str| render_windows_task_xml(exe, &["--daemon".to_owned()], "u", "d");
    let (old, new) = (task(r"C:\old.exe"), task(r"C:\new.exe"));
    assert!(windows_task_is_enabled(&old));
    assert_eq!(keep_windows_task_switches(&new, &old), new);

    let off = "<Enabled>false</Enabled>";
    let on = "<Enabled>true</Enabled>";
    let trigger_off = old.replacen(on, off, 1);
    let at = old.rfind(on).unwrap();
    let task_off = format!("{}{off}{}", &old[..at], &old[at + on.len()..]);
    let from = old.find("<LogonTrigger>").unwrap();
    let to = old.find("  </Triggers>").unwrap();
    let no_trigger = format!("{}{}", &old[..from], &old[to..]);
    for (name, current, place) in [
        ("the start", trigger_off, "<Triggers>"),
        ("the task", task_off, "<Settings>"),
        ("no start", no_trigger, "<Triggers>"),
    ] {
        assert!(!windows_task_is_enabled(&current), "{name}");
        let kept = keep_windows_task_switches(&new, &current);
        assert!(kept.contains(r"C:\new.exe"), "{name}");
        assert!(!windows_task_is_enabled(&kept), "{name}: {kept}");
        assert_eq!(kept.matches(off).count(), 1, "{name}: {kept}");
        assert!(kept.find(off) > kept.find(place), "{name}: {kept}");
    }
}

/// The places of a registration are tried before anything stops.
#[test]
fn a_folder_that_takes_no_new_file_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("LaunchAgents");
    assert_eq!(try_new_file(Some(&dir)), Ok(()));
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "it left a file"
    );
    // A file where the folder belongs works the same on every system.
    let file = tmp.path().join("file");
    std::fs::write(&file, b"").unwrap();
    let why = try_new_file(Some(&file)).unwrap_err();
    assert!(why.contains(&file.display().to_string()), "{why}");
}
