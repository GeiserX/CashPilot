use cashpilot_desktop_app::{FakeFirewall, Firewall, FirewallError, FirewallRuleGuard};
use cashpilot_desktop_firewall::{
    FirewallCleanupStatus, FirewallStatus, OsFirewall, PRIVATE_SUBNETS, SERVER_COMMANDS_RULE_ID,
    ServerCommandsFirewall, WORKER_API_PORT, file_lock, linux, macos, same_program,
    server_commands_rule_name, server_commands_rule_spec, windows,
};
use cashpilot_desktop_runtime::config::{PAIRING_FILE, Pairing};
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn write_pairing(dir: &Path, pairing: &Pairing) {
    let raw = serde_json::to_vec(pairing).unwrap();
    fs::write(dir.join(PAIRING_FILE), raw).unwrap();
}

fn read_pairing(dir: &Path) -> Pairing {
    let raw = fs::read_to_string(dir.join(PAIRING_FILE)).unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// Bug-shaped test: PowerShell treats Unicode curly quotes (U+2018..=U+201B) as string
/// terminators inside single-quoted literals. Without doubling them, a Windows user path
/// like `C:\Users\O’Brien\CashPilot.exe` breaks out of the literal and injects script text.
#[test]
fn ps_literal_escapes_ascii_and_unicode_curly_quotes() {
    assert_eq!(windows::ps_literal("plain"), "'plain'");
    assert_eq!(windows::ps_literal("a'b"), "'a''b'");
    assert_eq!(
        windows::ps_literal("C:\\Users\\O\u{2019}Brien\\CashPilot.exe"),
        "'C:\\Users\\O\u{2019}\u{2019}Brien\\CashPilot.exe'"
    );
    assert_eq!(
        windows::ps_literal("\u{2018}\u{2019}\u{201A}\u{201B}"),
        "'\u{2018}\u{2018}\u{2019}\u{2019}\u{201A}\u{201A}\u{201B}\u{201B}'"
    );
}

#[test]
fn windows_add_and_guarded_scripts_include_block_cleanup_and_revision_check() {
    let spec = server_commands_rule_spec("C:\\Program Files\\CashPilot\\cashpilot.exe");
    let script = windows::add_rule_script(&spec);
    assert!(script.contains("Test-CoversPort"));
    assert!(script.contains("Remove-NetFirewallRule"));
    assert!(script.contains(SERVER_COMMANDS_RULE_ID));
    assert!(script.contains(&format!("-LocalPort {WORKER_API_PORT}")));
    for subnet in PRIVATE_SUBNETS {
        assert!(script.contains(subnet), "missing subnet {subnet}");
    }

    let guard = FirewallRuleGuard {
        pairing_path: Path::new("C:\\Users\\O\u{2019}Brien\\pairing.json").to_path_buf(),
        pairing_revision: "rev-42".to_owned(),
    };
    let guarded = windows::guarded_script(&script, &guard, Some(&spec.program));
    assert!(guarded.contains("$pending.revision -cne 'rev-42'"));
    assert!(guarded.contains("$pending.firewallProgram -eq"));
    assert!(guarded.contains("O\u{2019}\u{2019}Brien"));

    let remove = windows::remove_rule_script(SERVER_COMMANDS_RULE_ID);
    let guarded_rm = windows::guarded_script(&remove, &guard, None);
    assert!(guarded_rm.contains("$pending.removeFirewall -eq $true"));
}

/// Bug-shaped test: a disabled or edited Windows Firewall rule (wrong port, wrong profile,
/// or broadened remote subnets) is still `found = true` (so Leave removes it), but must
/// clear `program` so `status_for` reports `Different` rather than `Ready`.
#[test]
fn windows_parse_named_rule_json_clears_program_on_scope_mismatch() {
    let valid = serde_json::json!({
        "Found": true,
        "Program": "C:\\CashPilot\\cashpilot.exe",
        "Enabled": "True",
        "Direction": "Inbound",
        "Action": "Allow",
        "Profile": "Private",
        "Port": "8086",
        "Protocol": "TCP",
        "Remote": [
            "10.0.0.0/255.0.0.0",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "100.64.0.0/10",
            "fc00::/7"
        ]
    })
    .to_string();
    let st = windows::parse_named_rule_json(&valid, Some(WORKER_API_PORT), Some(PRIVATE_SUBNETS))
        .unwrap();
    assert!(st.found);
    assert_eq!(st.program, "C:\\CashPilot\\cashpilot.exe");

    // Broadened to Public profile -> found stays true, program cleared.
    let widened = valid.replace("\"Private\"", "\"Public\"");
    let st2 =
        windows::parse_named_rule_json(&widened, Some(WORKER_API_PORT), Some(PRIVATE_SUBNETS))
            .unwrap();
    assert!(st2.found);
    assert!(st2.program.is_empty());
    // Whose rule it is is still known.
    assert_eq!(st2.made_for, "C:\\CashPilot\\cashpilot.exe");

    // Wrong subnet -> found stays true, program cleared.
    let any_remote = valid.replace("10.0.0.0/255.0.0.0", "0.0.0.0/0");
    let st3 =
        windows::parse_named_rule_json(&any_remote, Some(WORKER_API_PORT), Some(PRIVATE_SUBNETS))
            .unwrap();
    assert!(st3.found);
    assert!(st3.program.is_empty());
}

#[test]
fn macos_and_linux_parsers_and_builders_work_cross_platform() {
    let mac_out = "\
ALF: total number of apps = 1
1 : /Applications/CashPilot.app/Contents/MacOS/CashPilot
 \t(Allow incoming connections)
";
    let mac_st = macos::parse_listapps_output(
        mac_out,
        "/Applications/CashPilot.app/Contents/MacOS/CashPilot",
    );
    assert!(mac_st.found);
    assert_eq!(mac_st.action, "Allow");
    assert_eq!(
        macos::allow_app_args("/app/cp"),
        vec!["--add", "/app/cp", "--unblockapp", "/app/cp"]
    );
    assert_eq!(
        macos::remove_app_args("/app/cp"),
        vec!["--remove", "/app/cp"]
    );

    let spec = server_commands_rule_spec("/usr/bin/cashpilot");
    let nft_rules = linux::build_nft_rule_args(&spec).unwrap();
    for nft_args in &nft_rules {
        assert!(nft_args.contains(&"8086".to_owned()));
        assert!(nft_args.iter().any(|a| a.contains("cashpilot:")));
    }

    let chain = format!(
        "table inet cashpilot {{\n  chain input {{\n    tcp dport 8086 accept comment \"{}\" # handle 17\n  }}\n}}\n",
        linux::nft_comment(SERVER_COMMANDS_RULE_ID)
    );
    let linux_st = linux::parse_nft_chain_output(&chain, SERVER_COMMANDS_RULE_ID);
    assert!(linux_st.found);
    assert_eq!(linux_st.action, "Allow");
    assert_eq!(
        linux::parse_nft_handles(&chain, SERVER_COMMANDS_RULE_ID),
        vec!["17".to_owned()]
    );

    // OsFirewall compiles and reports rule_needed == cfg!(target_os = "windows").
    let os_fw = OsFirewall;
    assert_eq!(os_fw.rule_needed(), cfg!(target_os = "windows"));
}

#[test]
fn same_program_is_case_insensitive_and_normalizes_separators() {
    assert!(same_program(
        "C:\\Program Files\\CashPilot\\cashpilot.exe",
        "c:/program files/cashpilot/./cashpilot.exe"
    ));
    assert!(!same_program("", "C:\\cashpilot.exe"));
    assert!(!same_program("C:\\a.exe", "C:\\b.exe"));
}

/// F09: AllowServerCommandsThroughFirewall sets firewall_program before elevation,
/// installs the rule via FakeFirewall with the pairing guard, and confirms Ready.
#[tokio::test]
async fn f09_allow_server_commands_through_firewall_succeeds_and_confirms() {
    let dir = TempDir::new().unwrap();
    let pairing = Pairing {
        revision: "rev-1".to_owned(),
        server_url: "https://hub.example".to_owned(),
        suspended: false,
        alternate: false,
        firewall_program: String::new(),
        remove_firewall: false,
    };
    write_pairing(dir.path(), &pairing);

    let fake = FakeFirewall::new(true);
    let prog = "C:\\Program Files\\CashPilot\\cashpilot.exe";
    let fw = ServerCommandsFirewall::new(dir.path(), &fake, prog);
    let cancel = CancellationToken::new();

    // Before allow: Absent.
    assert_eq!(
        fw.status_for(&pairing, cancel.clone()).await,
        FirewallStatus::Absent
    );

    // Without worker key -> refused.
    let err = fw
        .allow_through_firewall(false, cancel.clone())
        .await
        .unwrap_err();
    assert!(err.contains("join"), "unexpected error: {err}");

    // With worker key -> succeeds and persists firewall_program.
    fw.allow_through_firewall(true, cancel.clone())
        .await
        .unwrap();
    let updated = read_pairing(dir.path());
    assert_eq!(updated.firewall_program, prog);
    assert_eq!(
        fw.status_for(&updated, cancel.clone()).await,
        FirewallStatus::Ready
    );
    assert!(
        fake.calls()
            .iter()
            .any(|c| c == &format!("ensure_rule:{SERVER_COMMANDS_RULE_ID}:rev=rev-1"))
    );
    assert_eq!(
        server_commands_rule_name(),
        "CashPilot: server commands (TCP 8086)"
    );
}

/// F09 bug-shaped test: UAC cancel or elevation failure returns an error and does not
/// report Ready.
#[tokio::test]
async fn f09_allow_fails_on_elevation_cancel() {
    let dir = TempDir::new().unwrap();
    write_pairing(
        dir.path(),
        &Pairing {
            revision: "rev-2".to_owned(),
            server_url: "https://hub.example".to_owned(),
            ..Pairing::default()
        },
    );
    let fake = FakeFirewall::new(true);
    fake.set_failure(Some(FirewallError::ElevationCancelled(
        "user clicked No".to_owned(),
    )));
    let fw = ServerCommandsFirewall::new(dir.path(), &fake, "C:\\cp.exe");
    let err = fw
        .allow_through_firewall(true, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(err.contains("elevation cancelled"), "unexpected: {err}");
}

/// F10: RetryServerCommandsFirewallRemoval removes the rule and clears `remove_firewall`
/// only when the rule is confirmed absent; if removal fails, `remove_firewall` stays true.
#[tokio::test]
async fn f10_retry_firewall_removal_clears_flag_only_when_absent() {
    let dir = TempDir::new().unwrap();
    let prog = "C:\\cp.exe";
    let fake = FakeFirewall::new(true);
    let cancel = CancellationToken::new();

    // Install a rule first.
    fake.ensure_rule(&server_commands_rule_spec(prog), None, cancel.clone())
        .await
        .unwrap();

    write_pairing(
        dir.path(),
        &Pairing {
            revision: "rev-leave".to_owned(),
            server_url: String::new(),
            remove_firewall: true,
            ..Pairing::default()
        },
    );
    let fw = ServerCommandsFirewall::new(dir.path(), &fake, prog);

    // Cleanup status reports Pending while rule is present.
    assert_eq!(
        fw.cleanup_status(cancel.clone()).await,
        FirewallCleanupStatus::Pending
    );

    // Failed removal leaves remove_firewall = true.
    fake.set_failure(Some(FirewallError::ElevationCancelled("No".to_owned())));
    assert!(
        fw.remove_rule_for_leave(false, cancel.clone())
            .await
            .is_err()
    );
    assert!(read_pairing(dir.path()).remove_firewall);

    // Succeeding removal clears remove_firewall = false.
    fake.set_failure(None);
    fw.remove_rule_for_leave(false, cancel.clone())
        .await
        .unwrap();
    assert!(!read_pairing(dir.path()).remove_firewall);
    assert_eq!(fw.cleanup_status(cancel).await, FirewallCleanupStatus::None);
}

/// A rule is ours for this program, and for an earlier copy of the app in any folder.
#[test]
fn a_rule_is_only_ours_for_a_copy_of_this_app() {
    use cashpilot_desktop_firewall::is_this_app;
    let own = r"C:\Users\me\AppData\Local\CashPilotClub Desktop\CashPilot Desktop.exe";
    for program in [
        own,
        r"C:\Users\me\AppData\Local\Programs\CashPilot Desktop\CashPilot Desktop.exe",
        r"c:\users\me\appdata\local\programs\cashpilot desktop\cashpilot desktop.EXE",
        r"D:\Downloads\CashPilot-Desktop-windows-amd64.exe",
        r"D:\Downloads\CashPilot-Desktop-windows-arm64 (1).exe",
    ] {
        assert!(is_this_app(program, own), "{program}");
    }
    for program in [
        "",
        "Any",
        r"C:\CashPilot Desktop.exe\other.exe",
        r"C:\Tools\CashPilot Desktop.exe.exe",
        r"C:\Tools\not CashPilot Desktop.exe",
        r"C:\Tools\CashPilot-Desktop-windows-amd64.msi",
    ] {
        assert!(!is_this_app(program, own), "{program}");
    }
    assert!(is_this_app(r"D:\mine.exe", r"d:\MINE.exe"));
}

/// F33: Startup firewall recovery detects a leftover rule in lead mode with no pairing
/// revision and publishes a removal revision; also clears `remove_firewall` if the rule
/// was already removed externally.
#[tokio::test]
async fn f33_recover_server_commands_firewall_at_start() {
    let dir = TempDir::new().unwrap();
    let fake = FakeFirewall::new(true);
    let cancel = CancellationToken::new();
    let fw = ServerCommandsFirewall::new(dir.path(), &fake, "C:\\cp.exe");

    // Leftover rule with no pairing.json in lead mode -> publishes removal revision.
    fake.ensure_rule(
        &server_commands_rule_spec("C:\\cp.exe"),
        None,
        cancel.clone(),
    )
    .await
    .unwrap();
    fw.recover_at_start(true, cancel.clone()).await.unwrap();
    let published = read_pairing(dir.path());
    assert!(!published.revision.is_empty());
    assert!(published.remove_firewall);

    // M5: config.json must carry the matching pairingRevision marker so PairingStore
    // never treats the removal revision as superseded.
    let cfg_raw = fs::read_to_string(dir.path().join("config.json")).unwrap();
    let cfg_val: serde_json::Value = serde_json::from_str(&cfg_raw).unwrap();
    assert_eq!(
        cfg_val.get("pairingRevision").and_then(|v| v.as_str()),
        Some(published.revision.as_str())
    );
    assert_eq!(cfg_val.get("mode").and_then(|v| v.as_str()), Some("lead"));

    // Now remove the rule externally; next recovery clears remove_firewall.
    fake.remove_rule(SERVER_COMMANDS_RULE_ID, None, cancel.clone())
        .await
        .unwrap();
    fw.recover_at_start(true, cancel).await.unwrap();
    let cleared = read_pairing(dir.path());
    assert!(!cleared.remove_firewall);
}

/// M3: write_private_atomic creates a 0600 file on Unix, uses unique temp filenames,
/// and leaves no stray temp files behind.
#[test]
fn m3_write_private_atomic_enforces_mode_and_cleans_up() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("secret.json");
    cashpilot_desktop_firewall::fs_atomic::write_private_atomic(&target, b"{\"ok\":true}").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"{\"ok\":true}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "private file must be 0600, got {mode:o}");
    }

    let entries: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["secret.json".to_owned()]);
}

/// This writer saves `config.json` too. What the app could not read again stays unsaved.
#[test]
fn a_file_over_the_limit_leaves_the_old_one() {
    use cashpilot_desktop_firewall::fs_atomic::write_private_atomic;
    use cashpilot_desktop_runtime::crypto::REGULAR_FILE_LIMIT;
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("config.json");
    write_private_atomic(&target, b"{}").unwrap();
    let too_large = vec![b' '; REGULAR_FILE_LIMIT as usize + 1];
    let why = write_private_atomic(&target, &too_large).unwrap_err();
    assert_eq!(why.kind(), std::io::ErrorKind::FileTooLarge);
    assert_eq!(fs::read(&target).unwrap(), b"{}");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    write_private_atomic(&target, &too_large[1..]).unwrap();
}

/// M4: elevated_args wraps scripts in the UAC runas launcher when not elevated,
/// passes -EncodedCommand directly when already elevated, and enforces MAX_COMMAND_LINE.
#[test]
fn m4_windows_elevated_args_wraps_with_runas_when_not_elevated() {
    let direct = windows::elevated_args("exit 0", true).unwrap();
    assert_eq!(direct[0], "-EncodedCommand");
    assert_eq!(direct[1], windows::ps_encode("exit 0"));

    let uac = windows::elevated_args("exit 0", false).unwrap();
    assert_eq!(uac[0], "-Command");
    assert!(uac[1].contains("$si.Verb = 'runas'"));
    assert!(uac[1].contains("$e.NativeErrorCode"));
    assert!(uac[1].contains(&windows::ps_encode("exit 0")));
    // A command (`Verb-Noun`) makes PowerShell look through its modules before the prompt.
    let command = uac[1]
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .find(|word| word.trim_matches('-').contains('-'));
    assert_eq!(command, None);

    // Oversized script exceeding CreateProcess 32767 UTF-16 limit is refused.
    let huge = "a".repeat(20_000);
    assert!(windows::elevated_args(&huge, false).is_err());
}

/// A user folder with an accent, and with a letter that no code page of Western Europe has.
#[cfg(windows)]
const ACCENTS: &str = "C:\\Users\\Bego\u{f1}a \u{141}ukasz\\CashPilot\\cashpilot.exe";

/// Without its first line PowerShell writes in the code page of the computer, and the path of a
/// rule comes back as another one.
#[cfg(windows)]
#[test]
fn windows_a_path_with_accents_comes_back_as_it_is() {
    let path = windows::ps_literal(ACCENTS);
    let read = windows::run_script(&format!(
        "@{{ Program = {path} }} | ConvertTo-Json -Compress"
    ));
    let read: serde_json::Value = serde_json::from_str(&read.unwrap()).unwrap();
    assert_eq!(read["Program"], ACCENTS);
}

/// The same for what a script says when it fails.
#[cfg(windows)]
#[test]
fn windows_an_error_with_accents_comes_back_as_it_is() {
    let path = windows::ps_literal(ACCENTS);
    let failed = windows::run_script(&format!("[Console]::Error.WriteLine({path}); exit 3"));
    let failed = failed.unwrap_err().to_string();
    assert!(failed.contains(ACCENTS), "{failed}");
}

/// The same in the direct run of an administrator, which GitHub's computers are.
#[cfg(windows)]
#[test]
fn windows_an_admin_script_with_accents_comes_back_as_it_is() {
    let me =
        "[Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()";
    let admin = windows::run_script(&format!(
        "({me}).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)"
    ));
    if admin.unwrap().trim() != "True" {
        eprintln!("not an administrator, and a test must not ask for it");
        return;
    }
    let path = windows::ps_literal(ACCENTS);
    let read = windows::run_script_as_admin(&format!("[Console]::Out.Write({path})"));
    assert_eq!(read.unwrap(), ACCENTS);
}

/// Every text that is read back begins with the line that asks for UTF-8.
#[test]
fn windows_scripts_ask_for_utf8_first() {
    let first = |script: &str| script.starts_with(windows::UTF8_OUTPUT);
    assert!(first(&windows::in_utf8("exit 0")));
    assert!(first(&windows::elevated_launcher("AAAA")));
    let rule = windows::named_firewall_rule_script(SERVER_COMMANDS_RULE_ID);
    assert!(rule.contains(windows::UTF8_OUTPUT));
}

/// m4: Linux nft builder rejects invalid protocols and injected subnet tokens.
#[test]
fn m4_linux_nft_builder_rejects_injection_tokens() {
    let mut bad_proto = server_commands_rule_spec("/usr/bin/cashpilot");
    bad_proto.protocol = "tcp; flush ruleset".to_owned();
    assert!(linux::build_nft_rule_args(&bad_proto).is_err());

    let mut bad_subnet = server_commands_rule_spec("/usr/bin/cashpilot");
    bad_subnet.remote_subnets = vec!["10.0.0.0/8 }; flush ruleset #".to_owned()];
    assert!(linux::build_nft_rule_args(&bad_subnet).is_err());

    let mut v6_only = server_commands_rule_spec("/usr/bin/cashpilot");
    v6_only.remote_subnets = vec!["fc00::/7".to_owned()];
    let rules = linux::build_nft_rule_args(&v6_only).unwrap();
    assert_eq!(rules.len(), 1);
    assert!(rules[0].contains(&"ip6".to_owned()));
}

/// M-F: without a publisher, the removal revision still marks config.json the way Go
/// `markPairing` does (`internal/config/pairing.go:153-183`): it waits for
/// `config.json.lock`, reloads the file, and keeps every field it does not own.
#[tokio::test(flavor = "multi_thread")]
async fn mf_removal_publish_waits_for_config_lock_and_keeps_other_fields() {
    use std::fs::OpenOptions;
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.json");
    fs::write(&cfg_path, br#"{"mode":"lead","hostnamePrefix":"keep-me"}"#).unwrap();
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.path().join("config.json.lock"))
        .unwrap();
    lock.lock().unwrap();
    let path = dir.path().to_path_buf();
    let task = tokio::spawn(async move {
        let fake = FakeFirewall::new(true);
        fake.ensure_rule(
            &server_commands_rule_spec("C:\\cp.exe"),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let fw = ServerCommandsFirewall::new(&path, &fake, "C:\\cp.exe");
        fw.recover_at_start(true, CancellationToken::new()).await
    });
    // Wait until recovery has really tried config.json.lock and found it held, so the
    // assertions below run while it waits, never before it started.
    let lock_path = dir.path().join("config.json.lock");
    let waited = std::time::Instant::now();
    while file_lock::contested::count(&lock_path) == 0 {
        assert!(
            waited.elapsed() < std::time::Duration::from_secs(5),
            "recovery never tried config.json.lock while it was held"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // Another writer (the window) changes config.json while it holds the lock.
    fs::write(
        &cfg_path,
        br#"{"mode":"lead","hostnamePrefix":"keep-me","language":"es"}"#,
    )
    .unwrap();
    assert!(
        !dir.path().join(PAIRING_FILE).exists(),
        "nothing is published while config.json.lock is held"
    );
    lock.unlock().unwrap();
    task.await.unwrap().unwrap();
    let cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    let published = read_pairing(dir.path());
    assert_eq!(cfg["pairingRevision"], published.revision.as_str());
    assert!(
        cfg.get("upstreamUrl").is_none(),
        "Go omits an empty upstreamUrl"
    );
    assert_eq!(cfg["mode"], "lead");
    assert_eq!(cfg["hostnamePrefix"], "keep-me");
    assert_eq!(
        cfg["language"], "es",
        "the reload keeps the other writer's change"
    );
    assert!(published.alternate);
    assert!(published.remove_firewall);
}

/// M-F: a config.json that cannot be parsed stops the publication before anything is
/// written (Go `markPairing`: "A file that cannot be read or parsed stops the
/// publication").
#[tokio::test]
async fn mf_unreadable_config_stops_the_removal_publish() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("config.json"), b"{not json").unwrap();
    // A legacy prompt record: the stopped publication must not retire it either.
    let prompt = dir.path().join("server-commands-firewall.json");
    fs::write(&prompt, br#"{"asked":true}"#).unwrap();
    let fake = FakeFirewall::new(true);
    let cancel = CancellationToken::new();
    fake.ensure_rule(
        &server_commands_rule_spec("C:\\cp.exe"),
        None,
        cancel.clone(),
    )
    .await
    .unwrap();
    let fw = ServerCommandsFirewall::new(dir.path(), &fake, "C:\\cp.exe");
    assert!(fw.recover_at_start(true, cancel).await.is_err());
    assert_eq!(
        fs::read(dir.path().join("config.json")).unwrap(),
        b"{not json"
    );
    assert!(!dir.path().join(PAIRING_FILE).exists());
    assert_eq!(
        fs::read(&prompt).unwrap(),
        br#"{"asked":true}"#,
        "the stopped publication changed the legacy prompt record"
    );
}

/// m-i: on Windows, read back the DACL that `write_private_atomic` leaves on the file:
/// protected (no inherited ACEs), one ACE, which allows FILE_ALL_ACCESS to the current
/// user only (`D:P(A;;FA;;;<SID>)`). Overwriting a file another writer left with an
/// inherited DACL gives the same result. A plain `fs::write` in the same folder is the
/// control: the check must refuse its inherited DACL.
#[cfg(windows)]
mod windows_dacl {
    use std::fs;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;
    use tempfile::TempDir;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
        GetSecurityDescriptorControl, GetTokenInformation, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// `ACCESS_ALLOWED_ACE_TYPE` (winnt.h); windows-sys keeps it in a module this crate
    /// does not enable.
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

    /// The current process's user SID, as the `TOKEN_USER` buffer that holds it.
    fn token_user() -> Vec<u8> {
        unsafe {
            let mut token = ptr::null_mut();
            assert_ne!(
                OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
                0
            );
            let mut needed = 0u32;
            GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
            assert!(needed > 0);
            let mut buf = vec![0u8; needed as usize];
            let ok = GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            );
            CloseHandle(token);
            assert_ne!(ok, 0);
            buf
        }
    }

    /// Why the DACL of `path` is not `D:P(A;;FA;;;<current user>)`, or `None` when it is.
    fn dacl_problem(path: &Path) -> Option<String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let user = token_user();
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let err = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(err, 0, "GetNamedSecurityInfoW failed with {err}");
        let problem = check_dacl(sd, dacl, &user);
        unsafe { LocalFree(sd.cast()) };
        problem
    }

    fn check_dacl(sd: PSECURITY_DESCRIPTOR, dacl: *mut ACL, user: &[u8]) -> Option<String> {
        // A `Vec<u8>` is only byte aligned, and `TOKEN_USER` holds a pointer: read it
        // unaligned. The SID it points at lives later in the same buffer.
        let user_sid = unsafe { ptr::read_unaligned(user.as_ptr().cast::<TOKEN_USER>()) }
            .User
            .Sid;
        let mut control = 0u16;
        let mut revision = 0u32;
        if unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) } == 0 {
            return Some("no security descriptor control".to_owned());
        }
        if control & SE_DACL_PROTECTED == 0 {
            return Some("the DACL is not protected: it inherits ACEs".to_owned());
        }
        if dacl.is_null() {
            return Some("no DACL: everyone has full access".to_owned());
        }
        let mut info = ACL_SIZE_INFORMATION::default();
        let ok = unsafe {
            GetAclInformation(
                dacl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok == 0 {
            return Some("GetAclInformation failed".to_owned());
        }
        if info.AceCount != 1 {
            return Some(format!("{} ACEs, not 1", info.AceCount));
        }
        let mut ace: *mut core::ffi::c_void = ptr::null_mut();
        if unsafe { GetAce(dacl, 0, &mut ace) } == 0 {
            return Some("GetAce failed".to_owned());
        }
        let ace = unsafe { &*(ace.cast::<ACCESS_ALLOWED_ACE>()) };
        if ace.Header.AceType != ACCESS_ALLOWED_ACE_TYPE {
            return Some(format!("ACE type {}, not allowed", ace.Header.AceType));
        }
        if ace.Mask != FILE_ALL_ACCESS {
            return Some(format!("mask {:#x}, not FILE_ALL_ACCESS", ace.Mask));
        }
        let ace_sid = (&ace.SidStart as *const u32).cast_mut().cast();
        if unsafe { EqualSid(ace_sid, user_sid) } == 0 {
            return Some("the ACE is not for the current user".to_owned());
        }
        None
    }

    #[test]
    fn mi_private_file_dacl_is_owner_only_and_protected() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("secret.json");
        cashpilot_desktop_firewall::fs_atomic::write_private_atomic(&target, b"{}").unwrap();
        assert_eq!(dacl_problem(&target), None);

        // A file another writer left behind, with the folder's inherited DACL.
        let loose = dir.path().join("loose.json");
        fs::write(&loose, b"{}").unwrap();
        assert!(
            dacl_problem(&loose).is_some(),
            "control: an inherited DACL must fail the check"
        );
        cashpilot_desktop_firewall::fs_atomic::write_private_atomic(&loose, b"{\"new\":1}")
            .unwrap();
        assert_eq!(fs::read(&loose).unwrap(), b"{\"new\":1}");
        assert_eq!(dacl_problem(&loose), None);
    }
}

/// An nft rule's verdict decides Allow or Block, never its comment: the comment of a
/// rule whose ID contains "drop" must not make an accept rule read as a block.
#[test]
fn linux_nft_reads_the_verdict_not_the_comment() {
    let id = "backup-drop";
    let comment = linux::nft_comment(id);
    let accept = format!("    tcp dport 9000 accept comment \"{comment}\" # handle 4\n");
    let state = linux::parse_nft_chain_output(&accept, id);
    assert!(state.found);
    assert_eq!(state.action, "Allow", "{accept}");
    for verdict in ["drop", "reject"] {
        let block = format!("    tcp dport 9000 {verdict} comment \"{comment}\" # handle 5\n");
        assert_eq!(
            linux::parse_nft_chain_output(&block, id).action,
            "Block",
            "{block}"
        );
    }
}

/// The server-commands spec lists IPv4 subnets and `fc00::/7`. nft takes one family
/// per rule, so the builder returns an `ip` rule and an `ip6` rule, and drops neither.
#[test]
fn linux_nft_mixed_subnets_get_one_rule_per_family() {
    let rules = linux::build_nft_rule_args(&server_commands_rule_spec("/usr/bin/cp")).unwrap();
    assert_eq!(rules.len(), 2, "{rules:?}");
    let v4 = &rules[0];
    let v6 = &rules[1];
    assert_eq!(&v4[5..7], ["ip", "saddr"]);
    assert_eq!(
        v4[7],
        "{ 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10 }"
    );
    assert_eq!(&v6[5..7], ["ip6", "saddr"]);
    assert_eq!(v6[7], "{ fc00::/7 }");

    let mut v4_only = server_commands_rule_spec("/usr/bin/cp");
    v4_only.remote_subnets = vec!["10.0.0.0/8".to_owned()];
    assert_eq!(linux::build_nft_rule_args(&v4_only).unwrap().len(), 1);
    let mut any_source = server_commands_rule_spec("/usr/bin/cp");
    any_source.remote_subnets.clear();
    let rules = linux::build_nft_rule_args(&any_source).unwrap();
    assert_eq!(rules.len(), 1);
    assert!(!rules[0].iter().any(|a| a == "saddr"));
}

/// Go `namedFirewallRuleScript` (`internal/runtime/firewall.go:205-217`) lists the
/// persistent rules under `$ErrorActionPreference = 'Stop'`, so a failed lookup ends
/// the script with an error and the pending removal stays. A lookup that hides its
/// error prints `Found = false` and clears the removal while the rule stays open.
#[test]
fn windows_rule_inspection_fails_when_the_lookup_fails() {
    let script = windows::named_firewall_rule_script(SERVER_COMMANDS_RULE_ID);
    assert!(script.starts_with("$ErrorActionPreference = 'Stop'"));
    assert!(
        !script.contains("-ErrorAction SilentlyContinue"),
        "a failed lookup must not read as an absent rule:\n{script}"
    );
    assert!(script.contains(
        "Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object { $_.Name -eq 'CashPilot.Desktop.ServerCommands' }"
    ));
}

/// A cancelled or timed-out helper process is killed before the call returns (Go
/// `exec.CommandContext`). Otherwise a firewall change could still land after the
/// caller was told it was cancelled.
#[cfg(unix)]
#[tokio::test]
async fn a_cancelled_helper_process_is_stopped() {
    use cashpilot_desktop_firewall::process::run_to_output;
    let dir = TempDir::new().unwrap();
    let marker = dir.path().join("ran-on");
    let pid_file = dir.path().join("pid");
    for timeout in [None, Some(std::time::Duration::from_millis(200))] {
        let _ = fs::remove_file(&marker);
        let _ = fs::remove_file(&pid_file);
        let mut cmd = tokio::process::Command::new("/bin/sh");
        // The paths go in as arguments, so a quote in them cannot break the script.
        cmd.arg("-c")
            .arg("echo $$ > \"$2\"; sleep 1; touch \"$1\"")
            .arg("sh")
            .arg(&marker)
            .arg(&pid_file);
        let cancel = CancellationToken::new();
        if timeout.is_none() {
            let c = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                c.cancel();
            });
        }
        let res = run_to_output(cmd, "sh", timeout, cancel).await;
        match timeout {
            None => assert_eq!(res.unwrap_err(), FirewallError::Cancelled),
            // The limit as given, not cut to whole seconds ("0s").
            Some(_) => assert_eq!(
                res.unwrap_err(),
                FirewallError::Failed("sh timed out after 200ms".to_owned())
            ),
        }
        // Reaped when the call returned: the process is gone, not even a zombie, so
        // a signal to its ID finds nothing.
        let pid = fs::read_to_string(&pid_file).unwrap().trim().to_owned();
        let alive = std::process::Command::new("/bin/kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(
            !alive,
            "process {pid} was not reaped before the call returned"
        );
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(
            !marker.exists(),
            "the process kept running after the call returned (timeout {timeout:?})"
        );
    }
    let mut ok = tokio::process::Command::new("/bin/sh");
    ok.arg("-c").arg("printf hi; printf err >&2");
    let out = run_to_output(ok, "sh", None, CancellationToken::new())
        .await
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"hi");
    assert_eq!(out.stderr, b"err");
}

/// A recovery whose firewall read was cancelled learned nothing about the rule, so it
/// publishes nothing: no removal revision, no config.json change.
#[tokio::test]
async fn a_cancelled_recovery_publishes_nothing() {
    let dir = TempDir::new().unwrap();
    let cfg = br#"{"mode":"lead"}"#;
    fs::write(dir.path().join("config.json"), cfg).unwrap();
    let fake = FakeFirewall::new(true);
    fake.set_failure(Some(FirewallError::Cancelled));
    let cancel = CancellationToken::new();
    cancel.cancel();
    let fw = ServerCommandsFirewall::new(dir.path(), &fake, "C:\\cp.exe");
    let _ = fw.recover_at_start(true, cancel).await;
    assert!(
        !dir.path().join(PAIRING_FILE).exists(),
        "a cancelled recovery published a removal revision"
    );
    assert_eq!(fs::read(dir.path().join("config.json")).unwrap(), cfg);
}

/// A firewall that answers a read only after yielding to the executor.
struct YieldingFirewall;

impl Firewall for YieldingFirewall {
    fn rule_needed(&self) -> bool {
        true
    }
    fn read_rule<'a>(
        &'a self,
        _id: &'a str,
        _cancel: CancellationToken,
    ) -> cashpilot_desktop_app::BoxFuture<
        'a,
        Result<cashpilot_desktop_app::FirewallRuleState, FirewallError>,
    > {
        Box::pin(async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            Ok(cashpilot_desktop_app::FirewallRuleState::default())
        })
    }
    fn ensure_rule<'a>(
        &'a self,
        _spec: &'a cashpilot_desktop_app::FirewallRuleSpec,
        _guard: Option<&'a FirewallRuleGuard>,
        _cancel: CancellationToken,
    ) -> cashpilot_desktop_app::BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async { Ok(()) })
    }
    fn remove_rule<'a>(
        &'a self,
        _id: &'a str,
        _guard: Option<&'a FirewallRuleGuard>,
        _cancel: CancellationToken,
    ) -> cashpilot_desktop_app::BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async { Ok(()) })
    }
}

/// Two cleanup probes on one current-thread runtime: the first holds pairing.json.lock
/// across its firewall read. The second must wait for the lock without blocking the
/// thread, or the first read never resumes to release it.
#[test]
fn concurrent_cleanup_probes_do_not_block_the_executor() {
    let dir = TempDir::new().unwrap();
    write_pairing(
        dir.path(),
        &Pairing {
            revision: "r1".to_owned(),
            remove_firewall: true,
            ..Pairing::default()
        },
    );
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let statuses = rt.block_on(async {
            let fw = ServerCommandsFirewall::new(&path, &YieldingFirewall, "C:\\cp.exe");
            tokio::join!(
                fw.cleanup_status(CancellationToken::new()),
                fw.cleanup_status(CancellationToken::new())
            )
        });
        let _ = tx.send(statuses);
    });
    let statuses = rx
        .recv_timeout(std::time::Duration::from_secs(15))
        .expect("the second probe blocked the executor while the first held the lock");
    assert_eq!(
        statuses,
        (FirewallCleanupStatus::None, FirewallCleanupStatus::None)
    );
}

/// A probe holds pairing.json.lock across its firewall read while Allow, on the same
/// current-thread runtime, writes its install marker. Allow must wait for the lock on
/// the async timer, or it blocks the thread the probe needs to let go, and fails with
/// a lock error after 10 s.
#[test]
fn allow_waits_for_a_probe_without_blocking_the_executor() {
    let dir = TempDir::new().unwrap();
    write_pairing(
        dir.path(),
        &Pairing {
            revision: "r1".to_owned(),
            server_url: "https://hub.example".to_owned(),
            ..Pairing::default()
        },
    );
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let results = rt.block_on(async {
            let fw = ServerCommandsFirewall::new(&path, &YieldingFirewall, "C:\\cp.exe");
            tokio::join!(fw.probe_removal("r1", CancellationToken::new()), async {
                // The probe now holds the lock inside its 200 ms firewall read.
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                fw.allow_through_firewall(true, CancellationToken::new())
                    .await
            })
        });
        let _ = tx.send(results);
    });
    let (probe, allow) = rx
        .recv_timeout(std::time::Duration::from_secs(15))
        .expect("Allow blocked the executor while the probe held the lock");
    // The probe finds no removal pending; only a lock failure matters here.
    for (what, res) in [("probe", probe.map(|_| ())), ("Allow", allow)] {
        if let Err(e) = res {
            assert!(!e.contains("lock"), "{what} could not take the lock: {e}");
        }
    }
}

/// The install never deletes an inbound Block rule CashPilot did not make. Only a rule
/// Windows made from its own prompt, proven to cover only this program, goes; every
/// check runs before the first change.
#[test]
fn windows_install_keeps_block_rules_it_did_not_make() {
    let spec = server_commands_rule_spec("C:\\Program Files\\CashPilot\\cashpilot.exe");
    let script = windows::add_rule_script(&spec);
    assert!(script.contains("$fromPrompt = @($conflicts | Where-Object { Test-PromptRuleIsOurs $_ $program 8086 $ours })"), "{script}");
    let pos = |needle: &str| {
        script
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle}:\n{script}"))
    };
    let others = pos("if ($others.Count -gt 0) { throw");
    let owner = pos("if ($existing.Count -gt 0 -and -not ");
    let removal = pos("$fromPrompt | Remove-NetFirewallRule");
    let change = pos("Set-NetFirewallRule");
    // The Allow rule is written before the prompt's Block rule goes, so a failed
    // write leaves the Block rule in place.
    assert!(
        others < owner && owner < change && change < removal,
        "{script}"
    );

    // Without the flag, not even the prompt's rules are removed.
    let mut keep = spec.clone();
    keep.remove_conflicting_blocks = false;
    let script = windows::add_rule_script(&keep);
    assert!(script.contains("$fromPrompt = @()\n"), "{script}");
    assert!(!script.contains("Test-PromptRuleIsOurs $_"), "{script}");
}

/// Discovery reports its errors: no `-ErrorAction SilentlyContinue` anywhere in the
/// install, and no `-Program` lookup, which reports "not found" as an error.
#[test]
fn windows_install_discovery_fails_closed() {
    let script = windows::add_rule_script(&server_commands_rule_spec("C:\\cp.exe"));
    assert!(!script.contains("SilentlyContinue"), "{script}");
    assert!(
        !script.contains("Get-NetFirewallApplicationFilter -Program"),
        "{script}"
    );
    assert!(script.starts_with("$ErrorActionPreference = 'Stop'"));
}

/// The rule name is the same for every data folder on the computer. The install tags
/// the rule with its folder; an install updates and a removal deletes only a rule with
/// its own folder's exact tag, or an untagged rule whose whole scope is the rule Go
/// made for this program. An empty Description alone proves nothing.
#[test]
fn windows_removal_deletes_only_this_folders_rule() {
    let a = windows::owner_tag(Path::new("C:\\Users\\a\\CashPilot\\pairing.json"));
    let b = windows::owner_tag(Path::new("D:\\other\\pairing.json"));
    assert_eq!(a.len(), 16);
    assert_ne!(a, b);
    assert_eq!(
        a,
        windows::owner_tag(Path::new("C:\\Users\\a\\CashPilot\\pairing.json"))
    );
    let tag = format!("'{}{a}'", windows::OWNER_TAG_PREFIX);

    let spec = server_commands_rule_spec("C:\\cp.exe");
    let install = windows::add_rule_script_owned(&spec, Some(&a));
    assert!(install.contains(&format!("-Description {tag}")));
    assert!(install.contains(&format!(
        "if ($existing.Count -gt 0 -and -not ([string]$existing[0].Description -ceq {tag} -or (Test-IsLegacyRule $existing[0] $legacyProgram))) {{ throw"
    )), "{install}");
    assert!(
        install.contains("$legacyProgram = 'C:\\cp.exe'"),
        "{install}"
    );
    assert!(!install.contains("Description -eq '' -or"), "{install}");

    let remove =
        windows::remove_rule_script_owned(SERVER_COMMANDS_RULE_ID, Some(&a), Some("C:\\cp.exe"));
    assert!(remove.contains(&format!(
        "  if (-not ([string]$rule.Description -ceq {tag} -or (Test-IsLegacyRule $rule $legacyProgram))) {{ throw"
    )), "{remove}");
    let check = remove.find("$rule.Description").unwrap();
    let delete = remove.find("$rule | Remove-NetFirewallRule").unwrap();
    assert!(check < delete, "{remove}");

    // The legacy rule is Go's whole scope, not only an empty Description.
    for needle in [
        "[string]$rule.Direction -ne 'Inbound' -or [string]$rule.Action -ne 'Allow' -or [string]$rule.Profile -ne 'Private'",
        "$ports[0] -ne [string]$LegacyPort",
        "$LegacyPort = 8086",
        "'10.0.0.0/255.0.0.0' = '10.0.0.0/8'",
        "'fc00::/7' = 'fc00::/7'",
        "return (Test-NoExtraScope $rule @('Block'))",
    ] {
        assert!(remove.contains(needle), "missing {needle}:\n{remove}");
    }

    // With no folder and no program to prove, nothing that exists is deleted.
    let nothing = windows::remove_rule_script(SERVER_COMMANDS_RULE_ID);
    assert!(nothing.contains("if (-not $false) { throw"), "{nothing}");
    // With no folder, an install updates only the legacy rule.
    let untagged_install = windows::add_rule_script(&spec);
    assert!(
        untagged_install
            .contains("-and -not ((Test-IsLegacyRule $existing[0] $legacyProgram))) { throw"),
        "{untagged_install}"
    );
}

/// A prompt rule is removed only with its whole default scope: the check covers every
/// address, port, service, interface, interface type, security and edge field.
#[test]
fn windows_prompt_rule_check_covers_the_whole_scope() {
    let script = windows::add_rule_script(&server_commands_rule_spec("C:\\cp.exe"));
    for needle in [
        "if ($af.Count -ne 1 -or -not (Test-OnlyAny $af[0].RemoteAddress)) { return $false }",
        "return (Test-NoExtraScope $rule @('Block', 'DeferToUser'))",
        "Test-OnlyAny $af[0].LocalAddress",
        "Test-OnlyAny $pf[0].RemotePort",
        "Test-OnlyAny $sf[0].Service",
        "Test-OnlyAny $nf[0].InterfaceAlias",
        "Test-OnlyAny $tf[0].InterfaceType",
        "[string]$x.Authentication -ne 'NotRequired'",
        "[string]$x.OverrideBlockRules -ne 'False'",
        "Test-OnlyAny $x.RemoteUser",
        "@($edges) -notcontains [string]$rule.EdgeTraversalPolicy",
        "[string]::IsNullOrEmpty([string]$apps[0].Package)",
    ] {
        assert!(script.contains(needle), "missing {needle}:\n{script}");
    }
}

/// Every install and removal runs inside the host-wide mutex: taken before the first
/// lookup, released in `finally`.
#[test]
fn windows_scripts_run_under_the_host_mutex() {
    let spec = server_commands_rule_spec("C:\\cp.exe");
    for script in [
        windows::add_rule_script_owned(&spec, Some("0123456789abcdef")),
        windows::remove_rule_script_owned(
            SERVER_COMMANDS_RULE_ID,
            Some("0123456789abcdef"),
            Some("C:\\cp.exe"),
        ),
    ] {
        let take = script
            .find("$hostLock = New-Object System.Threading.Mutex($false, 'Global\\CashPilotServerCommandsFirewall')")
            .unwrap_or_else(|| panic!("{script}"));
        let wait = script.find("$hostLock.WaitOne(30000)").unwrap();
        let lookup = script
            .find("$rules = @(Get-NetFirewall")
            .or_else(|| script.find("$rule = Get-NetFirewall"))
            .unwrap();
        let release = script
            .find("} finally { $hostLock.ReleaseMutex(); $hostLock.Dispose() }")
            .unwrap();
        let last_change = script.rfind("NetFirewallRule").unwrap();
        assert!(
            take < wait && wait < lookup && last_change < release,
            "{script}"
        );
    }
}

/// The removal's lookup reports its errors, as the inspection does. A lookup that
/// hides an error reads as an absent rule and reports success.
#[test]
fn windows_removal_fails_when_the_lookup_fails() {
    let script = windows::remove_rule_script(SERVER_COMMANDS_RULE_ID);
    assert!(!script.contains("SilentlyContinue"), "{script}");
    assert!(script.contains(
        "Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object { $_.Name -eq 'CashPilot.Desktop.ServerCommands' }"
    ));
}

/// A retry over a rule edited to take only one remote port puts it back to any port,
/// and the confirmation refuses a rule that still filters remote ports.
#[test]
fn windows_rule_must_take_any_remote_port() {
    let script = windows::add_rule_script(&server_commands_rule_spec("C:\\cp.exe"));
    assert!(script.contains(" -RemotePort Any "), "{script}");
    let inspect = windows::named_firewall_rule_script(SERVER_COMMANDS_RULE_ID);
    assert!(inspect.contains("RemotePort = [string](@($pf.RemotePort) -join ',')"));
    let row = |remote_port: &str| {
        format!(
            r#"{{"Found":true,"Program":"C:\\cp.exe","Enabled":"True","Direction":"Inbound","Action":"Allow","Profile":"Private","Port":"8086","Protocol":"TCP","RemotePort":"{remote_port}","Remote":["10.0.0.0/255.0.0.0","172.16.0.0/255.240.0.0","192.168.0.0/255.255.0.0","100.64.0.0/255.192.0.0","fc00::/7"]}}"#
        )
    };
    let ok =
        windows::parse_named_rule_json(&row("Any"), Some(WORKER_API_PORT), Some(PRIVATE_SUBNETS))
            .unwrap();
    assert_eq!(ok.program, "C:\\cp.exe");
    let narrowed =
        windows::parse_named_rule_json(&row("443"), Some(WORKER_API_PORT), Some(PRIVATE_SUBNETS))
            .unwrap();
    assert!(narrowed.found);
    assert!(
        narrowed.program.is_empty(),
        "a remote-port filter passed as ready"
    );
}

/// A rule narrowed to one local address misses traffic to the computer's other
/// addresses: the inspection reports the local address, and the confirmation refuses
/// anything but any. The rule is still found, so a Leave removes it.
#[test]
fn windows_rule_must_take_any_local_address() {
    let inspect = windows::named_firewall_rule_script(SERVER_COMMANDS_RULE_ID);
    assert!(
        inspect.contains("LocalAddress = [string](@($af.LocalAddress) -join ',')"),
        "{inspect}"
    );
    let row = |local: Option<&str>| {
        let local = local.map_or(String::new(), |l| format!(r#","LocalAddress":"{l}""#));
        format!(
            r#"{{"Found":true,"Program":"C:\\cp.exe","Enabled":"True","Direction":"Inbound","Action":"Allow","Profile":"Private","Port":"8086","Protocol":"TCP","RemotePort":"Any","Remote":["10.0.0.0/255.0.0.0","172.16.0.0/255.240.0.0","192.168.0.0/255.255.0.0","100.64.0.0/255.192.0.0","fc00::/7"]{local}}}"#
        )
    };
    let parse = |raw: String| {
        windows::parse_named_rule_json(&raw, Some(WORKER_API_PORT), Some(PRIVATE_SUBNETS)).unwrap()
    };
    // Any, and output from before the field, are the rule as made.
    assert_eq!(parse(row(Some("Any"))).program, "C:\\cp.exe");
    assert_eq!(parse(row(None)).program, "C:\\cp.exe");
    let narrowed = parse(row(Some("192.168.1.5")));
    assert!(narrowed.found);
    assert!(
        narrowed.program.is_empty(),
        "a local-address filter passed as ready"
    );
}

/// Windows reads `C:\CashPilot` and `C:/CashPilot` as one folder, so both spellings give
/// one owner tag; another folder gives another. Elsewhere the path is taken as written.
#[test]
fn the_owner_tag_names_the_folder_however_its_path_is_written() {
    let back = windows::owner_tag_for("C:\\Users\\a\\CashPilot\\pairing.json", true);
    for same in [
        "C:/Users/a/CashPilot/pairing.json",
        "c:\\users\\A\\cashpilot/pairing.json",
    ] {
        assert_eq!(windows::owner_tag_for(same, true), back, "{same}");
    }
    assert_ne!(
        windows::owner_tag_for("C:/Users/a/Other/pairing.json", true),
        back
    );
    assert_ne!(
        windows::owner_tag_for("/home/a/CashPilot/pairing.json", false),
        windows::owner_tag_for("/home/A/CashPilot/pairing.json", false)
    );
}

/// Through UAC the elevated script runs in a process this one cannot stop. Once it is
/// launched, a cancel must not report `Cancelled` while the script can still change the
/// rule: the run waits for its outcome. Already elevated, the child is the script, and
/// a cancel kills it.
#[test]
fn an_elevated_script_launched_through_uac_is_not_cancelled() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(!windows::elevated_run_cancel(false, &cancel).is_cancelled());
    assert!(windows::elevated_run_cancel(true, &cancel).is_cancelled());
}

/// An Allow that was cancelled before it started saves no install marker: a marker
/// for an install that never ran would make the next publication queue a removal.
#[tokio::test]
async fn a_cancelled_allow_saves_no_install_marker() {
    let dir = TempDir::new().unwrap();
    write_pairing(
        dir.path(),
        &Pairing {
            revision: "rev-1".to_owned(),
            server_url: "https://hub.example".to_owned(),
            ..Pairing::default()
        },
    );
    let fake = FakeFirewall::new(true);
    let fw = ServerCommandsFirewall::new(dir.path(), &fake, "C:\\cp.exe");
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(fw.allow_through_firewall(true, cancel).await.is_err());
    assert_eq!(read_pairing(dir.path()).firewall_program, "");
}

/// A Leave that marked config.json and stopped before it wrote pairing.json leaves the
/// old follower record, firewall program included, with no pending removal. Startup
/// recovery finishes that Leave, so the rule's removal is queued and probed.
#[tokio::test]
async fn recovery_finishes_an_interrupted_leave() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("config.json"),
        br#"{"mode":"lead","pairingRevision":"leave-rev","hostnamePrefix":"keep"}"#,
    )
    .unwrap();
    write_pairing(
        dir.path(),
        &Pairing {
            revision: "old-rev".to_owned(),
            server_url: "https://hub.example".to_owned(),
            alternate: true,
            firewall_program: "C:\\cp.exe".to_owned(),
            ..Pairing::default()
        },
    );
    fs::write(dir.path().join(".upstream-pairing-alt"), b"{}").unwrap();
    let fake = FakeFirewall::new(true);
    fake.ensure_rule(
        &server_commands_rule_spec("C:\\cp.exe"),
        None,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let fw = ServerCommandsFirewall::new(dir.path(), &fake, "C:\\cp.exe");
    fw.recover_at_start(true, CancellationToken::new())
        .await
        .unwrap();
    let p = read_pairing(dir.path());
    assert_eq!(p.revision, "leave-rev");
    assert!(p.server_url.is_empty());
    assert!(!p.alternate, "the Leave's revision takes the other slot");
    assert!(p.firewall_program.is_empty());
    assert!(p.remove_firewall, "the stranded rule's removal is queued");
    assert!(
        !dir.path().join(".upstream-pairing-alt").exists(),
        "this folder's copy of the old credential is retired"
    );

    // A pairing that agrees with config.json is left as it is.
    let before = fs::read(dir.path().join(PAIRING_FILE)).unwrap();
    fw.recover_at_start(true, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(fs::read(dir.path().join(PAIRING_FILE)).unwrap(), before);
}

/// Every write of pairing.json holds this folder's config lock too. The desktop app
/// publishes while it holds that lock alone, so a pairing write that skipped it could
/// land in the middle of that publication.
#[tokio::test(flavor = "multi_thread")]
async fn pairing_writes_wait_for_the_config_lock() {
    use std::fs::OpenOptions;
    let dir = TempDir::new().unwrap();
    write_pairing(
        dir.path(),
        &Pairing {
            revision: "rev-1".to_owned(),
            server_url: "https://hub.example".to_owned(),
            ..Pairing::default()
        },
    );
    let lock_path = dir.path().join("config.json.lock");
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    lock.lock().unwrap();
    let before = file_lock::contested::count(&lock_path);
    let path = dir.path().to_path_buf();
    let task = tokio::spawn(async move {
        // Allow writes the install marker into pairing.json before it installs.
        let fake = FakeFirewall::new(true);
        let fw = ServerCommandsFirewall::new(&path, &fake, "C:\\cp.exe");
        fw.allow_through_firewall(true, CancellationToken::new())
            .await
    });
    let waited = std::time::Instant::now();
    while file_lock::contested::count(&lock_path) == before {
        assert!(
            waited.elapsed() < std::time::Duration::from_secs(5),
            "the pairing write never asked for config.json.lock"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        read_pairing(dir.path()).firewall_program,
        "",
        "pairing.json changed while config.json.lock was held"
    );
    lock.unlock().unwrap();
    assert_eq!(task.await.unwrap(), Ok(()));
    assert_eq!(read_pairing(dir.path()).firewall_program, "C:\\cp.exe");
}

// ---------------------------------------------------------------------------
// The Windows scripts, run in PowerShell with the NetSecurity cmdlets mocked.
//
// On Windows this uses the system Windows PowerShell; elsewhere `$CP_PWSH` or `pwsh`
// on PATH (GitHub's Linux and macOS images ship it). With none, the tests say so and
// pass, and the generated-script tests above still run.

mod mocked_powershell {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    const PROGRAM: &str = "C:\\Program Files\\CashPilot\\cashpilot.exe";
    const OURS: &str = "0123456789abcdef";
    const THEIRS: &str = "fedcba9876543210";

    /// Mocks for the cmdlets the scripts call. Rules come from `$env:CP_MOCK_RULES`;
    /// every change is written to `$env:CP_MOCK_LOG`. `$env:CP_MOCK_FAIL` makes one
    /// lookup fail. With `$env:CP_MOCK_PROBE`, each change also records whether another
    /// process could take the host mutex at that moment.
    const MOCKS: &str = r#"trap { [Console]::Error.WriteLine('ERROR: ' + $_.Exception.Message); exit 1 }
$__defaults = @{ Name = ''; Enabled = 'True'; Direction = 'Inbound'; Action = 'Block'; Profile = 'Private'; Description = ''; Program = ''; Package = ''; Protocol = 'TCP'; LocalPort = 'Any'; RemotePort = 'Any'; DynamicTarget = 'Any'; LocalAddress = 'Any'; RemoteAddress = 'Any'; Service = 'Any'; InterfaceAlias = 'Any'; InterfaceType = 'Any'; Authentication = 'NotRequired'; Encryption = 'NotRequired'; OverrideBlockRules = $false; LocalUser = 'Any'; RemoteUser = 'Any'; RemoteMachine = 'Any'; EdgeTraversalPolicy = 'Block'; Owner = ''; LooseSourceMapping = $false; LocalOnlyMapping = $false }
$__rules = @()
foreach ($x in (ConvertFrom-Json (Get-Content -Raw -LiteralPath $env:CP_MOCK_RULES))) {
  if ($null -eq $x) { continue }
  $h = $__defaults.Clone()
  foreach ($p in $x.PSObject.Properties) { $h[$p.Name] = $p.Value }
  $h['DisplayName'] = $h['Name']
  $__rules += [pscustomobject]$h
}
function __log($m) {
  if ($env:CP_MOCK_PROBE) {
    $free = & (Get-Process -Id $PID).Path -NoProfile -NonInteractive -Command "`$m = New-Object System.Threading.Mutex(`$false, 'Global\CashPilotServerCommandsFirewall'); try { if (`$m.WaitOne(0)) { 'free'; `$m.ReleaseMutex() } else { 'held' } } catch [System.Threading.AbandonedMutexException] { 'free' }"
    $m = "$m [mutex $free]"
  }
  Add-Content -LiteralPath $env:CP_MOCK_LOG -Value $m
}
function Get-NetFirewallApplicationFilter {
  [CmdletBinding()] param([Parameter(ValueFromPipeline = $true)] $InputObject, [string]$Program)
  begin { $any = $false; $failed = $env:CP_MOCK_FAIL -eq 'appfilter'; if ($failed) { Write-Error 'mock: the firewall service did not answer' } }
  process { if ($failed) { return }; if ($null -ne $InputObject) { $any = $true; [pscustomobject]@{ Program = $InputObject.Program; Package = $InputObject.Package; __Rule = $InputObject } } }
  end { if ($failed -or $any) { return }; foreach ($r in $__rules) { if (-not $Program -or $r.Program -eq $Program) { [pscustomobject]@{ Program = $r.Program; Package = $r.Package; __Rule = $r } } } }
}
function Get-NetFirewallRule {
  [CmdletBinding()] param([Parameter(ValueFromPipeline = $true)] $InputObject, [string]$PolicyStore, [string]$Name)
  begin { $any = $false; $failed = $env:CP_MOCK_FAIL -eq 'rules'; if ($failed) { Write-Error 'mock: the rule lookup failed' } }
  process { if ($failed) { return }; if ($null -ne $InputObject) { $any = $true; $InputObject.__Rule } }
  end { if ($failed -or $any) { return }; $__rules | Where-Object { -not $Name -or $_.Name -eq $Name } }
}
function Get-NetFirewallPortFilter {
  [CmdletBinding()] param([Parameter(ValueFromPipeline = $true)] $InputObject)
  process { if ($env:CP_MOCK_FAIL -eq 'ports') { Write-Error 'mock: the port lookup failed'; return }; [pscustomobject]@{ Protocol = $InputObject.Protocol; LocalPort = $InputObject.LocalPort; RemotePort = $InputObject.RemotePort; DynamicTarget = $InputObject.DynamicTarget } }
}
function Get-NetFirewallAddressFilter {
  [CmdletBinding()] param([Parameter(ValueFromPipeline = $true)] $InputObject)
  process { if ($env:CP_MOCK_FAIL -eq 'address') { Write-Error 'mock: the address lookup failed'; return }; [pscustomobject]@{ LocalAddress = $InputObject.LocalAddress; RemoteAddress = $InputObject.RemoteAddress } }
}
function Get-NetFirewallServiceFilter {
  [CmdletBinding()] param([Parameter(ValueFromPipeline = $true)] $InputObject)
  process { [pscustomobject]@{ Service = $InputObject.Service } }
}
function Get-NetFirewallInterfaceFilter {
  [CmdletBinding()] param([Parameter(ValueFromPipeline = $true)] $InputObject)
  process { [pscustomobject]@{ InterfaceAlias = $InputObject.InterfaceAlias } }
}
function Get-NetFirewallInterfaceTypeFilter {
  [CmdletBinding()] param([Parameter(ValueFromPipeline = $true)] $InputObject)
  process { [pscustomobject]@{ InterfaceType = $InputObject.InterfaceType } }
}
function Get-NetFirewallSecurityFilter {
  [CmdletBinding()] param([Parameter(ValueFromPipeline = $true)] $InputObject)
  process { [pscustomobject]@{ Authentication = $InputObject.Authentication; Encryption = $InputObject.Encryption; OverrideBlockRules = $InputObject.OverrideBlockRules; LocalUser = $InputObject.LocalUser; RemoteUser = $InputObject.RemoteUser; RemoteMachine = $InputObject.RemoteMachine } }
}
function Set-NetFirewallRule { if ($env:CP_MOCK_FAIL -eq 'write') { throw 'mock: the rule write failed' }; __log ('SET ' + ($args -join ' ')) }
function New-NetFirewallRule { if ($env:CP_MOCK_FAIL -eq 'write') { throw 'mock: the rule write failed' }; __log ('NEW ' + ($args -join ' ')) }
function Remove-NetFirewallRule { process { if ($null -ne $_) { if ($env:CP_MOCK_FAIL -eq 'remove') { throw 'mock: the rule removal failed' }; __log ('REMOVE ' + $_.Name) } } }
"#;

    fn powershell() -> Option<PathBuf> {
        if cfg!(windows) {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
            return Some(
                PathBuf::from(root).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
            );
        }
        if let Ok(p) = std::env::var("CP_PWSH") {
            return Some(PathBuf::from(p));
        }
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .map(|d| d.join("pwsh"))
            .find(|p| p.is_file())
    }

    struct Run {
        ok: bool,
        output: String,
        log: Vec<String>,
    }

    fn rule(name: &str, action: &str, profile: &str, port: &str, desc: &str) -> serde_json::Value {
        serde_json::json!({
            "Name": name, "Direction": "Inbound", "Action": action, "Profile": profile,
            "Description": desc, "Program": PROGRAM, "Protocol": "TCP", "LocalPort": port,
        })
    }

    fn prompt(profile: &str, port: &str) -> serde_json::Value {
        rule(
            &format!("TCP Query User{{1D2C}}{PROGRAM}"),
            "Block",
            profile,
            port,
            "",
        )
    }

    fn ours(desc: &str) -> serde_json::Value {
        rule(SERVER_COMMANDS_RULE_ID, "Allow", "Private", "8086", desc)
    }

    /// The rule Go CashPilot made (`worker_api_firewall.go:63-89`), as Windows reports
    /// it: no Description, the private ranges shown as address and mask.
    fn legacy() -> serde_json::Value {
        let mut r = ours("");
        r["RemoteAddress"] = serde_json::json!([
            "10.0.0.0/255.0.0.0",
            "172.16.0.0/255.240.0.0",
            "192.168.0.0/255.255.0.0",
            "100.64.0.0/255.192.0.0",
            "fc00::/7"
        ]);
        r
    }

    fn with(mut r: serde_json::Value, key: &str, value: serde_json::Value) -> serde_json::Value {
        r[key] = value;
        r
    }

    /// One change each away from the default scope, outside program, ports and profiles.
    fn extra_scopes() -> Vec<(&'static str, serde_json::Value)> {
        use serde_json::json;
        vec![
            ("LocalAddress", json!("192.168.1.5")),
            ("RemotePort", json!("443")),
            ("DynamicTarget", json!("ProximityApps")),
            ("Service", json!("Spooler")),
            ("InterfaceAlias", json!("Wi-Fi")),
            ("InterfaceType", json!("Wireless")),
            ("Authentication", json!("Required")),
            ("Encryption", json!("Required")),
            ("OverrideBlockRules", json!(true)),
            ("LocalUser", json!("O:LSD:(A;;CC;;;S-1-5-21-1)")),
            ("RemoteUser", json!("O:LSD:(A;;CC;;;S-1-5-21-2)")),
            ("RemoteMachine", json!("O:LSD:(A;;CC;;;S-1-5-21-3)")),
            ("Package", json!("S-1-15-2-1")),
            ("Owner", json!("S-1-5-21-4")),
            ("LooseSourceMapping", json!(true)),
            ("LocalOnlyMapping", json!(true)),
            ("EdgeTraversalPolicy", json!("Allow")),
        ]
    }

    fn tag(t: &str) -> String {
        format!("{}{t}", windows::OWNER_TAG_PREFIX)
    }

    fn run(script: &str, rules: serde_json::Value, env: &[(&str, &str)]) -> Option<Run> {
        let Some(ps) = powershell() else {
            eprintln!("no PowerShell here (set CP_PWSH); the mocked script tests did not run");
            return None;
        };
        let dir = TempDir::new().unwrap();
        let rules_path = dir.path().join("rules.json");
        let log_path = dir.path().join("log.txt");
        let script_path = dir.path().join("script.ps1");
        fs::write(&rules_path, serde_json::to_vec(&rules).unwrap()).unwrap();
        let mut body = "\u{feff}".to_owned();
        body.push_str(MOCKS);
        body.push_str(script);
        fs::write(&script_path, body).unwrap();
        let mut cmd = Command::new(ps);
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script_path)
        .env("CP_MOCK_RULES", &rules_path)
        .env("CP_MOCK_LOG", &log_path);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        let log = fs::read_to_string(&log_path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        Some(Run {
            ok: out.status.success(),
            output: format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
            log,
        })
    }

    fn install() -> String {
        windows::add_rule_script_owned(&server_commands_rule_spec(PROGRAM), Some(OURS))
    }

    fn removal() -> String {
        windows::remove_rule_script_owned(SERVER_COMMANDS_RULE_ID, Some(OURS), Some(PROGRAM))
    }

    #[test]
    fn a_clean_install_creates_the_tagged_rule() {
        let Some(r) = run(&install(), serde_json::json!([]), &[]) else {
            return;
        };
        assert!(r.ok, "{}", r.output);
        assert_eq!(r.log.len(), 1, "{:?}", r.log);
        assert!(
            r.log[0].starts_with(&format!("NEW -Name {SERVER_COMMANDS_RULE_ID}")),
            "{:?}",
            r.log
        );
        assert!(r.log[0].contains(&tag(OURS)), "{:?}", r.log);
    }

    /// A lookup that fails stops the install before it changes anything, even with a
    /// removable prompt rule present.
    #[test]
    fn a_failed_discovery_changes_nothing() {
        for fail in ["appfilter", "rules", "ports"] {
            let Some(r) = run(
                &install(),
                serde_json::json!([prompt("Private", "8086")]),
                &[("CP_MOCK_FAIL", fail)],
            ) else {
                return;
            };
            assert!(!r.ok, "{fail}: {}", r.output);
            assert!(r.log.is_empty(), "{fail}: {:?}", r.log);
            assert!(r.output.contains("mock:"), "{fail}: {}", r.output);
        }
    }

    /// A Windows prompt rule whose scope is exactly this program, TCP on this port (or
    /// any port) and the Allow rule's profile is removed once the rule is created.
    #[test]
    fn an_exact_prompt_rule_is_removed() {
        for port in ["8086", "Any"] {
            let Some(r) = run(
                &install(),
                serde_json::json!([prompt("Private", port)]),
                &[],
            ) else {
                return;
            };
            assert!(r.ok, "{port}: {}", r.output);
            assert_eq!(r.log.len(), 2, "{port}: {:?}", r.log);
            assert!(r.log[0].starts_with("NEW "), "{:?}", r.log);
            assert!(
                r.log[1].starts_with("REMOVE TCP Query User{1D2C}"),
                "{:?}",
                r.log
            );
        }
    }

    /// A failed Allow write leaves the prompt's Block rule in place. A failed removal
    /// after the write says the Allow rule is there and the Block rule still wins.
    #[test]
    fn the_prompt_rule_stays_until_the_allow_rule_is_written() {
        let Some(r) = run(
            &install(),
            serde_json::json!([prompt("Private", "8086")]),
            &[("CP_MOCK_FAIL", "write")],
        ) else {
            return;
        };
        assert!(!r.ok, "{}", r.output);
        assert!(
            r.log.is_empty(),
            "the prompt rule went before the write: {:?}",
            r.log
        );
        assert!(
            r.output.contains("mock: the rule write failed"),
            "{}",
            r.output
        );

        let Some(r) = run(
            &install(),
            serde_json::json!([prompt("Private", "8086")]),
            &[("CP_MOCK_FAIL", "remove")],
        ) else {
            return;
        };
        assert!(!r.ok, "{}", r.output);
        assert_eq!(r.log.len(), 1, "{:?}", r.log);
        assert!(r.log[0].starts_with("NEW "), "{:?}", r.log);
        assert!(
            r.output
                .contains("rule is in place, but the Block rule Windows made")
                && r.output.contains("mock: the rule removal failed"),
            "{}",
            r.output
        );
    }

    /// A disabled Block rule blocks nothing, so it does not stop the install, even an
    /// administrator's. An enabled one still does (`other_block_rules_stay`).
    #[test]
    fn a_disabled_block_rule_is_no_conflict() {
        let admin = with(
            rule("Block CashPilot", "Block", "Private", "Any", ""),
            "Enabled",
            serde_json::json!("False"),
        );
        let Some(r) = run(&install(), serde_json::json!([admin]), &[]) else {
            return;
        };
        assert!(r.ok, "{}", r.output);
        assert_eq!(r.log.len(), 1, "{:?}", r.log);
        assert!(r.log[0].starts_with("NEW "), "{:?}", r.log);
    }

    /// A retry over this folder's rule narrowed to one local address writes the rule
    /// back to any local address (the repair; the inspection is checked apart, in
    /// `windows_rule_must_take_any_local_address`).
    #[test]
    fn a_retry_resets_a_narrowed_local_address() {
        let narrowed = with(
            ours(&tag(OURS)),
            "LocalAddress",
            serde_json::json!("192.168.1.5"),
        );
        let Some(r) = run(&install(), serde_json::json!([narrowed]), &[]) else {
            return;
        };
        assert!(r.ok, "{}", r.output);
        assert_eq!(r.log.len(), 1, "{:?}", r.log);
        assert!(
            r.log[0].starts_with(&format!("SET -Name {SERVER_COMMANDS_RULE_ID}"))
                && r.log[0].contains("-LocalAddress Any"),
            "{:?}",
            r.log
        );
    }

    /// A prompt rule that also covers more (another profile, a port range) is not
    /// proven to be only CashPilot's: it stays and the install stops with a message
    /// that names it and says what to do.
    #[test]
    fn a_wider_prompt_rule_stays_and_stops_the_install() {
        for (profile, port) in [
            ("Private, Public", "8086"),
            ("Any", "8086"),
            ("Private", "8000-9000"),
        ] {
            let Some(r) = run(&install(), serde_json::json!([prompt(profile, port)]), &[]) else {
                return;
            };
            assert!(!r.ok, "{profile}/{port}: {}", r.output);
            assert!(r.log.is_empty(), "{profile}/{port}: {:?}", r.log);
            assert!(r.output.contains("TCP Query User{1D2C}"), "{}", r.output);
            assert!(r.output.contains("Inbound Rules"), "{}", r.output);
        }
        // Without the request to remove prompt rules, even an exact one stays.
        let mut keep = server_commands_rule_spec(PROGRAM);
        keep.remove_conflicting_blocks = false;
        let script = windows::add_rule_script_owned(&keep, Some(OURS));
        let Some(r) = run(&script, serde_json::json!([prompt("Private", "8086")]), &[]) else {
            return;
        };
        assert!(!r.ok && r.log.is_empty(), "{} {:?}", r.output, r.log);
    }

    /// An administrator's Block rule stops the install; a Block rule only on a profile
    /// the Allow rule does not use does not block it and is left alone.
    #[test]
    fn other_block_rules_stay() {
        let admin = rule("Block CashPilot", "Block", "Private", "Any", "");
        let Some(r) = run(&install(), serde_json::json!([admin]), &[]) else {
            return;
        };
        assert!(!r.ok && r.log.is_empty(), "{} {:?}", r.output, r.log);
        assert!(r.output.contains("Block CashPilot"), "{}", r.output);

        let Some(r) = run(
            &install(),
            serde_json::json!([prompt("Public", "8086")]),
            &[],
        ) else {
            return;
        };
        assert!(r.ok, "{}", r.output);
        assert_eq!(r.log.len(), 1, "{:?}", r.log);
        assert!(r.log[0].starts_with("NEW "), "{:?}", r.log);
    }

    /// An existing rule is updated only when it is this folder's (its tag) or Go's
    /// (no Description). Another folder's tag or any other Description refuses.
    #[test]
    fn an_existing_rule_is_updated_only_when_it_is_ours() {
        for (what, existing) in [("tagged", ours(&tag(OURS))), ("legacy", legacy())] {
            let Some(r) = run(&install(), serde_json::json!([existing]), &[]) else {
                return;
            };
            assert!(r.ok, "{what}: {}", r.output);
            assert_eq!(r.log.len(), 1, "{:?}", r.log);
            assert!(
                r.log[0].starts_with(&format!("SET -Name {SERVER_COMMANDS_RULE_ID}")),
                "{:?}",
                r.log
            );
            assert!(r.log[0].contains(&tag(OURS)), "{:?}", r.log);
        }
        for (what, existing) in not_ours() {
            let Some(r) = run(&install(), serde_json::json!([existing]), &[]) else {
                return;
            };
            assert!(!r.ok, "{what}: {}", r.output);
            assert!(r.log.is_empty(), "{what}: {:?}", r.log);
            // A reserved-name Block rule is refused as a conflict before the owner check.
            assert!(
                r.output.contains("not proven to be this data folder")
                    || r.output.contains("cannot prove it made that rule"),
                "{what}: {}",
                r.output
            );
        }
        // With no folder to prove, a tagged rule is not updated; the legacy one is.
        let script = windows::add_rule_script(&server_commands_rule_spec(PROGRAM));
        let Some(r) = run(&script, serde_json::json!([ours(&tag(OURS))]), &[]) else {
            return;
        };
        assert!(!r.ok && r.log.is_empty(), "{} {:?}", r.output, r.log);
        let Some(r) = run(&script, serde_json::json!([legacy()]), &[]) else {
            return;
        };
        assert!(r.ok && r.log.len() == 1, "{} {:?}", r.output, r.log);
    }

    /// Rules with the reserved name that are not this folder's: another folder's tag, a
    /// malformed tag, other text, and an untagged rule whose scope differs in any way
    /// from the rule Go made.
    fn not_ours() -> Vec<(String, serde_json::Value)> {
        use serde_json::json;
        let mut out = vec![
            ("their tag".to_owned(), ours(&tag(THEIRS))),
            ("malformed tag".to_owned(), ours(&tag("XYZ"))),
            (
                "upper-case tag".to_owned(),
                ours(&tag(&OURS.to_uppercase())),
            ),
            ("other text".to_owned(), ours("edited by hand")),
            ("untagged, any address".to_owned(), ours("")),
            (
                "untagged, other program".to_owned(),
                with(legacy(), "Program", json!("C:\\other.exe")),
            ),
            (
                "untagged, Block".to_owned(),
                with(legacy(), "Action", json!("Block")),
            ),
            (
                "untagged, outbound".to_owned(),
                with(legacy(), "Direction", json!("Outbound")),
            ),
            (
                "untagged, UDP".to_owned(),
                with(legacy(), "Protocol", json!("UDP")),
            ),
            (
                "untagged, other port".to_owned(),
                with(legacy(), "LocalPort", json!("8087")),
            ),
            (
                "untagged, more profiles".to_owned(),
                with(legacy(), "Profile", json!("Private, Public")),
            ),
            (
                "untagged, extra range".to_owned(),
                with(
                    legacy(),
                    "RemoteAddress",
                    json!([
                        "10.0.0.0/255.0.0.0",
                        "172.16.0.0/255.240.0.0",
                        "192.168.0.0/255.255.0.0",
                        "100.64.0.0/255.192.0.0",
                        "fc00::/7",
                        "203.0.113.0/255.255.255.0"
                    ]),
                ),
            ),
            (
                "untagged, missing range".to_owned(),
                with(
                    legacy(),
                    "RemoteAddress",
                    json!([
                        "10.0.0.0/255.0.0.0",
                        "172.16.0.0/255.240.0.0",
                        "192.168.0.0/255.255.0.0",
                        "100.64.0.0/255.192.0.0",
                        "100.64.0.0/255.192.0.0"
                    ]),
                ),
            ),
        ];
        for (key, value) in extra_scopes() {
            out.push((format!("untagged, {key}"), with(legacy(), key, value)));
        }
        out
    }

    /// Removal deletes only this folder's exact tag or Go's untagged rule with Go's
    /// whole scope. Anything else refuses; a failed lookup fails.
    #[test]
    fn removal_deletes_only_a_recognized_rule() {
        for (what, existing) in [("tagged", ours(&tag(OURS))), ("legacy", legacy())] {
            let Some(r) = run(&removal(), serde_json::json!([existing]), &[]) else {
                return;
            };
            assert!(r.ok, "{what}: {}", r.output);
            assert_eq!(r.log, vec![format!("REMOVE {SERVER_COMMANDS_RULE_ID}")]);
        }
        for (what, existing) in not_ours() {
            let Some(r) = run(&removal(), serde_json::json!([existing]), &[]) else {
                return;
            };
            assert!(!r.ok, "{what}: {}", r.output);
            assert!(r.log.is_empty(), "{what}: {:?}", r.log);
        }
        // Without a program, the legacy rule cannot be proven, so it stays.
        let script = windows::remove_rule_script_owned(SERVER_COMMANDS_RULE_ID, Some(OURS), None);
        let Some(r) = run(&script, serde_json::json!([legacy()]), &[]) else {
            return;
        };
        assert!(!r.ok && r.log.is_empty(), "{} {:?}", r.output, r.log);
        let Some(r) = run(&removal(), serde_json::json!([]), &[]) else {
            return;
        };
        assert!(r.ok && r.log.is_empty(), "{} {:?}", r.output, r.log);
        let Some(r) = run(
            &removal(),
            serde_json::json!([legacy()]),
            &[("CP_MOCK_FAIL", "rules")],
        ) else {
            return;
        };
        assert!(!r.ok && r.log.is_empty(), "{} {:?}", r.output, r.log);
    }

    /// A prompt rule with anything beyond the default scope stays, and the install
    /// stops; edge traversal DeferToUser is the one other value Windows uses and is
    /// accepted.
    #[test]
    fn a_prompt_rule_with_any_extra_scope_stays() {
        let mut cases: Vec<(String, serde_json::Value)> = extra_scopes()
            .into_iter()
            .map(|(k, v)| (k.to_owned(), with(prompt("Private", "Any"), k, v)))
            .collect();
        cases.push((
            "RemoteAddress".to_owned(),
            with(
                prompt("Private", "Any"),
                "RemoteAddress",
                serde_json::json!("192.168.1.0/255.255.255.0"),
            ),
        ));
        for (what, r) in cases {
            let Some(out) = run(&install(), serde_json::json!([r]), &[]) else {
                return;
            };
            assert!(!out.ok, "{what}: {}", out.output);
            assert!(out.log.is_empty(), "{what}: {:?}", out.log);
            assert!(
                out.output.contains("TCP Query User{1D2C}"),
                "{what}: {}",
                out.output
            );
        }
        let defer = with(
            prompt("Private", "Any"),
            "EdgeTraversalPolicy",
            serde_json::json!("DeferToUser"),
        );
        let Some(out) = run(&install(), serde_json::json!([defer]), &[]) else {
            return;
        };
        assert!(out.ok, "{}", out.output);
        assert_eq!(out.log.len(), 2, "{:?}", out.log);
        assert!(out.log[0].starts_with("NEW "), "{:?}", out.log);
        assert!(
            out.log[1].starts_with("REMOVE TCP Query User"),
            "{:?}",
            out.log
        );
    }

    /// While the install or removal changes the rule, no other process can take the
    /// host mutex, so a second data folder cannot see "absent" at the same time.
    #[test]
    fn changes_happen_while_the_host_mutex_is_held() {
        let probe = [("CP_MOCK_PROBE", "1")];
        let Some(r) = run(
            &install(),
            serde_json::json!([prompt("Private", "8086")]),
            &probe,
        ) else {
            return;
        };
        assert!(r.ok, "{}", r.output);
        assert_eq!(r.log.len(), 2, "{:?}", r.log);
        let Some(rm) = run(&removal(), serde_json::json!([legacy()]), &probe) else {
            return;
        };
        assert!(rm.ok, "{}", rm.output);
        for line in r.log.iter().chain(rm.log.iter()) {
            assert!(line.ends_with("[mutex held]"), "{line}");
        }
    }
}
