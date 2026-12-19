use serde_json::{Value, json};
use std::process::Command;

#[test]
fn unsupported_mode_exits_before_initializing_the_webview() {
    let output = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop"))
        .args(["--vm-inspect", "private-input.json", "--resume-setup"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("--vm-inspect"));
    assert!(error.contains("unsupported"));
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
            "demo_accounts",
            "demo_dashboard",
            "desktop_info",
            "desktop_locale",
            "refresh_dashboard",
            "set_tray_locale",
            "take_setup_resume",
        ]
    );
}
