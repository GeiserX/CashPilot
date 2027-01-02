//! Integration tests for `cashpilot-server users ...` (3.x `python -m app.users`).

use cashpilot_config::Env;
use cashpilot_server::users_cli;
use cashpilot_server_auth::verify_password;
use cashpilot_store_server::{OpenOptions, ServerStore};
use rusqlite::{Connection, TransactionBehavior};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn server_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cashpilot-server")
}

fn make_db(dir: &Path, users: &[(&str, &str)]) -> PathBuf {
    let store = ServerStore::open(
        dir,
        OpenOptions {
            allow_ephemeral_key: true,
            ..OpenOptions::default()
        },
    )
    .expect("open ServerStore")
    .0;
    let placeholder_hash = "x";
    store
        .with_connection_mut(|conn| -> rusqlite::Result<()> {
            for (name, role) in users {
                conn.execute(
                    "INSERT INTO users (username, password, role, password_changed_at) VALUES (?1, ?2, ?3, 0)",
                    rusqlite::params![name, placeholder_hash, role],
                )?;
            }
            Ok(())
        })
        .expect("seed users");
    drop(store);
    dir.join("cashpilot.db")
}

fn read_user_row(db: &Path, username: &str) -> Option<(i64, String, String, f64)> {
    let conn = Connection::open(db).expect("open db");
    conn.query_row(
        "SELECT id, password, role, COALESCE(password_changed_at, 0) FROM users WHERE username = ?1",
        [username],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .ok()
}

fn run_bin(data_dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(server_bin());
    cmd.arg("users").args(args);
    cmd.env("CASHPILOT_DATA_DIR", data_dir);
    cmd.env_remove("CASHPILOT_SECRET_KEY");
    cmd.env_remove("CASHPILOT_SECRET_KEY_FILE");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn cashpilot-server users");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn list_prints_id_username_role_never_hash() {
    let tmp = tempfile::tempdir().unwrap();
    make_db(tmp.path(), &[("alice", "owner"), ("bob", "viewer")]);
    let (code, stdout, stderr) = run_bin(tmp.path(), &["list"], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("alice") && stdout.contains("owner"));
    assert!(stdout.contains("bob") && stdout.contains("viewer"));
    assert!(!stdout.contains("$2b$"));
    assert!(!stdout.contains(" x\n"));
}

#[test]
fn reset_password_picks_lone_owner_updates_hash_and_epoch() {
    let tmp = tempfile::tempdir().unwrap();
    let db = make_db(tmp.path(), &[("alice", "owner"), ("bob", "viewer")]);
    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        - 1.0;

    let (code, stdout, stderr) = run_bin(tmp.path(), &["reset-password"], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("Sign in, then change it from the avatar menu"));
    assert!(stdout.contains("Every browser that was signed in as alice is signed out."));
    assert!(!stdout.contains("docker restart"));

    let new_pw = stdout
        .lines()
        .find_map(|l| l.strip_prefix("New password for alice: "))
        .expect("printed password line")
        .trim()
        .to_owned();
    assert!(!new_pw.is_empty());

    let (_, hash, _, changed_at) = read_user_row(&db, "alice").expect("alice row");
    assert!(verify_password(&new_pw, &hash), "hash must verify");
    assert!(changed_at >= before, "password_changed_at must advance");
    assert_eq!(read_user_row(&db, "bob").unwrap().1, "x");
}

#[test]
fn reset_password_named_user_and_dash_prefixed_username() {
    let tmp = tempfile::tempdir().unwrap();
    let db = make_db(tmp.path(), &[("alice", "owner"), ("-bob", "viewer")]);

    let (code, stdout, stderr) = run_bin(tmp.path(), &["reset-password", "--", "-bob"], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let new_pw = stdout
        .lines()
        .find_map(|l| l.strip_prefix("New password for -bob: "))
        .expect("printed password")
        .trim();
    assert!(verify_password(
        new_pw,
        &read_user_row(&db, "-bob").unwrap().1
    ));
    assert_eq!(read_user_row(&db, "alice").unwrap().1, "x");
}

#[test]
fn reset_password_two_owners_and_unknown_name_fail_with_list() {
    let tmp = tempfile::tempdir().unwrap();
    let db = make_db(tmp.path(), &[("alice", "owner"), ("carol", "owner")]);

    let (code, stdout, stderr) = run_bin(tmp.path(), &["reset-password"], &[]);
    assert_eq!(code, 1);
    assert!(stdout.contains("alice") && stdout.contains("carol"));
    assert!(stderr.contains("Name the user to reset"));
    assert_eq!(read_user_row(&db, "alice").unwrap().1, "x");

    // Case-sensitive unknown username
    let (code2, stdout2, stderr2) = run_bin(tmp.path(), &["reset-password", "Alice"], &[]);
    assert_eq!(code2, 1);
    assert!(stdout2.contains("alice"));
    assert!(stderr2.contains("case-sensitive"));
}

#[test]
fn empty_users_table_refused() {
    let tmp = tempfile::tempdir().unwrap();
    make_db(tmp.path(), &[]);
    let (code, _, stderr) = run_bin(tmp.path(), &["reset-password"], &[]);
    assert_eq!(code, 1);
    assert!(stderr.contains(users_cli::EMPTY_TABLE), "stderr: {stderr}");
}

#[test]
fn rename_valid_invalid_clash_and_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    let db = make_db(tmp.path(), &[("alice", "owner"), ("bob", "viewer")]);

    let (code, stdout, stderr) = run_bin(tmp.path(), &["rename", "alice", "alice_2"], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("Renamed alice to alice_2"));
    assert!(read_user_row(&db, "alice").is_none());
    assert_eq!(read_user_row(&db, "alice_2").unwrap().2, "owner");

    let long_name = "a".repeat(33);
    for bad in ["ab", long_name.as_str(), "has space", "bad!", "abc\n"] {
        let (c, _, _) = run_bin(tmp.path(), &["rename", "alice_2", bad], &[]);
        assert_eq!(c, 1, "bad username {bad:?} must fail");
    }

    let (c_clash, _, err_clash) = run_bin(tmp.path(), &["rename", "alice_2", "bob"], &[]);
    assert_eq!(c_clash, 1);
    assert!(err_clash.contains("bob") && err_clash.contains("already taken"));

    let (c_miss, _, err_miss) = run_bin(tmp.path(), &["rename", "nobody", "someone"], &[]);
    assert_eq!(c_miss, 1);
    assert!(err_miss.contains("nobody"));
}

#[test]
fn rotate_session_key_atomic_permissions_env_guard_and_fernet_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    make_db(tmp.path(), &[("alice", "owner")]);
    let fernet = tmp.path().join(".fernet_key");
    fs::write(&fernet, "fixture-fernet-marker").unwrap();
    let secret_file = tmp.path().join(".secret_key");
    fs::write(&secret_file, "old-session-key-fixture").unwrap();

    // Refuses when CASHPILOT_SECRET_KEY is set to a non-default value.
    let (code_env, _, err_env) = run_bin(
        tmp.path(),
        &["rotate-session-key"],
        &[("CASHPILOT_SECRET_KEY", "fixture-env-secret-value")],
    );
    assert_eq!(code_env, 1);
    assert!(err_env.contains("CASHPILOT_SECRET_KEY is set"));
    assert_eq!(
        fs::read_to_string(&secret_file).unwrap(),
        "old-session-key-fixture"
    );

    // Succeeds when unset (or known default).
    let (code, stdout, stderr) = run_bin(tmp.path(), &["rotate-session-key"], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("Wrote a new session key"));
    assert!(stdout.contains("Saved credentials are not affected."));
    let new_key = fs::read_to_string(&secret_file).unwrap();
    assert_ne!(new_key, "old-session-key-fixture");
    assert_eq!(new_key.len(), 64);
    assert_eq!(
        fs::read_to_string(&fernet).unwrap(),
        "fixture-fernet-marker"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&secret_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, ".secret_key must be 0600");
    }
}

#[test]
fn missing_locked_newer_and_foreign_databases_fail_without_creating_or_modifying() {
    // 1. Missing database: nothing created.
    let empty_dir = tempfile::tempdir().unwrap();
    let (code, _, stderr) = run_bin(empty_dir.path(), &["list"], &[]);
    assert_eq!(code, 1);
    assert!(stderr.contains("cashpilot.db"));
    assert!(!empty_dir.path().join("cashpilot.db").exists());
    assert!(!empty_dir.path().join(".fernet_key").exists());
    assert!(!empty_dir.path().join(".secret_key").exists());

    // 2. Non-SQLite file: fails cleanly and bytes are untouched.
    let junk_dir = tempfile::tempdir().unwrap();
    let junk_db = junk_dir.path().join("cashpilot.db");
    let junk_bytes = b"not a sqlite file at all";
    fs::write(&junk_db, junk_bytes).unwrap();
    let (code, _, stderr) = run_bin(junk_dir.path(), &["list"], &[]);
    assert_eq!(code, 1);
    assert!(stderr.contains("error:"));
    assert_eq!(fs::read(&junk_db).unwrap(), junk_bytes);

    // 3. Foreign SQLite database (no users table): fails cleanly and untouched.
    let foreign_dir = tempfile::tempdir().unwrap();
    let foreign_db = foreign_dir.path().join("cashpilot.db");
    {
        let c = Connection::open(&foreign_db).unwrap();
        c.execute("CREATE TABLE other (k TEXT)", []).unwrap();
    }
    let before_foreign = fs::read(&foreign_db).unwrap();
    let (code, _, stderr) = run_bin(foreign_dir.path(), &["list"], &[]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains("not a CashPilotClub database"),
        "stderr: {stderr}"
    );
    assert_eq!(fs::read(&foreign_db).unwrap(), before_foreign);

    // 4. Newer schema version: fails cleanly and untouched.
    let newer_dir = tempfile::tempdir().unwrap();
    let newer_db = make_db(newer_dir.path(), &[("alice", "owner")]);
    {
        let c = Connection::open(&newer_db).unwrap();
        c.pragma_update(None, "user_version", 999).unwrap();
    }
    let (code, _, stderr) = run_bin(newer_dir.path(), &["reset-password"], &[]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains("999") && stderr.contains("newer"),
        "stderr: {stderr}"
    );
    assert_eq!(read_user_row(&newer_db, "alice").unwrap().1, "x");

    // 5. Locked database: a write fails cleanly via run_with_io with short busy timeout.
    let locked_dir = tempfile::tempdir().unwrap();
    let locked_db = make_db(locked_dir.path(), &[("alice", "owner")]);
    let mut holder = Connection::open(&locked_db).unwrap();
    let tx = holder
        .transaction_with_behavior(TransactionBehavior::Exclusive)
        .unwrap();
    let env = Env::from_pairs([(
        "CASHPILOT_DATA_DIR",
        locked_dir.path().to_string_lossy().into_owned(),
    )]);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = users_cli::run_with_io(
        &env,
        &["reset-password".to_owned(), "alice".to_owned()],
        Duration::from_millis(50),
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    let err_s = String::from_utf8_lossy(&err);
    assert!(
        err_s.contains("locked") || err_s.contains("busy"),
        "err: {err_s}"
    );
    drop(tx);
    drop(holder);
    assert_eq!(read_user_row(&locked_db, "alice").unwrap().1, "x");
}

#[cfg(unix)]
#[test]
fn preserves_db_permissions_and_works_via_compat_python_script() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db = make_db(tmp.path(), &[("alice", "owner")]);
    fs::set_permissions(&db, fs::Permissions::from_mode(0o640)).unwrap();

    let script_src =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/docker/compat-python.sh");
    let shim_copy = tmp.path().join("compat-python.sh");
    let shim_text = fs::read_to_string(&script_src)
        .unwrap()
        .replace("/app/cashpilot-server", server_bin());
    fs::write(&shim_copy, shim_text).unwrap();
    let out = Command::new("sh")
        .arg(&shim_copy)
        .args(["-m", "app.users", "list"])
        .env("CASHPILOT_DATA_DIR", tmp.path())
        .output()
        .expect("run compat-python.sh");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("alice") && stdout.contains("owner"));

    let mode_after = fs::metadata(&db).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode_after, 0o640, "db permissions must stay unchanged");
}

/// The way back in after a lost password asks for no password at all, for an owner too.
#[cfg(unix)]
#[test]
fn compat_python_command_resets_a_lost_owner_password() {
    let tmp = tempfile::tempdir().unwrap();
    let db = make_db(tmp.path(), &[("alice", "owner"), ("bob", "owner")]);
    let script_src =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/docker/compat-python.sh");
    let shim = tmp.path().join("compat-python.sh");
    let text = fs::read_to_string(script_src).unwrap();
    fs::write(&shim, text.replace("/app/cashpilot-server", server_bin())).unwrap();
    let out = Command::new("sh")
        .arg(&shim)
        .args(["-m", "app.users", "reset-password", "bob"])
        .env("CASHPILOT_DATA_DIR", tmp.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run compat-python.sh");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr: {stderr}");
    let new_pw = stdout
        .lines()
        .find_map(|l| l.strip_prefix("New password for bob: "))
        .expect("printed password line")
        .trim();
    let (_, hash, role, _) = read_user_row(&db, "bob").expect("bob row");
    assert!(
        verify_password(new_pw, &hash),
        "the printed password must sign in"
    );
    assert_eq!(role, "owner");
    assert_eq!(read_user_row(&db, "alice").unwrap().1, "x");
}

#[test]
fn works_while_server_is_running_and_reset_invalidates_sessions_on_restart() {
    use cashpilot_config::secrets::Secret;
    use cashpilot_server_auth::{Role, SecureCookiePolicy, SessionManager};

    let tmp = tempfile::tempdir().unwrap();
    let secret_key = "fixture-secret-key-for-session-check";
    fs::write(tmp.path().join(".secret_key"), secret_key).unwrap();

    // Open a live ServerStore (simulating a running server holding WAL connection + lock).
    let (store, _) = ServerStore::open(
        tmp.path(),
        OpenOptions {
            allow_ephemeral_key: true,
            ..OpenOptions::default()
        },
    )
    .unwrap();
    let old_pw = "fixture-old-pass-123";
    let old_hash = cashpilot_server_auth::hash_password(old_pw).unwrap();
    store
        .with_connection_mut(|conn| -> rusqlite::Result<()> {
            conn.execute(
                "INSERT INTO users (username, password, role, password_changed_at) VALUES ('alice', ?1, 'owner', 0)",
                [old_hash],
            )?;
            Ok(())
        })
        .unwrap();

    // Issue a session cookie before the reset (timestamped 5s in the past so iat < changed_at).
    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        - 5.0;
    let sessions_before =
        SessionManager::new(&Secret::new(secret_key), 0.0, SecureCookiePolicy::Never);
    let cookie = sessions_before.create_token_at(1, "alice", Role::Owner, before);
    assert!(sessions_before.decode_token(&cookie).is_some());

    // Run `cashpilot-server users reset-password alice` WHILE ServerStore is open and active.
    let (code, stdout, stderr) = run_bin(tmp.path(), &["reset-password", "alice"], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let new_pw = stdout
        .lines()
        .find_map(|l| l.strip_prefix("New password for alice: "))
        .expect("new password line")
        .trim();

    // Server restarts and warms session epochs from DB (`password_changed_at`).
    let changed_at: f64 = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT password_changed_at FROM users WHERE username = 'alice'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    let stored_hash: String = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT password FROM users WHERE username = 'alice'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(verify_password(new_pw, &stored_hash));
    assert!(!verify_password(old_pw, &stored_hash));

    let sessions_after =
        SessionManager::new(&Secret::new(secret_key), 0.0, SecureCookiePolicy::Never);
    // Warm epoch with password_changed_at (as startup_sync::warm_session_epochs does).
    sessions_after.set_user_pwd_epoch(1, changed_at);
    assert!(
        sessions_after.decode_token(&cookie).is_none(),
        "pre-reset session cookie must be rejected after restart"
    );

    // Rotate session key while stopped: old cookie rejected even without password_changed_at.
    drop(store);
    let (rot_code, _, rot_err) = run_bin(tmp.path(), &["rotate-session-key"], &[]);
    assert_eq!(rot_code, 0, "stderr: {rot_err}");
    let rotated_key = fs::read_to_string(tmp.path().join(".secret_key")).unwrap();
    let sessions_rotated =
        SessionManager::new(&Secret::new(&rotated_key), 0.0, SecureCookiePolicy::Never);
    assert!(
        sessions_rotated.decode_token(&cookie).is_none(),
        "cookie signed with old key must be rejected after rotate-session-key"
    );
    // No temporary `.secret_key.*.tmp` file may be left behind.
    let leftover_tmps: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "temporary key files left behind: {leftover_tmps:?}"
    );
}

#[test]
fn reset_password_random_differs_and_closed_stdout_returns_error() {
    use cashpilot_config::Env;
    use cashpilot_server::users_cli;
    use std::io;
    use std::time::Duration;

    struct FailingWriter;
    impl io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdout closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdout closed"))
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    make_db(tmp.path(), &[("alice", "owner")]);

    let (c1, out1, err1) = run_bin(tmp.path(), &["reset-password", "alice"], &[]);
    assert_eq!(c1, 0, "stderr: {err1}");
    let pw1 = out1
        .lines()
        .find_map(|l| l.strip_prefix("New password for alice: "))
        .expect("pw1")
        .trim()
        .to_owned();

    let (c2, out2, err2) = run_bin(tmp.path(), &["reset-password", "alice"], &[]);
    assert_eq!(c2, 0, "stderr: {err2}");
    let pw2 = out2
        .lines()
        .find_map(|l| l.strip_prefix("New password for alice: "))
        .expect("pw2")
        .trim()
        .to_owned();
    assert_ne!(pw1, pw2, "random passwords must differ between runs");

    // Failing stdout must return exit 1 and report the error on stderr.
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", tmp.path().to_str().unwrap())]);
    let mut err_buf = Vec::new();
    let code = users_cli::run_with_io(
        &env,
        &["reset-password".to_owned(), "alice".to_owned()],
        Duration::from_secs(5),
        &mut FailingWriter,
        &mut err_buf,
    );
    assert_eq!(code, 1);
    let err_str = String::from_utf8_lossy(&err_buf);
    assert!(
        err_str.contains("could not be printed"),
        "expected print failure error on stderr, got: {err_str}"
    );
}

#[test]
fn list_closed_stdout_returns_error() {
    use cashpilot_config::Env;
    use cashpilot_server::users_cli;
    use std::io;
    use std::time::Duration;

    struct FailingWriter;
    impl io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdout closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdout closed"))
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    make_db(tmp.path(), &[("alice", "owner")]);

    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", tmp.path().to_str().unwrap())]);
    let mut err_buf = Vec::new();
    let code = users_cli::run_with_io(
        &env,
        &["list".to_owned()],
        Duration::from_secs(5),
        &mut FailingWriter,
        &mut err_buf,
    );
    assert_eq!(code, 1, "list must return exit 1 when stdout fails");
    let err_str = String::from_utf8_lossy(&err_buf);
    assert!(
        err_str.contains("stdout closed"),
        "expected write error on stderr, got: {err_str}"
    );
}

#[test]
fn rename_dash_prefixed_target_requires_double_dash() {
    let tmp = tempfile::tempdir().unwrap();
    make_db(tmp.path(), &[("alice", "owner")]);

    // Without `--`, `-dash2` is rejected as an unrecognized flag (exit 2).
    let (c_bad, _, _) = run_bin(tmp.path(), &["rename", "alice", "-dash2"], &[]);
    assert_eq!(c_bad, 2);

    // With `--` before `-dash2`, rename succeeds (exit 0).
    let (c_ok, out_ok, err_ok) = run_bin(tmp.path(), &["rename", "alice", "--", "-dash2"], &[]);
    assert_eq!(c_ok, 0, "stderr: {err_ok}");
    assert!(out_ok.contains("Renamed alice to -dash2"));
}

#[cfg(unix)]
#[test]
fn rotate_session_key_respects_secret_key_file_placeholders_and_real_server_restart() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let fleet_dir = tmp.path().join("fleet");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&fleet_dir).unwrap();

    // Seed a real ServerStore with one owner `alice`.
    let login_pw = "fixture-login-pass-987654";
    {
        let (store, _) = ServerStore::open(
            &data_dir,
            OpenOptions {
                allow_ephemeral_key: true,
                ..OpenOptions::default()
            },
        )
        .unwrap();
        let hash = cashpilot_server_auth::hash_password(login_pw).unwrap();
        store
            .with_connection_mut(|conn| -> rusqlite::Result<()> {
                conn.execute(
                    "INSERT INTO users (username, password, role, password_changed_at) VALUES ('alice', ?1, 'owner', 0)",
                    [hash],
                )?;
                Ok(())
            })
            .unwrap();
    }

    // 1. CASHPILOT_SECRET_KEY_FILE with a real key refuses, writes nothing, and names the variable.
    let key_file = tmp.path().join("ext_secret_key");
    let external_value = "fixture-external-file-secret-key-0123456789abcdef";
    fs::write(&key_file, format!("{external_value}\n")).unwrap();
    let (c_file, _, err_file) = run_bin(
        &data_dir,
        &["rotate-session-key"],
        &[("CASHPILOT_SECRET_KEY_FILE", key_file.to_str().unwrap())],
    );
    assert_eq!(
        c_file, 1,
        "must refuse when CASHPILOT_SECRET_KEY_FILE is set"
    );
    assert!(
        err_file.contains("CASHPILOT_SECRET_KEY_FILE"),
        "error must name CASHPILOT_SECRET_KEY_FILE, got: {err_file}"
    );
    assert!(
        !data_dir.join(".secret_key").exists(),
        ".secret_key must not be written on refusal"
    );

    // 2. Placeholder with surrounding spaces or blank CASHPILOT_SECRET_KEY is ignored (matches server).
    for ignored in [" changeme ", "   "] {
        let (c_ign, _, err_ign) = run_bin(
            &data_dir,
            &["rotate-session-key"],
            &[("CASHPILOT_SECRET_KEY", ignored)],
        );
        assert_eq!(
            c_ign, 0,
            "placeholder {ignored:?} should be ignored: {err_ign}"
        );
    }
    assert!(data_dir.join(".secret_key").is_file());

    // 3. Real server start without env vars: log in, rotate, restart -> old cookie returns 401.
    let quotes = TcpListener::bind("127.0.0.1:0").unwrap();
    let quotes_base = format!("http://{}", quotes.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in quotes.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 1024];
                let mut head = Vec::new();
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            });
        }
    });

    let spawn_server = |data: &std::path::Path, fleet: &std::path::Path, qbase: &str| {
        let mut child = Command::new(server_bin())
            .args(["serve", "--host", "127.0.0.1", "--port", "0"])
            .env_clear()
            .env("CASHPILOT_TEST_QUOTES_BASE", qbase)
            .env("CASHPILOT_DATA_DIR", data)
            .env("CASHPILOT_FLEET_DIR", fleet)
            .env("CASHPILOT_FLEET_PORT", "off")
            .env("CASHPILOT_UPDATE_CHECK", "false")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn server");
        let stderr = child.stderr.take().unwrap();
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        let mut addr = None;
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if let Some(rest) = line.split("cashpilot-server ready on ").nth(1) {
                let tok = rest.split_whitespace().next().unwrap_or("");
                let a = tok.strip_prefix("http://").unwrap_or(tok);
                if !a.is_empty() {
                    addr = Some(a.to_owned());
                    break;
                }
            }
        }
        (child, addr.expect("server ready addr"))
    };

    let http_req = |addr: &str, req: &str| -> String {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    };

    let (mut srv1, addr1) = spawn_server(&data_dir, &fleet_dir, &quotes_base);
    let body = format!("username=alice&password={login_pw}");
    let login_resp = http_req(
        &addr1,
        &format!(
            "POST /login HTTP/1.1\r\nHost: {addr1}\r\nOrigin: http://{addr1}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(
        login_resp.starts_with("HTTP/1.1 303") || login_resp.starts_with("HTTP/1.1 200"),
        "login: {login_resp}"
    );
    let cookie = login_resp
        .lines()
        .find_map(|l| {
            let low = l.to_ascii_lowercase();
            low.starts_with("set-cookie:").then(|| {
                l.split_once(':')
                    .unwrap()
                    .1
                    .trim()
                    .split(';')
                    .next()
                    .unwrap()
                    .to_owned()
            })
        })
        .expect("session cookie");

    // Cookie works before rotation.
    let me_before = http_req(
        &addr1,
        &format!(
            "GET /api/preferences HTTP/1.1\r\nHost: {addr1}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert!(
        me_before.starts_with("HTTP/1.1 200"),
        "me before: {me_before}"
    );

    // Rotate session key, stop server 1, start server 2.
    let (rc_rot, _, err_rot) = run_bin(&data_dir, &["rotate-session-key"], &[]);
    assert_eq!(rc_rot, 0, "rotate: {err_rot}");
    let _ = Command::new("kill")
        .args(["-TERM", &srv1.id().to_string()])
        .status();
    let _ = srv1.wait();

    let (mut srv2, addr2) = spawn_server(&data_dir, &fleet_dir, &quotes_base);
    let me_after = http_req(
        &addr2,
        &format!(
            "GET /api/preferences HTTP/1.1\r\nHost: {addr2}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
        ),
    );
    let _ = Command::new("kill")
        .args(["-TERM", &srv2.id().to_string()])
        .status();
    let _ = srv2.wait();
    assert!(
        me_after.starts_with("HTTP/1.1 401"),
        "old cookie must return 401 after rotate + restart, got: {me_after}"
    );
}

#[cfg(unix)]
#[test]
fn root_drops_privileges_to_db_owner_or_skips_when_non_root() {
    let uid_out = Command::new("id").arg("-u").output().unwrap();
    let uid = String::from_utf8_lossy(&uid_out.stdout).trim().to_owned();
    if uid != "0" {
        eprintln!(
            "SKIPPED root_drops_privileges_to_db_owner_or_skips_when_non_root: requires root (current euid={uid})"
        );
        return;
    }
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    make_db(tmp.path(), &[("alice", "owner")]);
    let db = tmp.path().join("cashpilot.db");
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let st = Command::new("chown")
        .args([
            "65534:65534",
            tmp.path().to_str().unwrap(),
            db.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(st.success());
    let (code, _, stderr) = run_bin(tmp.path(), &["rotate-session-key"], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let meta = fs::metadata(tmp.path().join(".secret_key")).unwrap();
    assert_eq!(meta.uid(), 65534);
    assert_eq!(meta.gid(), 65534);
}

#[test]
fn a_session_key_that_cannot_be_written_leaves_the_folder_as_it_was() {
    let names = |dir: &Path| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains("secret_key"))
            .collect();
        names.sort();
        names
    };
    // The new key is written, then cannot take its place: a folder is there.
    let tmp = tempfile::tempdir().unwrap();
    make_db(tmp.path(), &[("alice", "owner")]);
    let key = tmp.path().join(".secret_key");
    fs::create_dir(&key).unwrap();
    fs::write(key.join("old"), "kept").unwrap();
    let (code, stdout, stderr) = run_bin(tmp.path(), &["rotate-session-key"], &[]);
    assert_eq!(code, 1, "{stdout}");
    assert!(
        stderr.contains("cannot write a new session key"),
        "{stderr}"
    );
    assert!(!stdout.contains("Wrote a new session key"), "{stdout}");
    assert_eq!(fs::read_to_string(key.join("old")).unwrap(), "kept");
    assert_eq!(
        names(tmp.path()),
        [".secret_key"],
        "a temporary file stayed"
    );

    // A folder with no database is the wrong folder.
    let empty = tempfile::tempdir().unwrap();
    let (code, _, stderr) = run_bin(empty.path(), &["rotate-session-key"], &[]);
    assert_eq!(code, 1);
    assert!(stderr.contains("cashpilot.db"), "{stderr}");
    assert_eq!(fs::read_dir(empty.path()).unwrap().count(), 0);
}
