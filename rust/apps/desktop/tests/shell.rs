use serde_json::{Value, json};
use std::process::Command;

/// What every command of a Secure VM prints on Windows. The text also says what this computer
/// has of the Secure VM of an earlier version, and a test computer can have one.
fn is_secure_vm_refusal(error: &str) -> bool {
    error.starts_with("CashPilotClub Desktop: ")
        && error.contains("This version cannot manage ")
        && error.contains("nothing was changed.")
}

/// A command that must end well, with what it printed if it does not.
fn check(output: &std::process::Output) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn unsupported_mode_exits_before_initializing_the_webview() {
    let output = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
        .args(["--vm-inspect", "private-input.json", "--resume-setup"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    if cfg!(windows) {
        assert!(is_secure_vm_refusal(&error), "{error}");
    } else {
        assert!(error.contains("--vm-inspect"));
        assert!(error.contains("unsupported"));
    }
    assert!(!error.contains("private-input.json"));
}

#[cfg(not(feature = "gui"))]
#[test]
fn default_build_explains_the_missing_gui() {
    let output = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
        .arg("-psn_0_123")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("gui feature")
    );
}

#[test]
fn package_uses_the_shared_static_client_and_one_local_capability() {
    let config: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let mac: Value = serde_json::from_str(include_str!("../tauri.macos.conf.json")).unwrap();
    assert_eq!(config["productName"], "CashPilotClub Desktop");
    assert_eq!(config["mainBinaryName"], "CashPilot Desktop");
    assert_eq!(config["identifier"], "com.wails.cashpilot-desktop");
    assert_eq!(mac["productName"], "cashpilot-desktop");
    assert_eq!(config["bundle"]["createUpdaterArtifacts"], false);
    assert_eq!(config["bundle"]["active"], false);
    assert_eq!(config["build"]["frontendDist"], "../web/dist-desktop");
    assert!(config["build"].get("devUrl").is_none());
    assert_eq!(config["app"]["withGlobalTauri"], true);
    let windows = config["app"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0]["label"], "main");
    assert_eq!(windows[0]["create"], false);
    assert!(windows[0].get("url").is_none());
    let csp = config["app"]["security"]["csp"].as_str().unwrap();
    let directives: Vec<_> = csp.split(';').map(str::trim).collect();
    assert!(directives.contains(&"default-src 'none'"));
    assert!(directives.contains(&"script-src 'self' 'wasm-unsafe-eval'"));
    assert!(directives.contains(&"connect-src 'self' ipc: http://ipc.localhost"));
    assert!(directives.contains(&"frame-src 'none'"));
    let caps = config["app"]["security"]["capabilities"]
        .as_array()
        .unwrap();
    assert_eq!(caps.len(), 1);
    assert_eq!(caps[0]["windows"], json!(["main"]));
    assert!(caps[0].get("webviews").is_none());
    assert_eq!(caps[0]["local"], true);
    assert!(caps[0].get("remote").is_none());
    assert_eq!(
        caps[0]["permissions"],
        json!([
            "desktop-local",
            "core:event:allow-listen",
            "core:event:allow-unlisten"
        ])
    );
}

#[test]
fn local_permission_exposes_only_the_desktop_commands() {
    let permission = include_str!("../permissions/local.toml");
    assert!(permission.contains(r#"identifier = "desktop-local""#));
    let allow = permission
        .lines()
        .find_map(|line| line.strip_prefix("commands.allow = "))
        .unwrap();
    let mut commands: Vec<&str> = serde_json::from_str(allow).unwrap();
    commands.sort_unstable();
    assert_eq!(
        commands,
        [
            "background_helper_status",
            "cancel_setup",
            "check_runtime",
            "complete_onboarding",
            "copy_secret",
            "demo_accounts",
            "demo_dashboard",
            "desktop_info",
            "desktop_locale",
            "dismiss_release_notice",
            "docker_desktop_engine_ready",
            "get_app_state",
            "get_language_state",
            "get_notifications",
            "get_runtime_guides",
            "get_settings_state",
            "host_check",
            "managed_runtime_plan",
            "open_link",
            "open_my_server",
            "open_windows_update",
            "refresh_dashboard",
            "remove_background_helper",
            "restart_now",
            "restart_to_firmware",
            "run_setup_step",
            "save_settings",
            "set_language",
            "set_tray_locale",
            "setup_resume",
            "sign_out_now",
            "start_docker_desktop",
            "startup_status",
            "take_setup_resume",
            "takeover_status",
        ]
    );
}

#[test]
fn registered_and_permitted_commands_are_the_same_list() {
    let permission = include_str!("../permissions/local.toml");
    let allow = permission
        .lines()
        .find_map(|line| line.strip_prefix("commands.allow = "))
        .expect("local.toml must define commands.allow");
    let allowed: std::collections::BTreeSet<String> = serde_json::from_str(allow).unwrap();

    let gui_src = include_str!("../src/gui.rs");
    let marker = "tauri::generate_handler![";
    let start = gui_src
        .find(marker)
        .expect("gui.rs must contain tauri::generate_handler![")
        + marker.len();
    let end = gui_src[start..]
        .find(']')
        .expect("tauri::generate_handler![ must close with ]")
        + start;
    let registered: Vec<String> = gui_src[start..end]
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        // A command from another module is registered by its path (`crate::shell::x`);
        // the permission names it by the function alone.
        .map(|s| s.rsplit("::").next().unwrap_or(s).to_owned())
        .collect();
    assert!(
        !registered.is_empty(),
        "expected at least one registered Tauri command"
    );
    let registered: std::collections::BTreeSet<String> = registered.into_iter().collect();
    assert_eq!(registered, allowed, "gui.rs and permissions/local.toml");
}

/// As long as this version's helper does no work, only the takeover of an earlier version
/// sets one up. No command of the window does.
#[test]
fn only_the_takeover_sets_up_a_helper() {
    assert!(include_str!("../src/gui.rs").contains("match takeover::run(&ctx) {"));
    for source in [
        include_str!("../src/gui.rs"),
        include_str!("../src/shell.rs"),
    ] {
        let code = source.lines().filter(|l| !l.trim_start().starts_with("//"));
        for line in code {
            assert!(!line.contains("install_background_helper"), "{line}");
        }
    }
}

#[test]
fn check_flag_handles_custom_data_dir_with_spaces_and_refuses_1x() {
    let tmp = tempfile::TempDir::new().unwrap();
    let spaced = tmp.path().join("My CashPilot Data");
    std::fs::create_dir_all(&spaced).unwrap();

    // Clean folder -> --check --json exits 0
    let ok = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
        .args(["--check", "--upgrade", "--json", "--data-dir"])
        .arg(&spaced)
        .output()
        .unwrap();
    check(&ok);
    let parsed: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(parsed["exitCode"], 0);
    assert_eq!(parsed["appDir"], spaced.display().to_string());

    // Desktop 1.x config.json -> --check exits 1
    let legacy_cfg = serde_json::json!({
        "firstRunComplete": true,
        "fleetApiKey": format!("fixture-{}-{}", "1x", 120),
        "mode": "lead",
    });
    std::fs::write(
        spaced.join("config.json"),
        serde_json::to_vec(&legacy_cfg).unwrap(),
    )
    .unwrap();
    let refused = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
        .args(["--check", "--upgrade", "--json", "--data-dir"])
        .arg(&spaced)
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    let parsed_refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(parsed_refused["exitCode"], 1);
}

#[test]
fn macvm_and_vm_guard_flags_are_dispatched_before_gui_and_fail_closed() {
    let macvm = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
        .args(["--macvm", "daemon"])
        .output()
        .unwrap();
    assert_eq!(macvm.status.code(), Some(2));
    assert!(macvm.stdout.is_empty());
    // Go's runMacVMMain: the root check on macOS, the platform refusal elsewhere.
    let want = if cfg!(target_os = "macos") {
        "the Secure VM's admin step must run as root\n"
    } else {
        "--macvm runs only on macOS\n"
    };
    assert_eq!(String::from_utf8(macvm.stderr).unwrap(), want);

    // Single-dash `-data-dir` must register the process in that custom directory,
    // using the exact same CLI parser as command dispatch.
    let single_dash_dir = tempfile::tempdir().unwrap();
    let check_single = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
        .args(["--check", "--json", "-data-dir"])
        .arg(single_dash_dir.path())
        .output()
        .unwrap();
    check(&check_single);
    assert!(
        single_dash_dir
            .path()
            .join(".takeover.run")
            .join("3x-processes.json")
            .exists(),
        "-data-dir must register 3x-processes.json in the custom directory"
    );

    let guard = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
        .args(["--vm-guard", r"C:\ProgramData\CashPilot", "--once", "boot"])
        .output()
        .unwrap();
    assert_eq!(guard.status.code(), Some(2));
    assert!(guard.stdout.is_empty());
    let gerr = String::from_utf8(guard.stderr).unwrap();
    if cfg!(windows) {
        assert!(is_secure_vm_refusal(&gerr), "{gerr}");
    } else {
        assert!(gerr.contains("only supported on Windows"), "{gerr}");
    }

    // Invalid boolean value on --delete-data exits 2 (Minor 7)
    let bad_bool = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
        .args(["--uninstall-cleanup", "--delete-data=bogus"])
        .output()
        .unwrap();
    assert_eq!(bad_bool.status.code(), Some(2));
}

/// CodeRabbit #1434 main.rs:289: the `--macvm` and `--vm-guard` stubs never use a
/// Desktop folder, so they record nothing in one, even when it exists.
#[test]
fn r16_vm_role_stubs_write_nothing_in_the_desktop_folder() {
    let folder = tempfile::tempdir().unwrap();
    for args in [
        vec!["--macvm", "daemon"],
        vec!["--vm-guard", r"C:\ProgramData\CashPilot", "--once", "boot"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
            .args(&args)
            .env("CASHPILOT_DESKTOP_DATA_DIR", folder.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(
            !folder.path().join(".takeover.run").exists(),
            "{args:?} wrote Desktop state"
        );
    }
}

/// CodeRabbit #1434 main.rs:45: with `--json`, a `--check` that cannot resolve its
/// folder or read its environment still prints a refusal report and exits 1. Text
/// mode keeps the message on stderr.
#[cfg(unix)]
#[test]
fn r16_check_json_reports_setup_errors() {
    use std::os::unix::ffi::OsStrExt;
    let bad = std::ffi::OsStr::from_bytes(b"/tmp/caf\xe9");
    let folder = tempfile::tempdir().unwrap();
    let cases: [(&str, Vec<std::ffi::OsString>, &str); 2] = [
        (
            "CASHPILOT_DESKTOP_DATA_DIR",
            vec!["--check".into(), "--json".into()],
            "invalid_data_dir",
        ),
        (
            "CASHPILOT_R16_PROBE",
            vec![
                "--check".into(),
                "--json".into(),
                "--data-dir".into(),
                folder.path().into(),
            ],
            "invalid_environment",
        ),
    ];
    for (var, args, code) in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
            .args(&args)
            .env(var, bad)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{code}");
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{code}: no JSON report ({e}): {out:?}"));
        assert_eq!(report["exitCode"], 1, "{report}");
        assert_eq!(report["findings"][0]["level"], "refuse", "{report}");
        assert_eq!(report["findings"][0]["code"], code, "{report}");

        let text_args: Vec<_> = args.iter().filter(|a| *a != "--json").collect();
        let text = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
            .args(&text_args)
            .env(var, bad)
            .output()
            .unwrap();
        assert_eq!(text.status.code(), Some(1), "{code}");
        assert!(text.stdout.is_empty(), "{code}");
        assert!(
            String::from_utf8_lossy(&text.stderr).contains("not valid Unicode"),
            "{code}"
        );
    }
}
