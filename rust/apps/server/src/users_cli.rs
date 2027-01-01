//! Account recovery command (`cashpilot-server users ...`, 3.x `python -m app.users`).
//!
//! Port of `app/users.py`:
//! - `users list`
//! - `users reset-password [USERNAME]`
//! - `users rename OLD NEW`
//! - `users rotate-session-key`
//!
//! Standalone safety rules (matching `app/users.py:11-29`):
//! - Never creates `cashpilot.db`, `.fernet_key`, or `.secret_key` (except `rotate-session-key`).
//! - Opens SQLite with `SQLITE_OPEN_READ_WRITE` (never `SQLITE_OPEN_CREATE`), validates schema
//!   version and required `users` columns before writing, and refuses an empty `users` table.
//! - When run as root on Unix, drops privileges to the database file's owner so `-wal`, `-shm`,
//!   and `.secret_key` never become root-owned.

use base64::Engine as _;
use cashpilot_config::Env;
use cashpilot_server_auth::hash_password;
use cashpilot_socket_policy::priv_drop;
use cashpilot_store_server::SCHEMA_VERSION;
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, ErrorCode, OpenFlags, TransactionBehavior};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Registration rule for usernames (`app/users.py:48-49`).
pub const USERNAME_RULE: &str = "3-32 characters: letters, digits, _ and -";
pub const DEFAULT_DATA_DIR: &str = "/data";
pub const SECRET_KEY_FILE: &str = ".secret_key";
pub const RESTART_HINT: &str =
    "docker restart <container> (cashpilot-ui in the stock compose file).";
pub const EMPTY_TABLE: &str =
    "No users exist. Restart the container and use the setup token from its log.";

const REQUIRED_USER_COLUMNS: &[&str] =
    &["id", "username", "role", "password", "password_changed_at"];
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// Registration rule: `^[a-zA-Z0-9_-]{3,32}$` (`app/users.py:69-70`).
pub fn valid_username(name: &str) -> bool {
    let bytes = name.as_bytes();
    (3..=32).contains(&bytes.len())
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 48 random bytes URL-safe base64 without padding, matching `secrets.token_urlsafe(48)`.
pub fn new_secret_key() -> Result<String, String> {
    random_urlsafe(48)
}

/// 18 random bytes URL-safe base64 without padding, matching `secrets.token_urlsafe(18)`.
fn new_random_password() -> Result<String, String> {
    random_urlsafe(18)
}

fn random_urlsafe(num_bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; num_bytes];
    SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| "system randomness unavailable".to_owned())?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&buf))
}

/// Resolve `<CASHPILOT_DATA_DIR or /data>/cashpilot.db` (`app/users.py:78-79`).
pub fn db_path(env: &Env) -> PathBuf {
    let dir = env
        .raw("CASHPILOT_DATA_DIR")
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_DATA_DIR);
    PathBuf::from(dir).join("cashpilot.db")
}

/// Collect positional arguments following Python `argparse` rules: `--` ends option parsing
/// anywhere in the list, while any `-`-prefixed token before `--` is rejected as an option.
fn collect_positionals(args: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(args.len());
    let mut after_double_dash = false;
    for arg in args {
        if !after_double_dash {
            if arg == "--" {
                after_double_dash = true;
                continue;
            }
            if arg.starts_with('-') {
                return Err(format!("unrecognized arguments: {arg}\n{}", usage_text()));
            }
        }
        out.push(arg.clone());
    }
    Ok(out)
}

#[derive(Debug, PartialEq, Eq)]
enum Subcommand {
    List,
    ResetPassword { username: Option<String> },
    Rename { old: String, new: String },
    RotateSessionKey,
    Help,
}

fn usage_text() -> &'static str {
    "usage: cashpilot users <list|reset-password [USERNAME]|rename OLD NEW|rotate-session-key>"
}

fn parse_args(args: &[String]) -> Result<Subcommand, String> {
    let Some(first) = args.first().map(String::as_str) else {
        return Err(usage_text().to_owned());
    };
    match first {
        "-h" | "--help" => Ok(Subcommand::Help),
        "list" => {
            let rest = &args[1..];
            if rest.len() == 1 && matches!(rest[0].as_str(), "-h" | "--help") {
                return Ok(Subcommand::Help);
            }
            if !rest.is_empty() {
                return Err(format!(
                    "unrecognized arguments: {}\n{}",
                    rest.join(" "),
                    usage_text()
                ));
            }
            Ok(Subcommand::List)
        }
        "reset-password" => {
            let rest = &args[1..];
            if rest.len() == 1 && matches!(rest[0].as_str(), "-h" | "--help") {
                return Ok(Subcommand::Help);
            }
            let pos = collect_positionals(rest)?;
            match pos.as_slice() {
                [] => Ok(Subcommand::ResetPassword { username: None }),
                [name] => Ok(Subcommand::ResetPassword {
                    username: Some(name.clone()),
                }),
                _ => Err(format!(
                    "unrecognized arguments: {}\n{}",
                    pos[1..].join(" "),
                    usage_text()
                )),
            }
        }
        "rename" => {
            let rest = &args[1..];
            if rest.len() == 1 && matches!(rest[0].as_str(), "-h" | "--help") {
                return Ok(Subcommand::Help);
            }
            let pos = collect_positionals(rest)?;
            match pos.as_slice() {
                [old, new] => Ok(Subcommand::Rename {
                    old: old.clone(),
                    new: new.clone(),
                }),
                _ => Err(format!(
                    "usage: cashpilot users rename OLD NEW\n{}",
                    usage_text()
                )),
            }
        }
        "rotate-session-key" => {
            let rest = &args[1..];
            if rest.len() == 1 && matches!(rest[0].as_str(), "-h" | "--help") {
                return Ok(Subcommand::Help);
            }
            if !rest.is_empty() {
                return Err(format!(
                    "unrecognized arguments: {}\n{}",
                    rest.join(" "),
                    usage_text()
                ));
            }
            Ok(Subcommand::RotateSessionKey)
        }
        other => Err(format!("invalid choice: {other:?}\n{}", usage_text())),
    }
}

struct UserRow {
    id: i64,
    username: String,
    role: String,
}

fn open_existing_db(path: &Path, busy_timeout: Duration) -> Result<Connection, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    conn.busy_timeout(busy_timeout)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;

    // Check readability and schema version without creating or mutating anything.
    let user_version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    if user_version > SCHEMA_VERSION {
        return Err(format!(
            "{}: database schema version {user_version} is newer than this CashPilotClub version supports (max {SCHEMA_VERSION}); upgrade CashPilotClub first",
            path.display()
        ));
    }

    // Verify this is actually a CashPilot database with the expected `users` table & columns.
    let cols: HashSet<String> = {
        let mut stmt = conn
            .prepare("PRAGMA table_info(users)")
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        stmt.query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?
            .collect::<Result<HashSet<_>, _>>()
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?
    };
    if cols.is_empty()
        || !REQUIRED_USER_COLUMNS
            .iter()
            .all(|required| cols.contains(*required))
    {
        return Err(format!(
            "{}: not a CashPilotClub database (missing users table or required columns)",
            path.display()
        ));
    }
    Ok(conn)
}

fn load_users(conn: &Connection) -> Result<Vec<UserRow>, rusqlite::Error> {
    let mut stmt = conn.prepare("SELECT id, username, role FROM users ORDER BY id")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(UserRow {
                id: r.get(0)?,
                username: r.get(1)?,
                role: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn print_users(rows: &[UserRow], stdout: &mut dyn Write) -> Result<(), String> {
    writeln!(stdout, "{:>4}  {:<32}  ROLE", "ID", "USERNAME")
        .map_err(|e| format!("failed to write user list: {e}"))?;
    for r in rows {
        writeln!(stdout, "{:>4}  {:<32}  {}", r.id, r.username, r.role)
            .map_err(|e| format!("failed to write user list: {e}"))?;
    }
    stdout
        .flush()
        .map_err(|e| format!("failed to write user list: {e}"))?;
    Ok(())
}

fn py_repr_str(s: &str) -> String {
    // Match Python's `'...'` quoting for simple strings used in error messages.
    if !s.contains('\'') {
        format!("'{s}'")
    } else {
        format!("{s:?}")
    }
}

fn now_unix_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn cmd_reset_password(
    conn: &mut Connection,
    rows: &[UserRow],
    username: Option<&str>,
    stdout: &mut dyn Write,
) -> Result<(), String> {
    let target = match username {
        None => {
            let owners: Vec<&UserRow> = rows.iter().filter(|r| r.role == "owner").collect();
            if owners.len() != 1 {
                let _ = print_users(rows, stdout);
                return Err(
                    "Name the user to reset: cashpilot users reset-password USERNAME".to_owned(),
                );
            }
            owners[0]
        }
        Some(wanted) => match rows.iter().find(|r| r.username == wanted) {
            Some(found) => found,
            None => {
                let _ = print_users(rows, stdout);
                return Err(format!(
                    "No user named {}. Usernames are case-sensitive.",
                    py_repr_str(wanted)
                ));
            }
        },
    };

    let generated = new_random_password()?;
    let hashed = hash_password(&generated).map_err(|e| format!("failed to hash password: {e}"))?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("database transaction failed: {e}"))?;
    // Read the clock after the wait for the write lock: a sign-in with the old password
    // during that wait must also end.
    let now = now_unix_seconds();
    tx.execute(
        "UPDATE users SET password = ?1, password_changed_at = ?2 WHERE id = ?3",
        rusqlite::params![hashed, now, target.id],
    )
    .map_err(|e| format!("failed to update password: {e}"))?;
    tx.commit()
        .map_err(|e| format!("failed to commit password update: {e}"))?;

    let name = &target.username;
    writeln!(stdout, "New password for {name}: {generated}").and_then(|()| stdout.flush()).map_err(
        |e| {
            format!(
                "the password for {name} was changed, but could not be printed ({e}); run reset-password again"
            )
        },
    )?;
    let _ = writeln!(
        stdout,
        "Sign in, then change it from the avatar menu. This password is not shown again."
    );
    let _ = writeln!(
        stdout,
        "Every browser that was signed in as {name} is signed out."
    );
    Ok(())
}

fn cmd_rename(
    conn: &mut Connection,
    old: &str,
    new: &str,
    stdout: &mut dyn Write,
) -> Result<(), String> {
    if !valid_username(new) {
        return Err(format!(
            "{} is not a valid username ({USERNAME_RULE}).",
            py_repr_str(new)
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("database transaction failed: {e}"))?;
    let updated = match tx.execute(
        "UPDATE users SET username = ?1 WHERE username = ?2",
        rusqlite::params![new, old],
    ) {
        Ok(n) => n,
        Err(rusqlite::Error::SqliteFailure(err, _))
            if err.code == ErrorCode::ConstraintViolation =>
        {
            return Err(format!(
                "The username {} is already taken.",
                py_repr_str(new)
            ));
        }
        Err(e) => return Err(format!("failed to rename user: {e}")),
    };
    if updated == 0 {
        return Err(format!(
            "No user named {}. Usernames are case-sensitive.",
            py_repr_str(old)
        ));
    }
    tx.commit()
        .map_err(|e| format!("failed to commit rename: {e}"))?;
    let _ = writeln!(
        stdout,
        "Renamed {old} to {new}. Sign out and back in to see the new name."
    );
    Ok(())
}

fn create_temp_secret_file(dir: &Path) -> io::Result<(PathBuf, fs::File)> {
    for _ in 0..32 {
        let suffix = random_urlsafe(8).map_err(io::Error::other)?;
        let candidate = dir.join(format!("{SECRET_KEY_FILE}.{suffix}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate temporary session key file",
    ))
}

fn rotate_session_key(
    db: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<(), String> {
    let parent = db
        .parent()
        .ok_or_else(|| format!("cannot write a new session key for {}", db.display()))?;
    let key_file = parent.join(SECRET_KEY_FILE);
    let new_key = new_secret_key()?;

    let (tmp_path, mut tmp_file) = create_temp_secret_file(parent).map_err(|e| {
        format!(
            "cannot write a new session key in {}: {e}",
            parent.display()
        )
    })?;

    let write_res = (|| -> io::Result<()> {
        priv_drop::fchown_if_root(&tmp_file, db)?;
        tmp_file.write_all(new_key.as_bytes())?;
        tmp_file.flush()?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        fs::rename(&tmp_path, &key_file)?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "cannot write a new session key in {}: {e}",
            parent.display()
        ));
    }

    // Best-effort parent directory fsync: key is already in place, so warn only.
    if let Err(e) = cashpilot_backup::sync_dir(parent) {
        let _ = writeln!(
            stderr,
            "warning: the new key is in place, but {} could not be synced: {e}",
            parent.display()
        );
    }

    let _ = writeln!(stdout, "Wrote a new session key to {}.", key_file.display());
    let _ = writeln!(
        stdout,
        "Restart the UI container to sign out every browser, including cookies signed with the old key: {RESTART_HINT} Until then the running app keeps the old key."
    );
    let _ = writeln!(
        stdout,
        "Everyone signs in again with their password. Saved credentials are not affected."
    );
    Ok(())
}

/// Core runner with injected I/O and busy timeout for unit/integration tests.
pub fn run_with_io(
    env: &Env,
    args: &[String],
    busy_timeout: Duration,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let cmd = match parse_args(args) {
        Ok(c) => c,
        Err(msg) => {
            let _ = writeln!(stderr, "{msg}");
            return 2;
        }
    };
    if cmd == Subcommand::Help {
        let _ = writeln!(stdout, "{}", usage_text());
        return 0;
    }

    if cmd == Subcommand::RotateSessionKey
        && let Some((var_name, _)) = crate::listener::env_session_secret_key(env)
    {
        let _ = writeln!(
            stderr,
            "error: {var_name} is set, so the session key comes from the environment. Change it there (a new random value), then recreate the UI container. Nothing was written."
        );
        return 1;
    }

    let path = db_path(env);
    if !path.is_file() {
        let _ = writeln!(
            stderr,
            "error: no database at {}. Run this in the CashPilot UI container, or set CASHPILOT_DATA_DIR to the folder that holds cashpilot.db.",
            path.display()
        );
        return 1;
    }

    if cmd == Subcommand::RotateSessionKey {
        if let Err(e) = priv_drop::drop_privileges_to_owner(&path) {
            let _ = writeln!(
                stderr,
                "error: cannot write a new session key in {}: {e}",
                path.parent().unwrap_or(&path).display()
            );
            return 1;
        }
        return match rotate_session_key(&path, stdout, stderr) {
            Ok(()) => 0,
            Err(msg) => {
                let _ = writeln!(stderr, "error: {msg}");
                1
            }
        };
    }

    if let Err(e) = priv_drop::drop_privileges_to_owner(&path) {
        let _ = writeln!(stderr, "error: cannot open {}: {e}", path.display());
        return 1;
    }
    let mut conn = match open_existing_db(&path, busy_timeout) {
        Ok(c) => c,
        Err(msg) => {
            let _ = writeln!(stderr, "error: {msg}");
            return 1;
        }
    };
    let rows = match load_users(&conn) {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(stderr, "error: {}: {e}", path.display());
            return 1;
        }
    };
    if rows.is_empty() {
        let _ = writeln!(stderr, "error: {EMPTY_TABLE}");
        return 1;
    }

    let result = match cmd {
        Subcommand::List => print_users(&rows, stdout),
        Subcommand::ResetPassword { username } => {
            cmd_reset_password(&mut conn, &rows, username.as_deref(), stdout)
        }
        Subcommand::Rename { old, new } => cmd_rename(&mut conn, &old, &new, stdout),
        Subcommand::RotateSessionKey | Subcommand::Help => unreachable!(),
    };
    match result {
        Ok(()) => 0,
        Err(msg) => {
            let _ = writeln!(stderr, "error: {msg}");
            1
        }
    }
}

/// CLI entrypoint called by `apps/server/src/main.rs` when argv[1] == "users".
pub fn maybe_run_cli(env: &Env) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "users" {
        return None;
    }
    let rest: Vec<String> = match args.map(|a| a.into_string()).collect() {
        Ok(v) => v,
        Err(_) => {
            eprintln!("{}", usage_text());
            return Some(ExitCode::from(2));
        }
    };
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    let code = run_with_io(env, &rest, DEFAULT_BUSY_TIMEOUT, &mut stdout, &mut stderr);
    Some(ExitCode::from(code))
}
