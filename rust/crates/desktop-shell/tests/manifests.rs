//! L34: the package manifests are templates that `render.sh` fills for a published
//! release (proposal #31: the Go copies sat at 0.32.0 with an all-zero sha256).

use std::path::PathBuf;

fn manifests() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/desktop/manifests")
}

fn templates() -> Vec<(String, String)> {
    [
        "homebrew/cashpilotclub.rb",
        "aur/PKGBUILD",
        "winget/GeiserX.CashPilotDesktop.yaml",
        "winget/GeiserX.CashPilotDesktop.installer.yaml",
        "winget/GeiserX.CashPilotDesktop.locale.en-US.yaml",
    ]
    .iter()
    .map(|p| {
        let text = std::fs::read_to_string(manifests().join(p)).expect(p);
        // A checkout on Windows can end its lines with CRLF.
        ((*p).to_owned(), text.replace("\r\n", "\n"))
    })
    .collect()
}

#[test]
fn templates_hold_placeholders_never_a_stale_version_or_checksum() {
    let zero = "0".repeat(64);
    for (path, text) in templates() {
        assert!(text.contains("@VERSION@"), "{path} has no @VERSION@");
        assert!(!text.contains(&zero), "{path} has an all-zero checksum");
        assert!(
            !text.contains("0.32.0"),
            "{path} keeps the old 0.32.0 version"
        );
        let hex64 = text
            .split(|c: char| !c.is_ascii_hexdigit())
            .any(|w| w.len() == 64);
        assert!(
            !hex64,
            "{path} has a literal checksum; render.sh writes them"
        );
    }
}

#[test]
fn templates_point_at_the_cashpilot_release() {
    for (path, text) in templates() {
        assert!(
            !text.contains("GeiserX/CashPilot-Desktop"),
            "{path} still points at the CashPilot-Desktop repository"
        );
    }
    let cask = &templates()[0].1;
    assert!(cask.contains(
        "https://github.com/GeiserX/CashPilot/releases/download/v#{version}/CashPilot-Desktop-darwin-#{arch}.zip"
    ));
    assert!(cask.contains("app \"cashpilot-desktop.app\""));
    // The name of the cask that installed the earlier version: another one would not update it.
    assert!(cask.starts_with("cask \"cashpilotclub\" do\n"));
    let pkgbuild = &templates()[1].1;
    // Each processor gets its own file and its own checksum.
    for (arch, file, token) in [
        ("x86_64", "amd64", "SHA_LINUX_AMD64"),
        ("aarch64", "arm64", "SHA_LINUX_ARM64"),
    ] {
        let source = pkgbuild
            .lines()
            .find(|l| l.starts_with(&format!("source_{arch}=(")))
            .expect(arch);
        assert!(source.contains(&format!("/CashPilot-Desktop-linux-{file}.tar.gz\"")));
        assert!(pkgbuild.contains(&format!("\nsha256sums_{arch}=('@{token}@')\n")));
    }
    assert!(pkgbuild.contains("\narch=('x86_64' 'aarch64')\n"));
    assert!(pkgbuild.contains("install -Dm755 \"CashPilot Desktop\""));
    let installer = &templates()[3].1;
    for (arch, file, token) in [
        ("x64", "amd64", "SHA_WINDOWS_AMD64_SETUP"),
        ("arm64", "arm64", "SHA_WINDOWS_ARM64_SETUP"),
    ] {
        assert!(installer.contains(&format!(
            "- Architecture: {arch}\n  InstallerUrl: https://github.com/GeiserX/CashPilot/releases/download/v@VERSION@/CashPilot-Desktop-windows-{file}-setup.exe\n  InstallerSha256: @{token}@\n"
        )));
    }
    assert!(installer.contains("InstallerType: nullsoft"));
    assert!(installer.contains("Scope: user"));
}

#[test]
fn every_placeholder_is_one_render_sh_fills() {
    let render = std::fs::read_to_string(manifests().join("render.sh")).unwrap();
    for (path, text) in templates() {
        let body: String = text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        for part in body.split('@').skip(1).step_by(2) {
            let token = format!("\\@{part}\\@");
            assert!(
                render.contains(&token),
                "{path}: render.sh never fills @{part}@"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn render_refuses_to_write_over_its_templates() {
    let dir = manifests();
    let before = std::fs::read(dir.join("homebrew/cashpilotclub.rb")).unwrap();
    let out = std::process::Command::new("bash")
        .arg(dir.join("render.sh"))
        .arg("v4.0.0")
        .arg(&dir)
        .env("DESKTOP_RENDER_ASSETS", dir.join("no-such-assets"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("is the templates folder"), "{stderr}");
    assert_eq!(
        std::fs::read(dir.join("homebrew/cashpilotclub.rb")).unwrap(),
        before
    );
}
