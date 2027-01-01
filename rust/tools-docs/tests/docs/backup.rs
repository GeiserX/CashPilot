//! Runs the backup blocks of docs/backup-restore.md as they stand there.
use crate::shell::{Lab, Ran, block, blocks, mode, mode_of, names, shells, text};
use cashpilot_tools_docs::{re, read};
use std::{fs, thread, time::Duration};

pub const PAGE: &str = "docs/backup-restore.md";
const FIRST: &str = "20261111-031500";
const SECOND: &str = "20261111-031501";
const BOTH: &[&str] = &["bash", "zsh"];
/// The files that a server may not have yet.
const OPTIONAL: [&str; 3] = ["cashpilot.db-wal", ".secret_key", ".identity_key"];
const FILES: [(&str, &str); 5] = [
    ("cashpilot.db", "db"),
    ("cashpilot.db-wal", "wal"),
    (".fernet_key", "fernet"),
    (".secret_key", "secret"),
    (".identity_key", "identity"),
];

pub fn server_block() -> String {
    block(PAGE, r#"OUT="cashpilot-backup-$(date +%Y%m%d-%H%M%S)""#)
}

fn worker_block() -> String {
    block(
        PAGE,
        r#"BACKUP="cashpilot-worker-backup-$(date +%Y%m%d-%H%M%S)""#,
    )
}

/// A server whose /data is the folder `volume`, and an empty folder `work` for the backups.
struct Server(Lab);

impl Server {
    fn new() -> Self {
        let lab = Lab::new();
        lab.tool("docker", include_str!("fixtures/docker-backup.sh"));
        lab.folder("work");
        lab.folder("volume");
        date(&lab);
        Self(lab)
    }

    /// Fills /data anew, each file with its own text and `tag`.
    fn holds(&self, tag: &str, without: &str) {
        fs::remove_dir_all(self.0.at("volume")).expect("the old data goes");
        for (file, text) in FILES.iter().filter(|(file, _)| *file != without) {
            self.0
                .file(&format!("volume/{file}"), &format!("{text}-{tag}"));
        }
    }

    fn run(&self, shell: &str, block: &str, env: &[(&str, &str)]) -> Ran {
        let (data, log) = (self.0.text("volume"), self.0.text("log"));
        let own = [
            ("FAKE_DOCKER_DATA", data.as_str()),
            ("FAKE_DOCKER_LOG", &log),
        ];
        self.0.run(shell, block, "work", &[&own, env].concat())
    }

    fn back_up(&self, shell: &str, env: &[(&str, &str)]) -> Ran {
        self.run(shell, &server_block(), env)
    }

    fn saved(&self, stamp: &str, file: &str) -> String {
        text(&self.0.at(&format!("work/cashpilot-backup-{stamp}/{file}")))
    }

    fn calls(&self) -> Vec<String> {
        self.0.lines("log")
    }

    fn commands(&self) -> Vec<String> {
        self.calls()
            .iter()
            .filter_map(|line| Some(line.split_whitespace().next()?.to_owned()))
            .collect()
    }

    fn started_again(&self) -> bool {
        self.calls()
            .iter()
            .any(|line| line.starts_with("start cashpilot-ui"))
    }

    fn locked(&self) -> bool {
        self.0.at("volume/.restore.lock").exists()
    }
}

/// A `date` that lets a test decide whether two runs share a second.
fn date(lab: &Lab) {
    lab.tool(
        "date",
        &format!("#!/bin/sh\n[ \"$*\" = \"+%Y%m%d-%H%M%S\" ] || exit 99\necho \"${{FAKE_STAMP:-{FIRST}}}\"\n"),
    );
}

/// A `docker` function whose copies can be read by everybody. `identity` runs for the fleet key.
pub fn open_docker(identity: &str) -> String {
    let gone = |file: &str| {
        format!(
            "echo \"Error response from daemon: Could not find the file /data/{file} in container cashpilot-ui\" >&2; return 1"
        )
    };
    let wal = gone("cashpilot.db-wal");
    let identity = if identity == "gone" {
        gone(".identity_key")
    } else {
        identity.to_owned()
    };
    format!(
        r#"
docker() {{
  case "$1" in
    inspect) echo ui ;;
    run|stop|start) return 0 ;;
    cp)
      case "$2" in
        *cashpilot.db) printf 'db' > "$3"; chmod 644 "$3" ;;
        *cashpilot.db-wal) {wal} ;;
        *identity_key) {identity} ;;
        *) printf 'key' > "$3"; chmod 644 "$3" ;;
      esac
      ;;
    *) return 99 ;;
  esac
}}
"#
    )
}

const COPIED: &str = r#"printf 'key' > "$3"; chmod 644 "$3""#;

/// `.fernet_key` opens every password in the database, so nobody else may read the copies.
#[test]
fn a_backup_is_private_and_leaves_the_umask_alone() {
    let lab = Lab::new();
    let script = format!(
        "umask 022\n{}{}\necho \"umask=$(umask)\"\n",
        open_docker(COPIED),
        server_block()
    );
    let ran = lab.run("bash", &script, "", &[]);
    assert!(ran.ok(), "{}", ran.err);
    assert!(ran.out.contains("umask=0022"), "{}", ran.out);
    let folder = backup_in(&lab);
    let folder = lab.at(&folder);
    assert_eq!(mode_of(&folder), 0o700);
    let files = names(&folder);
    assert_eq!(
        files,
        [
            ".fernet_key",
            ".identity_key",
            ".secret_key",
            "cashpilot.db"
        ]
    );
    for file in files {
        assert_eq!(mode_of(&folder.join(&file)), 0o600, "{file}");
    }
}

pub fn backup_in(lab: &Lab) -> String {
    let mut found = names(&lab.at(""));
    found.retain(|name| name.starts_with("cashpilot-backup-"));
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

#[test]
fn a_server_without_a_fleet_key_still_gets_its_backup() {
    let lab = Lab::new();
    let ran = lab.run("bash", &(open_docker("gone") + &server_block()), "", &[]);
    assert!(ran.ok(), "{}", ran.err);
    assert!(ran.out.contains("no .identity_key"));
    assert_eq!(
        names(&lab.at(&backup_in(&lab))),
        [".fernet_key", ".secret_key", "cashpilot.db"]
    );
}

/// Only Docker's own words for a missing file mean that there is no key. After any other error the
/// backup would look complete and would not be.
#[test]
fn a_fleet_key_that_cannot_be_copied_stops_the_backup_and_keeps_the_last_one() {
    for said in [
        "copy failed",
        "Error response from daemon: container is not running",
        "permission denied",
        "failed to connect to the docker API at unix:///var/run/docker.sock: dial unix /var/run/docker.sock: connect: no such file or directory",
    ] {
        let lab = Lab::new();
        let old = format!("cashpilot-backup-{FIRST}");
        lab.file(&format!("{old}/.identity_key"), "the only good copy");
        let docker = open_docker(&format!("echo '{said}' >&2; return 1"));
        let ran = lab.run("bash", &(docker + &server_block()), "", &[]);
        assert!(!ran.ok(), "{said}: {}", ran.out);
        assert!(!ran.out.contains("no .identity_key") && !ran.out.contains("fleet port"));
        assert_eq!(names(&lab.at(&old)), [".identity_key"]);
        assert_eq!(
            text(&lab.at(&old).join(".identity_key")),
            "the only good copy"
        );
    }
}

#[test]
fn a_backup_leaves_a_running_restore_alone() {
    for shell in shells(BOTH) {
        for (image, state) in [
            ("3.7.4", "stopped"),
            ("3.7.4", "running"),
            ("4.0.0", "running"),
        ] {
            let server = Server::new();
            server.holds(image, "");
            server.0.file("volume/state", state);
            server.0.folder("volume/.restore.lock");
            let ran = server.back_up(shell, &[("FAKE_DOCKER_IMAGE", image)]);
            assert!(
                !ran.ok() && ran.err.contains(".restore.lock"),
                "{}",
                ran.err
            );
            assert!(server.locked());
            assert_eq!(text(&server.0.at("volume/state")), state);
            assert_eq!(names(&server.0.at("work")), [""; 0]);
            assert_eq!(server.commands(), ["inspect", "run", "run"]);
        }
    }
}

#[test]
fn a_second_backup_of_the_day_keeps_the_first() {
    for shell in shells(BOTH) {
        let server = Server::new();
        server.holds("v1", "");
        let ran = server.back_up(shell, &[]);
        assert!(ran.ok(), "{}", ran.err);
        let first = server.0.at(&format!("work/cashpilot-backup-{FIRST}"));
        for (file, text) in FILES {
            assert_eq!(server.saved(FIRST, file), format!("{text}-v1"));
            assert_eq!(mode_of(&first.join(file)), 0o600, "{file}");
        }
        let calls = server.calls();
        assert!(
            calls
                .iter()
                .any(|line| line.starts_with("stop cashpilot-ui"))
        );
        assert!(server.started_again() && !server.locked());
        assert!(calls[1].contains("mkdir /data/.restore.lock"));
        assert!(calls[calls.len() - 1].contains("rmdir /data/.restore.lock"));

        server.holds("v2", "");
        let ran = server.back_up(shell, &[("FAKE_STAMP", SECOND)]);
        assert!(ran.ok(), "{}", ran.err);
        assert_eq!(
            names(&server.0.at("work")),
            [FIRST, SECOND].map(|stamp| format!("cashpilot-backup-{stamp}"))
        );
        assert_eq!(server.saved(FIRST, "cashpilot.db"), "db-v1");
        assert_eq!(server.saved(FIRST, ".fernet_key"), "fernet-v1");
        assert_eq!(server.saved(SECOND, "cashpilot.db"), "db-v2");
    }
}

#[test]
fn a_backup_stops_before_docker_when_its_folder_exists() {
    for shell in shells(BOTH) {
        for end in ["", ".part"] {
            let server = Server::new();
            server.holds("new", "");
            let taken = format!("cashpilot-backup-{FIRST}{end}");
            let old = server
                .0
                .file(&format!("work/{taken}/cashpilot.db"), "db-old");
            let ran = server.back_up(shell, &[]);
            assert!(!ran.ok());
            assert!(ran.err.contains("already exists. Nothing was changed."));
            assert_eq!(names(&server.0.at("work")), [taken]);
            assert_eq!(text(&old), "db-old");
            assert_eq!(server.calls(), [""; 0]);
        }
    }
}

/// Another backup can finish between the first look at the folder and the lock.
#[test]
fn a_backup_looks_at_its_folder_again_inside_the_lock() {
    for shell in shells(BOTH) {
        let server = Server::new();
        server.holds("new", "");
        let first = server.0.at(&format!("work/cashpilot-backup-{FIRST}"));
        let path = first.display();
        let other = format!(
            "set -u\n[ -e \"{path}\" ] || {{ mkdir \"{path}\"; printf db-old > \"{path}/cashpilot.db\"; }}\n"
        );
        let docker = include_str!("fixtures/docker-backup.sh").replacen("set -u\n", &other, 1);
        server.0.tool("docker", &docker);
        let ran = server.back_up(shell, &[]);
        assert!(!ran.ok());
        assert!(ran.err.contains("already exists. Nothing was changed."));
        assert_eq!(
            names(&server.0.at("work")),
            [format!("cashpilot-backup-{FIRST}")]
        );
        assert_eq!(names(&first), ["cashpilot.db"]);
        assert_eq!(server.saved(FIRST, "cashpilot.db"), "db-old");
        assert!(!server.locked());
        assert_eq!(server.commands(), ["inspect", "run", "run"]);
    }
}

#[test]
fn a_file_that_the_server_does_not_have_is_left_out() {
    for shell in shells(BOTH) {
        for missing in OPTIONAL {
            let server = Server::new();
            server.holds("v1", missing);
            let ran = server.back_up(shell, &[]);
            assert!(ran.ok(), "{missing}: {}", ran.err);
            assert_eq!(server.saved(FIRST, "cashpilot.db"), "db-v1");
            let folder = server.0.at(&format!("work/cashpilot-backup-{FIRST}"));
            assert!(!names(&folder).contains(&missing.to_owned()));
        }
    }
}

/// A copy can fail for a full disk, and also because Docker is gone, whose words hold "no such file".
#[test]
fn a_failed_copy_keeps_the_last_backup_and_starts_the_server() {
    let disk = "Error response from daemon: no space left on device";
    let connection = "failed to connect to the docker API at unix:///var/run/docker.sock; check if the server supports the requested API version: dial unix /var/run/docker.sock: connect: no such file or directory";
    for shell in shells(BOTH) {
        for (said, files) in [
            (disk, FILES.map(|(file, _)| file).to_vec()),
            (connection, OPTIONAL.to_vec()),
        ] {
            let server = Server::new();
            server.holds("old", "");
            assert!(server.back_up(shell, &[]).ok());
            server.holds("new", "");
            for file in files {
                fs::write(server.0.at("log"), "").expect("an empty log");
                let ran = server.back_up(
                    shell,
                    &[
                        ("FAKE_DOCKER_FAIL_FILE", file),
                        ("FAKE_DOCKER_FAIL_MSG", said),
                        ("FAKE_STAMP", SECOND),
                    ],
                );
                assert!(!ran.ok(), "{file}: {said}");
                for (file, text) in FILES {
                    assert_eq!(server.saved(FIRST, file), format!("{text}-old"));
                }
                assert!(!server.locked() && server.started_again(), "{file}");
                // The next round uses the same name again.
                for left in names(&server.0.at("work")) {
                    if left.contains(SECOND) {
                        assert!(
                            left.ends_with(".part"),
                            "a failed backup looks complete: {left}"
                        );
                        fs::remove_dir_all(server.0.at("work").join(left)).expect("it goes");
                    }
                }
            }
        }
    }
}

#[test]
fn a_server_that_does_not_stop_or_start_fails_the_backup() {
    for shell in shells(BOTH) {
        let server = Server::new();
        server.holds("old", "");
        assert!(server.back_up(shell, &[]).ok());
        server.holds("new", "");
        let ran = server.back_up(
            shell,
            &[("FAKE_DOCKER_FAIL_STOP", "1"), ("FAKE_STAMP", SECOND)],
        );
        assert!(!ran.ok());
        assert_eq!(server.saved(FIRST, "cashpilot.db"), "db-old");

        // The backup itself is complete here, and the reader learns what to start.
        let server = Server::new();
        server.holds("v1", "");
        let ran = server.back_up(shell, &[("FAKE_DOCKER_FAIL_START", "1")]);
        assert!(!ran.ok());
        assert!((ran.out + &ran.err).contains(
            "cashpilot-ui may be stopped; docker start cashpilot-ui failed, start it manually"
        ));
        assert_eq!(server.saved(FIRST, "cashpilot.db"), "db-v1");
        assert_eq!(server.saved(FIRST, ".fernet_key"), "fernet-v1");

        let server = Server::new();
        let ran = server.run(shell, &worker_block(), &[("FAKE_DOCKER_FAIL_START", "1")]);
        assert!(!ran.ok());
        assert!(ran.err.contains(
            "cashpilot-worker may be stopped; docker start cashpilot-worker failed, start it manually"
        ));
        let starts = server.calls();
        let starts = starts
            .iter()
            .filter(|line| line.contains("start cashpilot-worker"));
        assert_eq!(starts.count(), 5);
    }
}

/// Ctrl-C ends the `docker stop` command, and the container still stops a moment later. The block
/// waits for that and starts it again, or the server would stay off.
#[test]
fn an_interrupted_stop_does_not_leave_the_container_off() {
    thread::scope(|scope| {
        for shell in shells(BOTH) {
            for (block, name) in [
                (server_block(), "cashpilot-ui"),
                (worker_block(), "cashpilot-worker"),
            ] {
                for interrupted in 1..=3 {
                    let block = block.clone();
                    scope.spawn(move || {
                        let lab = Lab::new();
                        lab.tool("docker", include_str!("fixtures/docker-slow-stop.sh"));
                        let old = lab.file(
                            &format!("work/cashpilot-backup-{FIRST}/cashpilot.db"),
                            "db-old",
                        );
                        let state = lab.file("state", "running");
                        let times = interrupted.to_string();
                        let ran = lab.run(
                            shell,
                            &block,
                            "work",
                            &[
                                ("FAKE_DOCKER_LOG", &lab.text("log")),
                                ("FAKE_STATE_FILE", &lab.text("state")),
                                ("FAKE_INTERRUPTED", &times),
                            ],
                        );
                        // Longer than the container needs to stop, if the block did not wait for it.
                        thread::sleep(Duration::from_millis(400));
                        let calls = lab.lines("log");
                        assert!(!ran.ok());
                        assert_eq!(text(&state), "running", "{shell} {name}: {calls:?}");
                        let count =
                            |call: String| calls.iter().filter(|line| **line == call).count();
                        assert_eq!(count(format!("stop {name}")), interrupted + 1, "{calls:?}");
                        assert_eq!(count(format!("start {name}")), 2, "{calls:?}");
                        assert_eq!(text(&old), "db-old");
                    });
                }
            }
        }
    });
}

#[test]
fn a_signal_during_the_copy_does_not_leave_the_container_off() {
    for (block, name) in [
        (server_block(), "cashpilot-ui"),
        (worker_block(), "cashpilot-worker"),
    ] {
        let trap = block.find("trap '' INT HUP TERM");
        assert!(trap.is_some() && trap < block.find("docker stop"), "{name}");
        for shell in shells(BOTH) {
            let lab = Lab::new();
            lab.tool("docker", include_str!("fixtures/docker-signal.sh"));
            let ran = lab.run(shell, &block, "", &[("FAKE_DOCKER_LOG", &lab.text("log"))]);
            assert!(!ran.ok());
            assert!(
                lab.lines("log").contains(&format!("start {name}")),
                "{shell} {name}"
            );
        }
    }
}

/// The block that copies the compose file and `.env`. It stands on two pages.
fn settings_block(page: &str) -> String {
    let page = read(page);
    let mut found = blocks(&page);
    found.retain(|block| block.contains("cashpilot-settings-"));
    assert_eq!(found.len(), 1);
    // In a list each line of the block has the same blanks in front.
    let block = found.remove(0);
    let indent = block
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or_default();
    block
        .trim_end()
        .lines()
        .map(|line| format!("{}\n", line.get(indent..).unwrap_or_default()))
        .collect()
}

#[test]
fn a_copy_of_the_settings_is_private_and_keeps_the_last_one() {
    let block = settings_block(PAGE);
    assert_eq!(block, settings_block("UPGRADING.md"));
    for shell in shells(BOTH) {
        let lab = Lab::new();
        date(&lab);
        let home = lab.folder("home");
        lab.folder("install");
        let copy = |block: &str, stamp: &str| {
            let home = lab.text("home");
            lab.run(
                shell,
                block,
                "install",
                &[("HOME", &home), ("FAKE_STAMP", stamp)],
            )
        };
        let ran = copy(&block, FIRST);
        assert!(!ran.ok());
        assert!(ran.err.contains("docker-compose.yml is not in this folder"));
        assert_eq!(names(&home), [""; 0]);

        lab.file("install/docker-compose.yml", "services: {}\n");
        mode(&lab.file("install/.env", "KEY=1\n"), 0o644);
        assert!(copy(&block, FIRST).ok());
        let first = home.join(format!("cashpilot-settings-{FIRST}"));
        assert_eq!(names(&first), [".env", "docker-compose.yml"]);
        assert_eq!(mode_of(&first), 0o700);
        for file in names(&first) {
            assert_eq!(mode_of(&first.join(file)), 0o600);
        }

        lab.file("install/.env", "KEY=2\n");
        assert!(!copy(&block, FIRST).ok());
        assert!(copy(&block, SECOND).ok());
        assert_eq!(text(&first.join(".env")), "KEY=1\n");
        let second = home.join(format!("cashpilot-settings-{SECOND}"));
        assert_eq!(text(&second.join(".env")), "KEY=2\n");

        // The reader puts another name of the compose file into the first line.
        fs::rename(
            lab.at("install/docker-compose.yml"),
            lab.at("install/compose.yaml"),
        )
        .expect("renamed");
        let renamed = block.replacen("COMPOSE=docker-compose.yml", "COMPOSE=compose.yaml", 1);
        assert!(copy(&renamed, "20261111-031502").ok());
        let third = home.join("cashpilot-settings-20261111-031502");
        assert_eq!(names(&third), [".env", "compose.yaml"]);
        for file in names(&third) {
            assert_eq!(mode_of(&third.join(file)), 0o600);
        }
    }
}

/// The 4.x images have no Python, so the check of a backup names an image of 3.x itself.
#[test]
fn the_check_of_a_backup_runs_on_any_install_and_names_what_is_missing() {
    let block = block(PAGE, "Encrypted values verified:") + "echo still-here";
    for shell in shells(BOTH) {
        let lab = Lab::new();
        lab.tool("docker", "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$LOG\"\n");
        lab.file("saved/.fernet_key", "k");
        lab.file("saved/cashpilot.db", "d");
        let log = lab.text("log");
        for (out, said) in [
            ("", "OUT is empty"),
            ("gone", "Missing or empty file: gone/.fernet_key"),
        ] {
            let ran = lab.run(shell, &block, "", &[("OUT", out), ("LOG", &log)]);
            assert!(ran.err.contains(said), "{}", ran.err);
            // The reader's own shell runs this, so it must not close.
            assert_eq!(ran.out.trim(), "still-here");
            assert_eq!(lab.lines("log"), [""; 0]);
        }
        let ran = lab.run(shell, &block, "", &[("OUT", "saved"), ("LOG", &log)]);
        assert_eq!(ran.err, "");
        let args = lab.lines("log");
        assert_eq!(args[0], "run");
        assert!(!args.contains(&"inspect".to_owned()));
        let script = args.iter().position(|arg| arg == "-c").expect("-c");
        assert!(
            re(r"^drumsergio/cashpilot:3\.\d+\.\d+$").is_match(&args[script - 1]),
            "{}",
            args[script - 1]
        );
    }
}

/// The bash of macOS ends `$( )` at the `)` of a case pattern that has no `(` in front.
#[test]
fn the_check_of_the_workers_folder_can_be_read_by_the_bash_of_macos() {
    let page = read(PAGE);
    let (_, check) = page.split_once("ON_VOLUME=\"$(").expect("the check");
    let (check, _) = check.split_once("done)").expect("its end");
    let patterns: Vec<_> = re(r"\bcase .*? in (\S)")
        .captures_iter(check)
        .map(|found| found[1].to_owned())
        .collect();
    assert_eq!(patterns, ["("]);
}
