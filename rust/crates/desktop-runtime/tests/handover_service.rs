//! What the service managers of the three systems say about the helper, and what is kept.

use cashpilot_desktop_runtime::helper::{
    LaunchdJob, keep_windows_task_switches, launchd_has_disabled, loaded_job_pid,
    parse_windows_task_program, render_launch_agent_plist, render_systemd_user_unit,
    render_windows_task_xml, systemd_main_pid, systemd_unit_is_enabled, unknown_setting,
    unload_job_with, windows_task_is_enabled,
};
use cashpilot_desktop_runtime::paths::TargetOs;
#[cfg(windows)]
use cashpilot_desktop_runtime::takeover::parse_windows_task_args;
use cashpilot_desktop_runtime::takeover::{
    HelperRegistrar, OsHelperRegistrar, helper_folder_for, try_log_file, try_new_file,
    windows_task_to_write,
};
use std::cell::{Cell, RefCell};
use std::path::Path;

const OWN: &str = "/Applications/New/cashpilot-desktop";

fn print(pid: u32) -> String {
    format!(
        "gui/501/cloud.cashpilot.desktop.helper = {{\n\tactive count = 1\n\tstate = running\n\n\tprogram = /Applications/Old/cashpilot-desktop\n\targuments = {{\n\t\t/Applications/Old/cashpilot-desktop\n\t\t--daemon\n\t}}\n\n\tpid = {pid}\n\tspawn type = daemon (3)\n\tendpoints = {{\n\t\tpid = 9\n\t}}\n}}\n"
    )
}

/// launchd runs these processes for the job, one after the other, at each look. 0 is none.
#[derive(Default)]
struct Launchd {
    pids: Vec<u32>,
    looks: Cell<usize>,
    events: RefCell<Vec<String>>,
    /// The unload fails, and the job stays.
    holds: bool,
    /// Somebody writes the plist at this event, or before the last look.
    plist_changes_at: &'static str,
}

impl Launchd {
    fn has(&self, event: &str) -> bool {
        self.events.borrow().iter().any(|e| e == event)
    }
}

impl LaunchdJob for Launchd {
    fn print(&self) -> Result<(bool, String, String), String> {
        if self.has("bootout") && !self.holds {
            let gone = "Could not find service in domain for user gui: 501";
            return Ok((false, String::new(), gone.to_owned()));
        }
        let look = self.looks.replace(self.looks.get() + 1);
        let text = match self.pids[look.min(self.pids.len() - 1)] {
            0 => idle(),
            pid => print(pid),
        };
        Ok((true, text, String::new()))
    }
    fn bootout(&self) -> Result<(), String> {
        self.events.borrow_mut().push("bootout".to_owned());
        if self.holds {
            return Err("launchctl bootout failed".to_owned());
        }
        Ok(())
    }
    fn plist(&self) -> Result<Option<String>, String> {
        let changed = match self.plist_changes_at {
            "last look" => self.looks.get() > 1,
            event => self.has(event),
        };
        Ok(Some(changed.to_string()))
    }
}

/// The print of a job that is loaded and runs nothing.
fn idle() -> String {
    print(41)
        .replace("\tpid = 41\n", "")
        .replace("state = running", "state = not running")
}

fn unload(pids: &[u32]) -> (Result<bool, String>, Vec<String>) {
    unload_from(Launchd {
        pids: pids.to_vec(),
        ..Launchd::default()
    })
}

fn unload_from(launchd: Launchd) -> (Result<bool, String>, Vec<String>) {
    let result = unload_job_with(
        &launchd,
        OWN,
        &|_| Ok(()),
        &|pid| match pid {
            41 | 43 => Ok(()),
            other => Err(format!("{other} is not proven")),
        },
        &|unloads| {
            let event = if unloads { "note" } else { "no note" };
            launchd.events.borrow_mut().push(event.to_owned());
            Ok(())
        },
    );
    (result, launchd.events.take())
}

/// The unload ends the process launchd runs at that moment, so exactly that one is proven.
#[test]
fn a_job_is_unloaded_only_while_it_runs_the_proven_process() {
    for same in [41, 0] {
        assert_eq!(
            unload(&[same]),
            (Ok(true), vec!["note".into(), "bootout".into()]),
            "{same}"
        );
    }
    assert_eq!(unload(&[42]), (Err("42 is not proven".into()), vec![]));
    // It was started, ended or started again between the two looks, so nothing says that a job
    // was about to be unloaded: a kill here leaves no note of it. 43 is proven
    // too, but it is not what was looked at.
    for pids in [[41, 42], [41, 43], [41, 0], [0, 41]] {
        let (result, events) = unload(&pids);
        assert!(
            result.as_ref().unwrap_err().contains("left as it is"),
            "{pids:?}: {result:?}"
        );
        assert_eq!(events, [""; 0], "{pids:?}");
    }
}

#[test]
fn an_unload_is_told_only_when_it_happened_to_the_job_that_was_looked_at() {
    let launchd = |holds, plist_changes_at| Launchd {
        pids: vec![41],
        holds,
        plist_changes_at,
        ..Launchd::default()
    };
    let (result, events) = unload_from(launchd(true, ""));
    assert_eq!(result, Err("launchctl bootout failed".to_owned()));
    assert_eq!(events, ["note", "bootout", "no note"]);

    let (result, events) = unload_from(launchd(false, "last look"));
    assert!(result.unwrap_err().contains("left as it is"));
    assert_eq!(events, [""; 0]);

    // The job is gone, so the note stays.
    let (result, events) = unload_from(launchd(false, "bootout"));
    assert!(result.unwrap_err().contains("was unloaded"));
    assert_eq!(events, ["note", "bootout"]);
}

/// Every version writes the same setup, so anything else in it is the user's.
#[test]
fn a_setting_that_no_version_writes_is_found_in_each_setup() {
    let args = ["--daemon".to_owned()];
    let plist = render_launch_agent_plist("l", "/a/b", &args, "/o", "/e");
    let task = render_windows_task_xml(r"C:\a.exe", &args, "u", "d");
    let unit = render_systemd_user_unit("/a/b", &args, "d");
    let trigger = {
        let from = task.find("<LogonTrigger>").unwrap();
        let to = task.find("  </Triggers>").unwrap();
        &task[from..to]
    };
    let calendar = "<CalendarTrigger><Enabled>true</Enabled></CalendarTrigger>";
    let env = "\t<key>EnvironmentVariables</key>\n\t<dict/>\n</dict>\n</plist>";
    for (os, setup) in [
        (TargetOs::MacOs, plist.clone()),
        (TargetOs::MacOs, plist.replace("</dict>\n</plist>", env)),
        (TargetOs::Windows, task.clone()),
        // Task Scheduler leaves out an empty list. Without a start it stays without one.
        (TargetOs::Windows, task.replace(trigger, "")),
        (TargetOs::Windows, "<Task></Task>".to_owned()),
        // It leaves out a switch that is off, too.
        (
            TargetOs::Windows,
            task.replace("<StopAtDurationEnd>false</StopAtDurationEnd>", ""),
        ),
        (TargetOs::Linux, unit.clone()),
        (
            TargetOs::Linux,
            unit.replace("Restart=", "# mine\nEnvironment=HOME=/x\nRestart="),
        ),
    ] {
        assert_eq!(unknown_setting(os, &setup), Ok(None), "{setup}");
    }
    let disabled = "\t<key>Disabled</key>\n\t<true/>\n</dict>\n</plist>";
    let delay = "<Delay>PT5M</Delay></LogonTrigger>";
    for (os, setup, setting) in [
        (
            TargetOs::MacOs,
            plist.replace("</dict>\n</plist>", disabled),
            "Disabled",
        ),
        (
            TargetOs::MacOs,
            plist.replacen("<true/>", "<false/>", 1),
            "RunAtLoad",
        ),
        (
            TargetOs::Windows,
            task.replace(trigger, calendar),
            "CalendarTrigger",
        ),
        (
            TargetOs::Windows,
            task.replace(trigger, &format!("{trigger}{calendar}")),
            "CalendarTrigger",
        ),
        (
            TargetOs::Windows,
            task.replace("</LogonTrigger>", delay),
            "Delay",
        ),
        // A round or a second start of the user's own.
        (
            TargetOs::Windows,
            task.replace("PT5M", "PT1H"),
            "Repetition",
        ),
        // The rounds end, or their end stops the helper.
        (
            TargetOs::Windows,
            task.replace(
                "PT5M</Interval>",
                "PT5M</Interval><Duration>PT1H</Duration>",
            ),
            "Repetition",
        ),
        (
            TargetOs::Windows,
            task.replace("false</StopAtDurationEnd>", "true</StopAtDurationEnd>"),
            "Repetition",
        ),
        (
            TargetOs::Windows,
            task.replace("2026-01-01T00", "2026-01-01T07"),
            "StartBoundary",
        ),
        (
            TargetOs::Windows,
            task.replace(trigger, &format!("{trigger}{trigger}")),
            "LogonTrigger",
        ),
        (
            TargetOs::Linux,
            unit.replace("Restart=always", "Restart=no"),
            "Restart=no",
        ),
        (
            TargetOs::Linux,
            unit.replace("[Install]", "Nice=5\n[Install]"),
            "Nice=5",
        ),
        // Only the folder variables are written back.
        (
            TargetOs::Linux,
            unit.replace(
                "Restart=",
                "Environment=HOME=/x \"PROXY=http://p\"\nRestart=",
            ),
            "Environment=HOME=/x \"PROXY=http://p\"",
        ),
    ] {
        assert_eq!(
            unknown_setting(os, &setup),
            Ok(Some(setting.to_owned())),
            "{setup}"
        );
    }
    assert!(unknown_setting(TargetOs::MacOs, "no plist").is_err());
}

/// launchd opens the logs itself, so a place where it cannot is found before the stop.
#[test]
fn a_log_that_is_no_file_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("helper.out.log");
    assert_eq!(try_log_file(&log), Ok(()));
    assert!(!log.exists());
    std::fs::write(&log, b"line").unwrap();
    assert_eq!(try_log_file(&log), Ok(()));
    assert_eq!(std::fs::read(&log).unwrap(), b"line");
    std::fs::remove_file(&log).unwrap();
    std::fs::create_dir(&log).unwrap();
    let why = try_log_file(&log).unwrap_err();
    assert!(why.contains("helper.out.log"), "{why}");
    // What launchd writes would go into the other file, too.
    let other = tmp.path().join("config.json");
    std::fs::write(&other, b"{}").unwrap();
    std::fs::remove_dir(&log).unwrap();
    std::fs::hard_link(&other, &log).unwrap();
    let why = try_log_file(&log).unwrap_err();
    assert!(why.contains("hard link"), "{why}");
}

#[test]
fn the_process_of_a_job_is_read_or_refused() {
    assert_eq!(loaded_job_pid(&print(41)), Ok(Some(41)));
    let quiet = print(41)
        .replace("\tpid = 41\n", "")
        .replace("state = running", "state = not running");
    assert_eq!(loaded_job_pid(&quiet), Ok(None));
    // It starts or ends now, so it is not idle.
    for state in ["running", "spawning", "activating", "terminating"] {
        let changing = print(41)
            .replace("\tpid = 41\n", "")
            .replace("state = running", &format!("state = {state}"));
        assert!(loaded_job_pid(&changing).is_err(), "{state}");
    }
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
fn the_process_of_a_unit_is_read() {
    assert_eq!(systemd_main_pid("MainPID=41\n"), Ok(Some(41)));
    assert_eq!(systemd_main_pid("MainPID=0\n"), Ok(None));
    for odd in ["", "MainPID=", "MainPID=x", "MainPID=1\nMainPID=2"] {
        assert!(systemd_main_pid(odd).is_err(), "{odd}");
    }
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

/// The task of an earlier version starts the same program with the same arguments, but only at
/// sign-in. It gets the rounds once, and what the user turned off in it stays off.
#[test]
fn a_task_without_the_rounds_is_written_again() {
    let (exe, args) = (r"C:\a.exe", ["--daemon".to_owned()]);
    let write = |current: Option<&str>| windows_task_to_write(current, exe, &args, "u");
    let new = write(None).unwrap();
    assert_eq!(write(Some(&new)), None, "it is up to date");
    let from = new.find("<TimeTrigger>").unwrap();
    let to = new.find("  </Triggers>").unwrap();
    let old = format!("{}{}", &new[..from], &new[to..]);
    assert_eq!(write(Some(&old)).as_ref(), Some(&new));
    let off = old.replacen("<Enabled>true", "<Enabled>false", 1);
    let written = write(Some(&off)).expect("the rounds are missing");
    assert!(!windows_task_is_enabled(&written), "{written}");
    assert_eq!(write(Some(&written)), None, "it is written each time");
    // Another interval is the user's own, and is not touched: see `unknown_setting`.
    let other = new.replace("PT5M", "PT1H");
    assert_eq!(
        unknown_setting(TargetOs::Windows, &other),
        Ok(Some("Repetition".to_owned()))
    );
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
        // Both the start at sign-in and the rounds.
        let switches = if place == "<Triggers>" { 2 } else { 1 };
        assert_eq!(kept.matches(off).count(), switches, "{name}: {kept}");
        assert!(kept.find(off) > kept.find(place), "{name}: {kept}");
    }
}

/// `proof_task_restart.ps1` shows on Windows that this task starts an ended helper again. It reads
/// the file, so the file has to be what the app registers.
#[test]
fn the_task_that_is_proven_on_windows_is_the_task_of_the_app() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packaging/desktop/windows/helper_task.xml"
    );
    let proven = std::fs::read_to_string(file).unwrap().replace('\r', "");
    let args = ["@ARGUMENTS@".to_owned()];
    let task = render_windows_task_xml("@COMMAND@", &args, "@USER@", "@DESCRIPTION@");
    assert_eq!(proven, task);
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

#[test]
fn a_task_names_its_program_only_when_that_is_all_it_does() {
    let parse = |ok, out: &str| {
        parse_windows_task_program(Ok((ok, out.to_owned(), "Access is denied".to_owned())))
    };
    assert_eq!(
        parse(true, "\u{feff}path:C:\\a b\\c.exe\r\n"),
        Ok(Some(r"C:\a b\c.exe".to_owned()))
    );
    for other in ["", "absent"] {
        assert_eq!(parse(true, other), Ok(None), "{other}");
    }
    assert!(parse(false, "path:x").unwrap_err().contains("denied"));
}

/// The system's own disk is read-only on macOS, as a disk image is.
#[cfg(target_os = "macos")]
#[test]
fn a_program_on_a_read_only_disk_is_seen() {
    use cashpilot_desktop_runtime::helper::is_on_a_disk_image;
    let tmp = tempfile::tempdir().unwrap();
    let here = tmp.path().join("program");
    std::fs::write(&here, b"").unwrap();
    assert!(is_on_a_disk_image("/usr/bin/true"));
    assert!(!is_on_a_disk_image(&here.display().to_string()));
    assert!(!is_on_a_disk_image("/nowhere/program"));
}

/// Set for the process that asks the service manager in place of a setup.
const ASKS_FOR: &str = "CASHPILOT_ASKS_THE_REGISTRAR";

/// What a setup asks about a helper of 2.x, through what the app itself uses on this system. It
/// says only the name of the folder, and never looks into it: that one is the user's own.
/// Does nothing in a normal test run.
#[test]
fn asks_the_registrar() {
    let Some(data) = std::env::var_os(ASKS_FOR) else {
        return;
    };
    let registrar = OsHelperRegistrar::new(Path::new(&data));
    let folder = registrar.registered_exe().and_then(|exe| {
        assert_eq!(exe.as_deref(), Some(OWN));
        let args = registrar.registered_args()?.expect("arguments");
        assert_eq!(args, ["--daemon"]);
        let env = registrar.registered_helper_env()?.expect("an environment");
        helper_folder_for(TargetOs::current(), &args, &env)
    });
    match folder {
        Ok(folder) => println!("\n@@{}", folder.display()),
        Err(why) => println!("\n@@refused: {why}"),
    }
}

/// 2.x registers `--daemon` alone, and names no folder. Then the account decides, not whoever
/// asks: a setup has its own HOME and folder here. The helper does not run.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_registration_of_2_x_always_names_its_folder() {
    use cashpilot_desktop_runtime::helper::{DEFAULT_LABEL, LINUX_UNIT_NAME};
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let args = ["--daemon".to_owned()];
    let (place, text) = if cfg!(target_os = "macos") {
        let plist = render_launch_agent_plist(DEFAULT_LABEL, OWN, &args, "/l/out", "/l/err");
        (format!("Library/LaunchAgents/{DEFAULT_LABEL}.plist"), plist)
    } else {
        let unit = render_systemd_user_unit(OWN, &args, "CashPilot helper");
        (format!(".config/systemd/user/{LINUX_UNIT_NAME}"), unit)
    };
    let registration = home.path().join(place);
    std::fs::create_dir_all(registration.parent().unwrap()).unwrap();
    std::fs::write(&registration, text).unwrap();

    let ask = |manager: Option<&str>| {
        let programs = tempfile::tempdir().unwrap();
        if let Some(script) = manager {
            for name in ["launchctl", "systemctl"] {
                let file = programs.path().join(name);
                std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
                std::fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
            }
        }
        let path = std::env::var("PATH").unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "asks_the_registrar", "--nocapture"])
            .env(ASKS_FOR, home.path().join("data"))
            .env("HOME", home.path())
            .env("CASHPILOT_DESKTOP_DATA_DIR", home.path().join("data"))
            .env("PATH", format!("{}:{path}", programs.path().display()))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("SYSTEMD_UNIT_PATH")
            .output()
            .unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let answer = said.lines().find_map(|line| line.strip_prefix("@@"));
        answer.unwrap_or_else(|| panic!("{said}")).to_owned()
    };
    let is_the_accounts = |folder: &str| {
        let usual = if cfg!(target_os = "macos") {
            "/Library/Application Support/com.cashpilot.desktop"
        } else {
            "/.local/share/cashpilot-desktop"
        };
        assert!(
            folder.starts_with('/') && folder.ends_with(usual),
            "{folder}"
        );
        assert!(!folder.contains(home.path().to_str().unwrap()), "{folder}");
    };
    // launchctl prints an empty line for what nobody set, and systemd always has a HOME.
    let quick = r#"case "$*" in
        *show-environment) printf 'HOME=/home/somebody\nLANG=C.UTF-8\nPATH=/usr/bin\n' ;;
        *DropInPaths*) printf 'FragmentPath=\nDropInPaths=\n' ;;
        "getenv "*) echo ;;
        *) exit 9 ;;
    esac"#;
    is_the_accounts(&ask(Some(quick)));
    is_the_accounts(&ask(Some(&format!("sleep 2\n{quick}"))));
    // Every Mac has the real one. A build computer with Linux may have no user manager.
    #[cfg(target_os = "macos")]
    is_the_accounts(&ask(None));

    let set = if cfg!(target_os = "macos") {
        "case $2 in CASH*) echo /srv/cp ;; *) echo ;; esac"
    } else {
        "echo CASHPILOT_DESKTOP_DATA_DIR=/srv/cp"
    };
    assert_eq!(
        ask(Some(set)),
        "/srv/cp",
        "the service manager has a folder"
    );
    let silent = ask(Some("echo 'Failed to connect to bus' >&2; exit 1"));
    assert!(silent.starts_with("refused: "), "{silent}");
}

/// Task Scheduler gives a task the environment of the account, and that always has a folder. No
/// task is needed to ask for it.
#[cfg(windows)]
#[test]
fn a_registration_of_2_x_always_names_its_folder() {
    let args = ["--daemon".to_owned()];
    let xml = render_windows_task_xml(OWN, &args, "", "CashPilot helper");
    let args = parse_windows_task_args(&xml).unwrap();
    let registrar = OsHelperRegistrar::new(Path::new(r"C:\nobody"));
    let env = registrar.registered_helper_env().unwrap().unwrap();
    let folder = helper_folder_for(TargetOs::Windows, &args, &env).unwrap();
    let folder = folder.display().to_string();
    assert!(folder.ends_with(r"\CashPilot Desktop"), "{folder}");
}
