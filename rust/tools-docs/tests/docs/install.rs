//! The install command of the README, run word for word with stand-ins for curl and docker.
use crate::shell::{Lab, Ran, names, text};
use cashpilot_tools_docs::{re, read};
use std::os::unix::fs::MetadataExt;

const COMPOSE: &str = "services: {}\n";
/// The SHA-256 of `COMPOSE`.
const CHECKSUM: &str = "fa6ccea1ca4e3a031d9e99f25cc05db803aa9bac642c000ddab14f6d9da54b52";

struct Install {
    lab: Lab,
    script: String,
}

impl Install {
    fn new() -> Self {
        let readme = read("README.md");
        let script = re(r"(?ms)^bash <<'CASHPILOT_INSTALL'\n(.*?)^CASHPILOT_INSTALL$")
            .captures(&readme)
            .expect("the README shows the install command")[1]
            .to_owned();
        let checksum = re(r"(?m)^checksum=[a-f0-9]{64}$");
        assert_eq!(checksum.find_iter(&script).count(), 1);
        let lab = Lab::new();
        lab.tool(
            "curl",
            "#!/usr/bin/env bash\nprintf '%s' \"$DOWNLOAD\" > \"${@: -1}\"\n",
        );
        lab.tool(
            "docker",
            r#"#!/usr/bin/env bash
case "$*" in
    "compose version"*) echo v2.33.0 ;;
    "volume ls"*) [ "$VOLUMES" != unknown ] || exit 1; echo "$VOLUMES" ;;
    *" port "*) [ -n "$PUBLISHED" ] && echo "$PUBLISHED" ;;
    *) echo "$*" >> "$CALLS" ;;
esac
"#,
        );
        Self {
            script: checksum
                .replace(&script, format!("checksum={CHECKSUM}"))
                .into_owned(),
            lab,
        }
    }

    fn run(&self, download: &str, published: &str) -> Ran {
        self.run_beside("", download, published)
    }

    /// `volumes`: those that Docker lists of an earlier install. It fails on `unknown`.
    fn run_beside(&self, volumes: &str, download: &str, published: &str) -> Ran {
        let calls = self.lab.text("calls");
        let env = [
            ("DOWNLOAD", download),
            ("PUBLISHED", published),
            ("CALLS", calls.as_str()),
            ("VOLUMES", volumes),
        ];
        self.lab.run("bash", &self.script, "", &env)
    }
}

#[test]
fn a_second_install_downloads_and_overwrites_nothing() {
    let install = Install::new();
    let compose = install.lab.at("cashpilot/docker-compose.yml");
    let first = install.run(COMPOSE, "");
    assert!(first.ok(), "{}", first.err);
    let inode = compose.metadata().expect("the file").ino();
    assert!(install.run("a broken download", "").ok());
    assert_eq!(text(&compose), COMPOSE);
    assert_eq!(compose.metadata().expect("the file").ino(), inode);
    let once = [
        "compose -f docker-compose.yml pull --quiet",
        "compose -f docker-compose.yml up -d --pull missing",
    ];
    assert_eq!(install.lab.lines("calls"), [once, once].concat());
}

#[test]
fn the_install_ends_with_the_address_and_the_way_to_the_token() {
    for (published, address) in [
        ("127.0.0.1:8088", "http://127.0.0.1:8088"),
        ("0.0.0.0:8080", "http://localhost:8080"),
        ("[::]:8080", "http://localhost:8080"),
        ("0.0.0.0:8088\n[::]:8088", "http://localhost:8088"),
        ("", "http://localhost:8080"),
    ] {
        let ran = Install::new().run(COMPOSE, published);
        assert!(ran.ok(), "{}", ran.err);
        let end = format!(
            "Dashboard: {address}\n\
             On a first install, the setup token is in the server's log. Read it with:\n  \
             docker logs cashpilot-ui 2>&1 | grep 'Setup token'"
        );
        assert!(ran.out.ends_with(&end), "{published}: {}", ran.out);
    }
}

#[test]
fn a_broken_download_starts_nothing_and_leaves_nothing() {
    let install = Install::new();
    assert!(!install.run("a broken download", "").ok());
    assert_eq!(names(&install.lab.at("cashpilot")), [""; 0]);
    assert!(!install.lab.at("calls").exists());
}

#[test]
fn another_compose_file_is_kept_and_never_started() {
    let install = Install::new();
    let compose = install
        .lab
        .file("cashpilot/docker-compose.yml", "my own file");
    let ran = install.run(COMPOSE, "");
    assert!(!ran.ok());
    let why = "Existing docker-compose.yml differs from the release asset.";
    assert!(ran.err.contains(why), "{}", ran.err);
    assert_eq!(text(&compose), "my own file");
    assert!(!install.lab.at("calls").exists());
}

const SECRETS_IN_FILES: &str = "CASHPILOT_EARNER_SECRETS=file\n";

/// The services of an earlier install were made without secret files, so only a new one gets them.
#[test]
fn only_a_new_install_keeps_the_secrets_of_services_in_files() {
    let install = Install::new();
    assert!(install.run(COMPOSE, "").ok());
    assert_eq!(text(&install.lab.at("cashpilot/.env")), SECRETS_IN_FILES);

    for volumes in ["cashpilot_cashpilot_data", "unknown"] {
        let install = Install::new();
        assert!(install.run_beside(volumes, COMPOSE, "").ok(), "{volumes}");
        assert!(!install.lab.at("cashpilot/.env").exists(), "{volumes}");
    }

    let own = "CASHPILOT_UI_PORT=8088";
    let install = Install::new();
    let env = install.lab.file("cashpilot/.env", own);
    assert!(install.run(COMPOSE, "").ok());
    assert_eq!(text(&env), own);
}

#[test]
fn the_setting_gets_its_own_line() {
    let script = Install::new().script;
    let step = re(r"(?ms)^    if ! grep -q '\^CASHPILOT_EARNER_SECRETS=' \.env; then\n.*?^    fi$")
        .find(&script)
        .expect("the step that adds the setting")
        .as_str();
    for (before, after) in [
        ("", SECRETS_IN_FILES.to_owned()),
        ("A=1", format!("A=1\n{SECRETS_IN_FILES}")),
        ("A=1\n", format!("A=1\n{SECRETS_IN_FILES}")),
        (SECRETS_IN_FILES, SECRETS_IN_FILES.to_owned()),
    ] {
        let lab = Lab::new();
        let env = lab.file(".env", before);
        let ran = lab.run("bash", &format!("set -eu\n{step}"), "", &[]);
        assert!(ran.ok(), "{}", ran.err);
        assert_eq!(text(&env), after, "{before:?}");
    }
}
