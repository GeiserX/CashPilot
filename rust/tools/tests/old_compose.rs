//! The copies of the install files for older Compose versions, made by the real program.
//!
//! The last test runs Docker Compose itself, so it is ignored here. The `install-files` job of
//! .github/workflows/test.yml runs it on the files that release-assets.sh renders:
//!
//!     COMPOSE_2_20_1=<binary> INSTALL_FILES=<folder> cargo test -p cashpilot-tools -- --ignored

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FILES: [(&str, &str); 2] = [
    ("docker-compose.yml", "docker-compose.old-compose.yml"),
    (
        "docker-compose.worker.yml",
        "docker-compose.worker.old-compose.yml",
    ),
];
const LONG_FORM: &str = "    env_file:\n      - path: .env\n        required: false\n";

/// A new empty folder for one test.
fn folder(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

/// A main file of this repository. Git can check it out with CRLF on Windows.
fn main_file(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(path.join(name))
        .unwrap()
        .replace("\r\n", "\n")
}

/// The copy that the program makes of `text`, or its error message.
fn copy_of(test: &str, name: &str, text: &str) -> Result<String, String> {
    let dir = folder(test);
    fs::write(dir.join(name), text).unwrap();
    let done = Command::new(env!("CARGO_BIN_EXE_cashpilot-tools"))
        .arg("old-compose")
        .args([dir.join(name), dir.join("copy.yml")])
        .output()
        .unwrap();
    if done.status.success() {
        return Ok(fs::read_to_string(dir.join("copy.yml")).unwrap());
    }
    assert!(!dir.join("copy.yml").exists(), "a refused file has a copy");
    Err(String::from_utf8(done.stderr).unwrap())
}

/// The header comment and the rest. The rest starts at the first line that is not a comment.
fn split(text: &str) -> (Vec<&str>, Vec<&str>) {
    let mut header: Vec<&str> = text.lines().collect();
    let body = header.split_off(header.iter().position(|l| !l.starts_with('#')).unwrap());
    (header, body)
}

/// Compare the two files line by line, without the program's own rules.
fn only_env_file_differs(main: &str, copy: &str) -> Result<(), String> {
    let (main, copy) = (split(main).1, split(copy).1);
    let same = |(a, b): &(&&str, &&str)| a == b;
    let start = main.iter().zip(&copy).take_while(same).count();
    let (main, copy) = (&main[start..], &copy[start..]);
    let end = main
        .iter()
        .rev()
        .zip(copy.iter().rev())
        .take_while(same)
        .count();
    let (main, copy) = (&main[..main.len() - end], &copy[..copy.len() - end]);
    if main.join("\n") + "\n" == LONG_FORM && copy == ["    env_file: .env"] {
        Ok(())
    } else {
        Err(format!("main file: {main:#?}\ncopy: {copy:#?}"))
    }
}

#[test]
fn only_the_env_file_form_and_the_header_differ() {
    for (main, _) in FILES {
        let text = main_file(main);
        let copy = copy_of("differ", main, &text).unwrap();
        only_env_file_differs(&text, &copy).unwrap();
        // The comparison itself must see one more changed line, before and after the block.
        for (from, to) in [
            ("container_name: cashpilot-worker", "container_name: other"),
            ("name: cashpilot-owned", "name: other"),
        ] {
            let changed = copy.replacen(from, to, 1);
            assert_ne!(changed, copy);
            assert!(only_env_file_differs(&text, &changed).is_err(), "{from}");
        }
    }
}

#[test]
fn the_header_of_a_copy_is_true_for_the_copy() {
    for (main, name) in FILES {
        let copy = copy_of("header", main, &main_file(main)).unwrap();
        let header = split(&copy).0.join("\n");
        assert!(header.contains(&format!("This is {name}")), "{header}");
        assert!(header.contains("2.20.1 to 2.23.3") && header.contains(".env"));
        assert!(!header.contains("2.24.0 or newer") && !header.contains("required: false"));
        for command in header.split("docker compose ").skip(1) {
            assert!(command.starts_with(&format!("-f {name} ")), "{command}");
        }
    }
}

#[test]
fn a_main_file_with_another_shape_is_refused() {
    for (name, _) in FILES {
        let main = main_file(name);
        let once = |from: &str, to: &str| {
            assert_eq!(main.matches(from).count(), 1, "{from}");
            main.replace(from, to)
        };
        for (text, reason) in [
            (once(LONG_FORM, ""), "expected one env_file block, found 0"),
            (
                once(LONG_FORM, &LONG_FORM.repeat(2)),
                "expected one env_file block, found 2",
            ),
            (
                once("\n        required: false", "\n        required: true"),
                "expected these lines once, found them 0 times",
            ),
            (
                once(LONG_FORM, "    env_file: [{path: .env, required: false}]\n"),
                "expected these lines once, found them 0 times",
            ),
            (
                once(LONG_FORM, &format!("{LONG_FORM}      - more.env\n")),
                "more lines than expected",
            ),
            (
                once("Compose 2.24.0 or newer", "Compose 2.99.0 or newer"),
                "expected these lines once, found them 0 times",
            ),
        ] {
            let error = copy_of("shape", name, &text).unwrap_err();
            assert!(error.contains(name) && error.contains(reason), "{error}");
        }
    }
}

#[test]
fn another_file_is_refused() {
    let error = copy_of("other", "docker-compose.build.yml", "").unwrap_err();
    assert!(error.contains("not a main install file"), "{error}");
}

/// `docker compose` is the version that is installed. The other one is 2.20.1.
fn compose(old: bool) -> Command {
    if old {
        return Command::new(std::env::var_os("COMPOSE_2_20_1").expect("COMPOSE_2_20_1"));
    }
    let mut command = Command::new("docker");
    command.arg("compose");
    command
}

fn config(old: bool, dir: &Path, file: &str) -> Output {
    compose(old)
        .args(["-p", "cashpilot", "-f", file, "config"])
        .current_dir(dir)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap().trim()
}

#[test]
#[ignore = "needs Docker Compose, its version 2.20.1 and the rendered install files"]
fn real_compose_reads_a_copy_as_it_reads_the_main_file() {
    let version = |old| {
        let done = compose(old).args(["version", "--short"]).output().unwrap();
        text(&done.stdout).trim_start_matches('v').to_owned()
    };
    assert_eq!(version(true), "2.20.1");
    println!("compared with Compose {}", version(false));

    let files = PathBuf::from(std::env::var_os("INSTALL_FILES").expect("INSTALL_FILES"));
    for (main, copy) in FILES {
        let dir = folder("real");
        for name in [main, copy] {
            fs::copy(files.join(name), dir.join(name)).unwrap();
        }
        let read = |name| fs::read_to_string(dir.join(name)).unwrap();
        only_env_file_differs(&read(main), &read(copy)).unwrap();

        // Without .env the copy stops, with the message that the guide explains.
        let stopped = config(true, &dir, copy);
        assert!(!stopped.status.success());
        let message = text(&stopped.stderr);
        println!("{copy} without .env on 2.20.1: {message}");
        assert!(message.starts_with("Failed to load "));
        assert!(message.ends_with("/.env: no such file or directory"));

        for env in [
            "",
            "CASHPILOT_EARNER_SECRETS=file\nCASHPILOT_UI_PORT=8088\nTZ=Europe/Madrid\n\
             PLAIN=a b#c\nQUOTED=\"x $TZ\"\nSINGLE='$TZ'\nEMPTY=\n",
        ] {
            fs::write(dir.join(".env"), env).unwrap();
            // The reason for the copy: 2.20.1 cannot read the main file.
            let refused = config(true, &dir, main);
            assert!(!refused.status.success(), "2.20.1 reads {main}");
            println!("{main} on 2.20.1: {}", text(&refused.stderr));
            assert!(text(&refused.stderr).contains("env_file.0 must be a string"));

            let old = config(true, &dir, copy);
            assert!(old.status.success(), "{}", text(&old.stderr));

            let expected = config(false, &dir, main);
            let made = config(false, &dir, copy);
            assert!(expected.status.success(), "{}", text(&expected.stderr));
            assert!(made.status.success(), "{}", text(&made.stderr));
            assert_eq!(text(&made.stdout), text(&expected.stdout), "{copy}");
            for line in env.lines().filter(|line| line.starts_with("CASHPILOT_E")) {
                let value = line.replace('=', ": ");
                assert!(text(&made.stdout).contains(&value), "{value} was not read");
                assert!(text(&old.stdout).contains(&value), "{value} was not read");
            }

            // The comparison must be able to fail.
            fs::write(
                dir.join("changed.yml"),
                read(copy).replace("mem_limit: 256m", "mem_limit: 255m"),
            )
            .unwrap();
            let changed = config(false, &dir, "changed.yml");
            assert!(changed.status.success() && changed.stdout != expected.stdout);
        }
    }
}
