use cashpilot_desktop_runtime::handover::guard;
use cashpilot_desktop_runtime::handover::old_vm::{OsVmHost, VmHost, notice};
use serde_json::{Value, json};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Longer than any command here takes, also on a computer that is busy. On Windows the scheduled
/// task query alone can take 50 s, when both of its tries hang, and then its message must be read.
const LIMIT: Duration = Duration::from_secs(120);

/// The program looks at the other copies of itself, so the tests here start one at a time.
static RUN_LOCK: Mutex<()> = Mutex::new(());

/// Run the program with what `with` gives it. It has an empty home and data folder and no Docker,
/// and it is ended after [`LIMIT`].
///
/// A build of the window can replace the plain program in the same target folder. That one would
/// open the app of whoever runs the tests, and the keychain and the jobs of the system do not
/// follow `HOME`. So the program is looked at before it starts.
fn run(with: impl FnOnce(&mut Command) -> &mut Command) -> Output {
    // First, so that it goes last: the program has ended and its handle is closed by then.
    let _run_guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let program = env!("CARGO_BIN_EXE_cashpilot-desktop");
    if cfg!(not(feature = "gui")) {
        let plain = b"requires the gui feature";
        let bytes = std::fs::read(program).unwrap();
        assert!(
            bytes.windows(plain.len()).any(|at| at == plain),
            "{program} is a build with the window, so it was not started. Build the tests again \
             without the gui feature"
        );
    }
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(program);
    for name in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
        command.env(name, home.path());
    }
    for (name, folder) in [
        ("XDG_DATA_HOME", "data"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
        ("CASHPILOT_DESKTOP_DATA_DIR", "app"),
    ] {
        command.env(name, home.path().join(folder));
    }
    command
        .env("DOCKER_HOST", "tcp://127.0.0.1:9")
        .env_remove("DOCKER_CONTEXT");
    with(&mut command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let began = Instant::now();
    // What it prints here fits in the pipes.
    while child.try_wait().unwrap().is_none() {
        if began.elapsed() > LIMIT {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!("{command:?} did not end: {output:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

/// What every command of a Secure VM prints on Windows, and `--macvm` on macOS. On Windows the
/// text also says what this computer has of the Secure VM of an earlier version, and a test
/// computer can have one.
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
    let output = run(|c| c.args(["--vm-inspect", "private-input.json", "--resume-setup"]));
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
    let output = run(|c| c.arg("-psn_0_123"));
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("gui feature")
    );
}

#[test]
fn package_holds_the_screens_their_policy_and_one_local_capability() {
    let config: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let mac: Value = serde_json::from_str(include_str!("../tauri.macos.conf.json")).unwrap();
    assert_eq!(config["productName"], "CashPilotClub Desktop");
    assert_eq!(config["mainBinaryName"], "CashPilot Desktop");
    assert_eq!(config["identifier"], "com.wails.cashpilot-desktop");
    assert_eq!(mac["productName"], "cashpilot-desktop");
    assert_eq!(config["bundle"]["createUpdaterArtifacts"], false);
    assert_eq!(config["bundle"]["active"], false);
    assert_eq!(config["build"]["frontendDist"], "frontend/dist");
    assert!(config["build"].get("devUrl").is_none());
    assert_eq!(config["app"]["withGlobalTauri"], false);
    let windows = config["app"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0]["label"], "main");
    assert_eq!(windows[0]["create"], false);
    assert!(windows[0].get("url").is_none());
    // The whole text: no code from a text, no style in the markup, nothing from outside.
    // The browser checks open the screens with the same policy (scripts/app_page.mjs).
    assert_eq!(
        config["app"]["security"]["csp"],
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
         font-src 'self'; connect-src ipc: http://ipc.localhost; base-uri 'none'; \
         form-action 'none'; frame-src 'none'; object-src 'none'"
    );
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
            "accept_session_risk",
            "add_fleet_device",
            "apply_import",
            "background_helper_status",
            "cancel_setup",
            "collect_service",
            "command_worker_copy",
            "complete_onboarding",
            "container_cli",
            "copy_secret",
            "delete_activity_data",
            "delete_custom_service",
            "deploy_admin_step",
            "deploy_service",
            "deploy_service_leaving_route",
            "deploy_service_wallet",
            "deploy_service_with_admin_approval",
            "deploy_to_worker",
            "desktop_info",
            "dismiss_release_notice",
            "docker_desktop_engine_ready",
            "enable_isolation",
            "export_compose",
            "export_income_csv",
            "get_activity",
            "get_activity_detail",
            "get_app_state",
            "get_copy_logs",
            "get_credentials",
            "get_earnings_summary",
            "get_fleet_state",
            "get_image_updates",
            "get_language_state",
            "get_logs",
            "get_mode_state",
            "get_settings_state",
            "get_usage",
            "host_check",
            "ignore_drift",
            "install_background_helper",
            "join_cash_pilot",
            "list_custom_services",
            "list_payouts",
            "open_link",
            "open_my_server",
            "open_windows_update",
            "plan_service_removal",
            "preflight_service",
            "preview_import",
            "record_payout",
            "refresh_activity_networks",
            "refresh_deployments",
            "reminder_action",
            "remove_background_helper",
            "remove_fleet_device",
            "remove_payout",
            "remove_service_report",
            "restart_now",
            "restart_to_firmware",
            "retry_server_commands_firewall_removal",
            "reveal_wallet_seed",
            "revoke_session_risk",
            "run_image_updates",
            "run_setup_step",
            "save_credentials",
            "save_custom_service",
            "save_image_updates",
            "save_settings",
            "secure_vm_install",
            "secure_vm_place",
            "secure_vm_start",
            "secure_vm_status",
            "secure_vm_stop",
            "secure_vm_undo",
            "secure_vm_undo_plan",
            "secure_vm_verify",
            "set_activity_enabled",
            "set_language",
            "setup_resume",
            "sign_out_now",
            "start_as_lead",
            "start_docker_desktop",
            "start_note_shown",
            "start_service",
            "start_service_copy",
            "stop_service",
            "stop_service_copy",
            "switch_to_lead",
            "take_setup_resume",
            "takeover_status",
            "test_service_credentials",
            "wallet_words_written",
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

/// The dialog for a file is opened by Rust alone. The window has no plugin that the page could ask
/// for one, and the only files that it may ask for are those of `money.rs`, by no path.
#[test]
fn the_page_cannot_open_a_file_dialog_or_name_a_file() {
    let permission = include_str!("../permissions/local.toml");
    let config = include_str!("../tauri.conf.json");
    for text in [permission, config] {
        for plugin in ["dialog", "fs:", "plugin:"] {
            assert!(!text.contains(plugin), "{plugin}");
        }
    }
    let window = include_str!("../src/gui.rs");
    let plugins: Vec<_> = window.matches(".plugin(").collect();
    assert_eq!(plugins.len(), 1, "a plugin beside the single instance");
    let manifest = include_str!("../Cargo.toml");
    let plugins = manifest.lines().filter(|l| l.starts_with("tauri-plugin-"));
    let plugins: Vec<_> = plugins.filter_map(|l| l.split(' ').next()).collect();
    assert_eq!(plugins, ["tauri-plugin-single-instance"]);
}

/// Every command of `money.rs`: what the page can give it, and whether closing the app waits for it.
///
/// A new one, or a new parameter, needs a look first. The page names no file and no folder: the user
/// does, in the dialog. And what changes something takes `change`, or it could be cut off in the
/// middle or begin while the app closes. Two of these change something and count it themselves: the
/// export only while it writes, not while the dialog is open, and a balance in `EarningsApp`.
#[test]
fn every_money_command_is_known_here() {
    let commands = [
        "get_credentials(slug: String) off_worker",
        "save_credentials(slug: String, values: Values) change",
        "test_service_credentials(slug: String, values: Values) -",
        "get_earnings_summary() off_worker",
        "list_payouts(slug: String) off_worker",
        "record_payout(slug: String, amount: f64, currency: String, method: String, date: String) change",
        "remove_payout(id: i64) change",
        "reminder_action(slug: String, rule: String, action: String, occurrence: String, days: i64) change",
        "preview_import(req: ImportRequest) off_worker",
        "apply_import(req: ImportApplyRequest) change",
        "collect_service(slug: String) off_worker",
        "export_income_csv(start: String, end: String, currency: String) off_worker",
    ];
    let source = include_str!("../src/money.rs");
    assert_eq!(commands_of(source, "money: State<'_, Money>"), commands);
}

/// The same for `fleet.rs`. A deploy and a command change something on the worker.
#[test]
fn every_fleet_command_is_known_here() {
    let commands = [
        "get_fleet_state() off_worker",
        "add_fleet_device(values: BTreeMap<String, String>) change",
        "remove_fleet_device(id: i64) change",
        "get_mode_state() off_worker",
        "start_as_lead() change",
        "switch_to_lead() change",
        "retry_server_commands_firewall_removal() change",
        "join_cash_pilot(req: JoinRequest) change",
        "deploy_to_worker(slug: String, req: WorkerDeployRequest) change",
        "command_worker_copy(worker_id: i64, slug: String, command: String, instance: i32, named: Vec<i32>) change",
    ];
    let source = include_str!("../src/fleet.rs");
    assert_eq!(commands_of(source, "link: State<'_, Link>"), commands);
}

/// The same for `deploy.rs`. The two questions change nothing, and the export counts itself, as the
/// one of the income does.
#[test]
fn every_deploy_command_is_known_here() {
    let form = "slug: String, values: Values, image: Option<String>, instances: Option<u32>";
    let commands = [
        "preflight_service(slug: String) off_worker".to_owned(),
        "deploy_admin_step(slug: String) off_worker".to_owned(),
        format!("deploy_service({form}) change"),
        format!("deploy_service_leaving_route({form}, proxy_id: i64) change"),
        format!(
            "deploy_service_with_admin_approval({form}, proxy_id: Option<i64>, approval: AdminStep) change"
        ),
        format!("deploy_service_wallet({form}, choice: WalletChoice) change"),
        "reveal_wallet_seed(slug: String, typed_name: String) change".to_owned(),
        "wallet_words_written(slug: String) off_worker".to_owned(),
        "accept_session_risk(slug: String, text_version: String) change".to_owned(),
        "revoke_session_risk(slug: String) change".to_owned(),
        "list_custom_services() off_worker".to_owned(),
        "save_custom_service(slug: String, definition: CustomDefinition) change".to_owned(),
        "delete_custom_service(slug: String) change".to_owned(),
        "export_compose(slugs: Vec<String>, arch: String) off_worker".to_owned(),
    ];
    let source = include_str!("../src/deploy.rs");
    assert_eq!(commands_of(source, "local: State<'_, Local>"), commands);
}

/// The same for `services.rs`. What looks at a container only reads, a plan too.
#[test]
fn every_service_command_is_known_here() {
    let commands = [
        "start_service(slug: String) change",
        "stop_service(slug: String) change",
        "start_service_copy(slug: String, n: u32) change",
        "stop_service_copy(slug: String, n: u32) change",
        "get_logs(slug: String, lines: usize) off_worker",
        "get_copy_logs(slug: String, n: u32, lines: usize) off_worker",
        "container_cli(slug: String) off_worker",
        "refresh_deployments() change",
        "enable_isolation() change",
        "plan_service_removal(slug: String) off_worker",
        "remove_service_report(slug: String, delete_data: bool, allow_critical: bool, confirmed: String, check_volumes: Vec<String>, has_plan: bool) change",
        "get_image_updates() off_worker",
        "save_image_updates(mode: String, hour: i32, apps: BTreeMap<String, String>) change",
        "run_image_updates() change",
        "ignore_drift(slug: String) change",
    ];
    let source = include_str!("../src/services.rs");
    assert_eq!(commands_of(source, "here: State<'_, Here>"), commands);
}

/// The same for `activity.rs`. The download of the networks can take minutes and does not hold the
/// app open.
#[test]
fn every_activity_command_is_known_here() {
    let commands = [
        "get_activity(days: i32) off_worker",
        "get_activity_detail(container: String, days: i32) off_worker",
        "set_activity_enabled(on: bool) change",
        "delete_activity_data() change",
        "refresh_activity_networks() off_worker",
    ];
    let source = include_str!("../src/activity.rs");
    assert_eq!(commands_of(source, "here: State<'_, Here>"), commands);
}

/// The same for `usage.rs`.
#[test]
fn every_usage_command_is_known_here() {
    let source = include_str!("../src/usage.rs");
    let commands = ["get_usage(days: i32, container: String) off_worker"];
    assert_eq!(commands_of(source, "here: State<'_, Here>"), commands);
}

/// The same for `secure_vm.rs`. The install changes only what the page shows: the user runs it.
#[test]
fn every_secure_vm_command_is_known_here() {
    let source = include_str!("../src/secure_vm.rs");
    let commands = [
        "secure_vm_status() off_worker",
        "secure_vm_install() change",
        "secure_vm_verify() off_worker",
        "secure_vm_undo_plan() off_worker",
        "secure_vm_undo() change",
        "secure_vm_place(slug: String, r#where: String) change",
        "secure_vm_start() change",
        "secure_vm_stop() change",
    ];
    assert_eq!(commands_of(source, "vm: State<'_, SecureVm>"), commands);
}

/// Without an engine a command answers one word, and the screens turn it into their sentence for a
/// call that is not ready.
#[test]
fn the_screens_know_the_answer_of_a_system_without_a_secure_vm() {
    let window = include_str!("../src/secure_vm.rs");
    let bridge = include_str!("../frontend/src/bridge/app.ts");
    assert!(window.contains(r#"pub const NOT_READY: &str = "not_ready";"#));
    assert!(bridge.contains(r#"const NOT_READY_HERE = "not_ready";"#));
}

/// The commands of a file, each with what the page gives it and the way it takes. `held` is what
/// it gets from Tauri.
fn commands_of(source: &str, held: &str) -> Vec<String> {
    let source = source.replace("\r\n", "\n");
    let (its_name, _) = held.split_once(':').unwrap();
    source
        .split("#[tauri::command]\n")
        .skip(1)
        .map(|command| {
            let command = command.split("\n}\n").next().unwrap();
            let (head, body) = command.split_once(" {\n").unwrap();
            let head = head.strip_prefix("pub async fn ").unwrap();
            let (name, asked) = head.split_once('(').unwrap();
            let asked = asked.split_once(") ->").unwrap().0;
            let asked = asked.replace(held, "").replace("window: WebviewWindow", "");
            let asked = asked.split(',').map(str::trim).filter(|p| !p.is_empty());
            let asked = asked.collect::<Vec<_>>().join(", ");
            let ways = ["off_worker", "change"].into_iter();
            let mut ways = ways.filter(|way| body.contains(&format!("{way}(&{its_name}, ")));
            let way = ways.next().unwrap_or("-");
            assert_eq!(ways.next(), None, "{name}");
            format!("{name}({asked}) {way}")
        })
        .collect()
}

/// `rfd` runs GTK on a thread of its own, beside the one of Tauri.
#[test]
fn the_linux_window_has_no_second_gtk_thread() {
    let tree = |target: &str| {
        let cargo = std::process::Command::new(env!("CARGO"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["tree", "--locked", "--features", "gui", "--prefix", "none"])
            .args(["--format", "{p}", "--target", target])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&cargo.stderr);
        assert!(cargo.status.success(), "{target}: {error}");
        let names = String::from_utf8(cargo.stdout).unwrap();
        let names = names.lines().filter_map(|line| line.split(' ').next());
        names.map(str::to_owned).collect::<Vec<_>>()
    };
    let has = |tree: &[String], name: &str| tree.iter().any(|package| package == name);
    for target in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] {
        let tree = tree(target);
        assert!(has(&tree, "gtk"), "{target}");
        assert!(!has(&tree, "rfd"), "{target}");
    }
    assert!(has(&tree("aarch64-apple-darwin"), "rfd"));
}

/// The news of an update are read when the page says that they are on the screen, and nowhere else:
/// the start is over before the page has drawn anything.
#[test]
fn only_the_page_says_that_the_news_were_read() {
    let window = include_str!("../src/gui.rs");
    let (_, command) = window.split_once("async fn start_note_shown(").unwrap();
    let (command, _) = command.split_once("\n}").unwrap();
    assert_eq!(command.matches("news_are_read(").count(), 1);
    assert_eq!(window.matches("news_are_read(").count(), 1);
}

/// Whether an earlier version keeps this computer because of its Secure VM. On Windows only the
/// folder, the task or the guard tells. On Linux this version manages the VM.
fn has_a_secure_vm(host: &dyn VmHost) -> bool {
    !cfg!(target_os = "linux") && keeps_a_secure_vm(host)
}

fn keeps_a_secure_vm(host: &dyn VmHost) -> bool {
    host.other_system_vm() != Ok(false) || notice(host).is_some()
}

/// The test below expects what the program finds on the real computer, also on a system that no
/// test computer has.
#[test]
fn a_test_computer_with_a_secure_vm_is_known_on_every_system() {
    #[derive(Default)]
    struct Computer {
        folder: Option<&'static str>,
        elsewhere: bool,
        no_answer: bool,
    }
    impl VmHost for Computer {
        fn folder_exists(&self, path: &str) -> Result<bool, String> {
            match self.no_answer {
                true => Err("no access".to_owned()),
                false => Ok(self.folder.is_some_and(|end| path.ends_with(end))),
            }
        }
        fn task_exists(&self, _: &str) -> Result<bool, String> {
            self.folder_exists("")
        }
        fn is_file(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn task_program(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn other_system_vm(&self) -> Result<bool, String> {
            Ok(self.elsewhere)
        }
    }
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("config.json"), r#"{"mode":"lead"}"#).unwrap();
    let with_folder = |folder| Computer {
        folder: Some(folder),
        ..Computer::default()
    };
    let elsewhere = Computer {
        elsewhere: true,
        ..Computer::default()
    };
    let no_answer = Computer {
        no_answer: true,
        ..Computer::default()
    };
    for (what, computer, has) in [
        ("none", Computer::default(), false),
        ("the folder", with_folder(r"ProgramData\CashPilot"), true),
        ("another system", elsewhere, true),
        ("no answer", no_answer, true),
    ] {
        let refused = guard::check(tmp.path(), &computer).is_err();
        assert_eq!(keeps_a_secure_vm(&computer), has, "{what}: the computer");
        assert_eq!(has_a_secure_vm(&computer), refused, "{what}: the test");
    }
}

/// What a setup reads before it replaces an earlier version: the exit code, and the reason in a
/// file as the Windows setup reads it. The folder stays as it was.
#[test]
fn the_question_of_a_setup_has_an_answer_of_its_own() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (app, answer) = (tmp.path().join("My data"), tmp.path().join("answer.txt"));
    std::fs::create_dir(&app).unwrap();
    let ask = |config: &str| {
        let _ = std::fs::remove_file(&answer);
        std::fs::remove_dir_all(&app).unwrap();
        std::fs::create_dir(&app).unwrap();
        let files: &[&str] = if config.is_empty() {
            &[]
        } else {
            &["config.json"]
        };
        for file in files {
            std::fs::write(app.join(file), config).unwrap();
        }
        let out = run(|c| {
            c.args(["--check", "--upgrade", "--answer"])
                .arg(&answer)
                .arg("--data-dir")
                .arg(&app)
        });
        let names = std::fs::read_dir(&app).unwrap();
        let names: Vec<_> = names.map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, files, "something was written");
        let said = String::from_utf8(out.stdout).unwrap();
        // Without a text there is no file, so the setup has nothing to show.
        if !answer.exists() {
            assert_eq!(said, "");
            return (out.status.code(), said);
        }
        let bytes = std::fs::read(&answer).unwrap();
        let units: Vec<u16> = bytes
            .as_chunks()
            .0
            .iter()
            .map(|unit| u16::from_le_bytes(*unit))
            .collect();
        let text = String::from_utf16(&units).unwrap();
        let text = text.strip_prefix('\u{FEFF}').unwrap().to_owned();
        assert_eq!(text.lines().count(), 1);
        // The longest text that the setup can hold.
        assert!(text.encode_utf16().count() < 1024, "{text}");
        assert_eq!(said.trim().replace(['\r', '\n'], " "), text);
        (out.status.code(), text)
    };
    assert_eq!(ask(""), (Some(0), String::new()), "a new computer");
    // The program looks at the real computer, and one with a Secure VM keeps the earlier version.
    let (code, usable) = ask(r#"{"mode":"lead","language":"en"}"#);
    if has_a_secure_vm(&OsVmHost) {
        assert_eq!((code, usable.is_empty()), (Some(3), false));
    } else {
        // Who may change reads first what is missing.
        assert_eq!(code, Some(0));
        assert!(usable.contains("a later 4.0 version"), "{usable}");
    }
    let of_1x = format!(r#"{{"mode":"lead","fleetApiKey":"fixture-{}"}}"#, 7);
    let (code, text) = ask(r#"{"mode":"follower","pairingRevision":"r1"}"#);
    assert_eq!((code, text.is_empty()), (Some(3), false));
    for config in [r#"{"mode":"?"}"#, "{", &of_1x] {
        let (code, text) = ask(config);
        assert_eq!(code, Some(3), "{config}");
        assert!(!text.is_empty(), "{config}");
        // The folder is the reason, also on a computer with a Secure VM.
        assert_ne!(text, usable, "{config}");
    }

    // A service without Docker, on the list of the earlier version. A list that cannot be read is
    // the reason on every computer.
    let list = |text: &str| {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("config.json"), r#"{"mode":"lead"}"#).unwrap();
        std::fs::create_dir(tmp.path().join("native")).unwrap();
        std::fs::write(tmp.path().join("native/state.json"), text).unwrap();
        let out = run(|c| {
            c.args(["--check", "--upgrade", "--data-dir"])
                .arg(tmp.path())
        });
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    let (code, text) = list(r#"{"entries":{"mysterium":{"desired":"stopped"}}}"#);
    assert_eq!(code, Some(3), "{text}");
    let (code, text) = list("{");
    assert_eq!(
        (code, text.contains("state.json")),
        (Some(3), true),
        "{text}"
    );
}

#[test]
fn check_flag_handles_custom_data_dir_with_spaces_and_refuses_1x() {
    let tmp = tempfile::TempDir::new().unwrap();
    let spaced = tmp.path().join("My CashPilot Data");
    std::fs::create_dir_all(&spaced).unwrap();

    // Clean folder -> --check --json exits 0
    let ok = run(|c| c.args(["--check", "--json", "--data-dir"]).arg(&spaced));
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
    let refused = run(|c| c.args(["--check", "--json", "--data-dir"]).arg(&spaced));
    assert_eq!(refused.status.code(), Some(1));
    let parsed_refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(parsed_refused["exitCode"], 1);
}

#[test]
fn uninstall_help_explains_when_the_shared_key_can_be_removed() {
    let help = run(|c| c.args(["--uninstall-cleanup", "--help"]));
    assert!(help.status.success(), "{help:?}");
    let text = String::from_utf8(help.stdout).unwrap();
    for flag in [
        "--data-dir",
        "--answer",
        "--remove-earners",
        "--remove-all-desktop-containers",
        "--remove-account-helper",
        "--delete-data",
    ] {
        assert!(text.contains(flag), "{flag} missing from {text}");
    }
    assert!(text.contains("--delete-shared-keychain"), "{text}");
    assert!(text.contains("same command"), "{text}");
    assert!(text.contains("other data folder"), "{text}");
}

#[test]
fn macvm_and_vm_guard_flags_are_dispatched_before_gui_and_fail_closed() {
    let macvm = run(|c| c.args(["--macvm", "daemon"]));
    assert_eq!(macvm.status.code(), Some(2));
    assert!(macvm.stdout.is_empty());
    let merr = String::from_utf8(macvm.stderr).unwrap();
    if cfg!(target_os = "macos") {
        assert!(is_secure_vm_refusal(&merr), "{merr}");
    } else {
        assert_eq!(merr, "--macvm runs only on macOS\n");
    }

    // Single-dash `-data-dir` must register the process in that custom directory,
    // using the exact same CLI parser as command dispatch.
    let single_dash_dir = tempfile::tempdir().unwrap();
    let check_single = run(|c| {
        c.args(["--check", "--json", "-data-dir"])
            .arg(single_dash_dir.path())
    });
    check(&check_single);
    assert!(
        single_dash_dir
            .path()
            .join(".takeover.run")
            .join("3x-processes.json")
            .exists(),
        "-data-dir must register 3x-processes.json in the custom directory"
    );

    let guard = run(|c| c.args(["--vm-guard", r"C:\ProgramData\CashPilot", "--once", "boot"]));
    assert_eq!(guard.status.code(), Some(2));
    assert!(guard.stdout.is_empty());
    let gerr = String::from_utf8(guard.stderr).unwrap();
    if cfg!(windows) {
        assert!(is_secure_vm_refusal(&gerr), "{gerr}");
    } else {
        assert!(gerr.contains("only supported on Windows"), "{gerr}");
    }

    // Invalid boolean value on --delete-data exits 2 (Minor 7)
    let bad_bool = run(|c| c.args(["--uninstall-cleanup", "--delete-data=bogus"]));
    assert_eq!(bad_bool.status.code(), Some(2));
}

/// Root gets the same refusal of `--macvm` on macOS as everybody else. Build the tests as
/// yourself and start only this one as root, from the folder `rust`:
///
/// ```sh
/// bin=$(cargo test --locked -p cashpilot-desktop --test shell --no-run --message-format=json |
///   jq -r 'select(.target.name == "shell") | .executable // empty')
/// sudo "$bin" --ignored --exact macvm_is_refused_for_root_too
/// ```
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs root"]
fn macvm_is_refused_for_root_too() {
    let user = Command::new("/usr/bin/id").arg("-u").output().unwrap();
    assert_eq!(user.stdout, b"0\n", "start this test as root");
    for role in ["install", "daemon", "remove"] {
        // No version takes this instance name. One that reads the arguments of the role stops
        // there, so this test changes nothing on the computer in any version.
        let out = run(|c| c.args(["--macvm", role, "--instance", "Bad_Slug"]));
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(is_secure_vm_refusal(&error), "{role}: {error}");
        assert_eq!(out.status.code(), Some(2), "{role}");
        assert!(out.stdout.is_empty(), "{role}");
    }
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
        let out = run(|c| {
            c.args(&args)
                .env("CASHPILOT_DESKTOP_DATA_DIR", folder.path())
        });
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
        let out = run(|c| c.args(&args).env(var, bad));
        assert_eq!(out.status.code(), Some(1), "{code}");
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{code}: no JSON report ({e}): {out:?}"));
        assert_eq!(report["exitCode"], 1, "{report}");
        assert_eq!(report["findings"][0]["level"], "refuse", "{report}");
        assert_eq!(report["findings"][0]["code"], code, "{report}");

        let text_args: Vec<_> = args.iter().filter(|a| *a != "--json").collect();
        let text = run(|c| c.args(&text_args).env(var, bad));
        assert_eq!(text.status.code(), Some(1), "{code}");
        assert!(text.stdout.is_empty(), "{code}");
        assert!(
            String::from_utf8_lossy(&text.stderr).contains("not valid Unicode"),
            "{code}"
        );
    }
}

/// Another process of this app starts the program of a service through this flag. Whoever else uses
/// it gets a refusal before anything happens: no window, no lock, no folder and no note. It does
/// not wait for an open window either.
#[test]
fn the_flag_that_starts_a_program_is_only_for_this_app() {
    use cashpilot_desktop_runtime::turn::WorkTurn;
    let home = tempfile::tempdir().unwrap();
    let app = home.path().join("app");
    let refused = |args: &[&str], why: &str| {
        let output = run(|command| {
            for name in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
                command.env(name, home.path());
            }
            command.env("CASHPILOT_DESKTOP_DATA_DIR", &app).args(args)
        });
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(2), "{error}");
        assert!(output.stdout.is_empty());
        assert!(error.contains(why), "{error}");
        assert_eq!(error.lines().count(), 1, "{error}");
    };
    let cases = [
        (&["--native-gate"][..], "refusing --native-gate"),
        (&["--native-gate", "more"], "unexpected arguments"),
    ];
    for (args, why) in cases {
        refused(args, why);
    }
    let left = std::fs::read_dir(home.path()).unwrap().count();
    assert_eq!(left, 0, "it wrote something");

    std::fs::create_dir(&app).unwrap();
    let window = WorkTurn::for_window(&app, Duration::ZERO, &|| false).unwrap();
    let files = || {
        let all = std::fs::read_dir(&app).unwrap().map(Result::unwrap);
        let mut all: Vec<_> = all
            .map(|f| (f.file_name(), f.metadata().unwrap().len()))
            .collect();
        all.sort();
        all
    };
    let before = files();
    for (args, why) in cases {
        refused(args, why);
    }
    assert_eq!(files(), before);
    drop(window);
}
