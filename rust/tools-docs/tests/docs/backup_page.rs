//! docs/backup-restore.md names the files, volumes and log lines that the server really has.
//! A reader follows this page when something is already broken.
use crate::site::pages_in_the_menu;
use cashpilot_tools_docs::{files, re, read};

const PAGE: &str = "docs/backup-restore.md";

/// The Rust sources that open the database and the keys, as one text.
fn sources() -> String {
    let mut names = files("rust/crates/store-server/src", &[".rs"]);
    names.extend(files("rust/crates/account-schema/src", &[".rs"]));
    names.extend(["main", "listener", "users_cli"].map(|f| format!("rust/apps/server/src/{f}.rs")));
    let text: String = names.iter().map(|name| read(name)).collect();
    // A backslash at the end of a line joins a string to its next line.
    re(r"\\\n\s*").replace_all(&text, "").into_owned()
}

#[test]
fn the_page_is_in_the_menu_and_the_other_backup_page_links_it() {
    assert!(pages_in_the_menu().contains(&"backup-restore.md".to_owned()));
    assert!(read("docs/backup.md").contains("backup-restore.md"));
}

#[test]
fn the_page_names_the_real_files_and_volumes() {
    let (page, sources, compose) = (read(PAGE), sources(), read("docker-compose.yml"));
    for (file, code) in [
        ("cashpilot.db", r#".join("cashpilot.db")"#),
        (
            ".fernet_key",
            r#"FERNET_KEY_FILENAME: &str = ".fernet_key""#,
        ),
        (".secret_key", r#"data_dir.join(".secret_key")"#),
    ] {
        assert!(sources.contains(code), "the server no longer uses {file}");
        assert!(page.contains(file), "{PAGE}: {file}");
    }
    for volume in ["cashpilot_data", "cashpilot_worker_data", "cashpilot_fleet"] {
        assert!(compose.contains(volume), "docker-compose.yml: {volume}");
        assert!(page.contains(volume), "{PAGE}: {volume}");
    }
}

#[test]
fn the_page_says_what_a_lost_key_means() {
    let page = read(PAGE);
    let lower = page.to_lowercase();
    assert!(
        lower.contains("permanently undecryptable") || lower.contains("permanently unreadable")
    );
    // Two keys with almost the same name. Only one of them opens the stored passwords.
    assert!(page.contains("CASHPILOT_SECRET_KEY") && page.contains("CASHPILOT_ENCRYPTION_KEY"));
    assert!(page.contains("as sensitive as the server"));
    assert!(page.contains("integrity_check"));
}

/// The server writes .secret_key only when CASHPILOT_SECRET_KEY is not set, so many installs have
/// no such file. A plain copy of it would stop the whole backup or restore.
#[test]
fn both_recipes_work_without_the_session_key() {
    let listener = read("rust/apps/server/src/listener.rs");
    let from_env = listener.find(r#"read_env_secret_with_source(env, "CASHPILOT_SECRET_KEY""#);
    let from_file = listener.find(r#"data_dir.join(".secret_key")"#);
    assert!(
        from_env.is_some() && from_env < from_file,
        "the order of the two sources"
    );

    let page = read(PAGE);
    assert!(page.contains("may not exist"));
    let (before, restore) = page.split_once("## Restore").expect("Restore");
    let (_, backup) = before.split_once("## Backup").expect("Backup");
    assert!(backup.lines().any(|line| line.contains("cp_opt")
        && line.contains(r#"cashpilot-ui:/data/.secret_key "$OUT.part/.secret_key""#)));
    assert!(backup.contains("Could not find the file /data/"));
    assert!(restore.contains("[ -f /backup/.secret_key ]"));
}

/// Pieces of the quoted log lines that the sources do not hold, or that the page does not quote.
fn unknown_log_lines(page: &str, sources: &str) -> Vec<&'static str> {
    let (_, logs) = page
        .split_once("### What the logs should say")
        .expect("the logs");
    let (logs, _) = logs
        .split_once("### Restoring the key from a secret instead")
        .expect("the end of the logs");
    let quoted: Vec<_> = re(r"(?ms)^```\n(.*?)\n```$")
        .captures_iter(logs)
        .map(|block| block[1].to_owned())
        .collect();
    assert_eq!(quoted.len(), 5, "{quoted:?}");
    [
        "cashpilot-server ready on ",
        "server startup failed: ",
        "unsupported schema version ",
        "SQLite operation failed",
        "credential-encryption key from ",
        " decrypts none of the ",
        " encrypted credential(s), but no key was found in CASHPILOT_ENCRYPTION_KEY_FILE, ",
        ", or CASHPILOT_ENCRYPTION_KEY; refusing to mint a new key (set CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true to start anyway)",
    ]
    .into_iter()
    .filter(|part| !sources.contains(part) || !quoted.iter().any(|line| line.contains(part)))
    .collect()
}

#[test]
fn every_quoted_log_line_is_one_that_the_server_writes() {
    let (page, sources) = (read(PAGE), sources());
    assert_eq!(unknown_log_lines(&page, &sources), [""; 0]);
    let changed = sources.replace("server startup failed: ", "could not start: ");
    assert_eq!(
        unknown_log_lines(&page, &changed),
        ["server startup failed: "]
    );
    for python in [
        "no migration needed this boot",
        "Schema now at version",
        "RuntimeError",
    ] {
        assert!(!page.contains(python), "a line of the 3.x server: {python}");
    }
}
