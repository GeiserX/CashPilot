use std::{env, path::Path, process::ExitCode};

use cashpilot_store_server::{
    BackupSpec, CredentialMigration, MigrateLock, OpenOptions, PRE_4_0_BACKUP_NAME, SCHEMA_VERSION,
    SERVER_DB_FILENAME, ServerStore, check_database_recoverable, check_no_restore_in_progress,
    create_pre_upgrade_backup, db_has_legacy_plaintext_credentials_readonly, migrate,
    resolve_fernet_key_for_db, upgrade_existing_to_v4, validate_existing_db_readonly,
    verify_encryption_key_matches,
};
use rusqlite::{Connection, OpenFlags};

fn env_flag(name: &str) -> bool {
    env::var(name).ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// The data directory that holds `db_path`.
fn db_data_dir(db_path: &Path) -> &Path {
    db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Why `upgrade --database` needs the key even when only the schema is behind.
const KEY_PREREQUISITE: &str = "upgrade --database also encrypts the stored credentials, so it needs the encryption key the server runs with (CASHPILOT_ENCRYPTION_KEY_FILE, CASHPILOT_ENCRYPTION_KEY or the data folder's .fernet_key)";

/// An error message as logs show it: the data directory it names goes through redaction, so a
/// credential in that path (`/srv/u:secret@host-data`) never reaches stderr.
fn shown_error(error: &str, data_dir: &Path) -> String {
    cashpilot_config::redact_message_naming_dir(error, data_dir)
}

fn upgrade_database_and_credentials(db_path: &Path) -> Result<(), String> {
    if db_path.as_os_str().is_empty() || db_path == Path::new(":memory:") {
        return Err("expected a database file path".to_owned());
    }
    let db_name = db_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "database file name must be valid UTF-8".to_owned())?;
    let data_dir = db_data_dir(db_path);
    // Hold `.migrate.lock` from validation through credential conversion, bound to the canonical
    // data directory captured at acquisition so a retargeted symlink cannot redirect the upgrade,
    // and refuse to upgrade a data directory whose last restore did not finish.
    let lock = MigrateLock::try_acquire(data_dir).map_err(|e| e.to_string())?;
    let canonical_dir = lock.root().to_path_buf();
    let data_dir = canonical_dir.as_path();
    let db_path_buf = data_dir.join(db_name);
    let db_path = db_path_buf.as_path();
    check_no_restore_in_progress(data_dir).map_err(|e| e.to_string())?;

    // Before any SQLite open: refuse a zero-byte or damaged DB with recovery sidecars so
    // opening it cannot delete committed WAL frames.
    check_database_recoverable(db_path).map_err(|e| e.to_string())?;

    // Validate existing regular DB + CashPilot schema layout read-only BEFORE resolving or
    // minting any key, so foreign or missing DBs never cause `.fernet_key` to be created.
    validate_existing_db_readonly(db_path).map_err(|e| e.to_string())?;
    let has_plaintext =
        db_has_legacy_plaintext_credentials_readonly(db_path).map_err(|e| e.to_string())?;

    // The recovery point a guarded start takes, before anything here writes and before a key
    // is minted. Reserve `pre-4.0.0` for the canonical `cashpilot.db`; custom database files
    // get their own single-file backup label so they never overwrite the server's rollback
    // snapshot. Gate on pending plaintext conversion as well as schema version.
    let mut spec = if db_name == SERVER_DB_FILENAME {
        BackupSpec::server(data_dir, PRE_4_0_BACKUP_NAME)
    } else {
        BackupSpec::custom_database(data_dir, db_name)
    };
    if has_plaintext {
        spec.skip_if_user_version_at_least = Some(SCHEMA_VERSION + 1);
    }
    create_pre_upgrade_backup(&spec, &lock).map_err(|e| e.to_string())?;

    let key_file_env = env::var("CASHPILOT_ENCRYPTION_KEY_FILE").ok();
    let key_env = env::var("CASHPILOT_ENCRYPTION_KEY").ok();
    let allow_ephemeral = env_flag("CASHPILOT_ALLOW_EPHEMERAL_KEY");
    let accept_unreadable = env_flag("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS");

    let key_file_path = key_file_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    // F5: Resolve and verify the encryption key read-only BEFORE migrating the schema so a
    // wrong or missing key leaves the database version untouched.
    let resolved = resolve_fernet_key_for_db(
        data_dir,
        db_path,
        key_file_path,
        key_env.as_deref(),
        allow_ephemeral,
        accept_unreadable,
    )
    .map_err(|e| format!("{e}; {KEY_PREREQUISITE}"))?;
    verify_encryption_key_matches(db_path, &resolved, accept_unreadable)
        .map_err(|e| format!("{e}; {KEY_PREREQUISITE}"))?;

    upgrade_existing_to_v4(db_path).map_err(|e| e.to_string())?;

    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| e.to_string())?;
    let store =
        ServerStore::from_connection(conn, resolved.key, resolved.source, resolved.ephemeral)
            .map_err(|e| e.to_string())?;
    if !store.is_ephemeral_key() {
        store
            .encrypt_legacy_plaintext_credentials()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn compat_upgrade_data_dir(data_dir: &Path) -> Result<(), String> {
    let key_file_env = env::var("CASHPILOT_ENCRYPTION_KEY_FILE").ok();
    let key_env = env::var("CASHPILOT_ENCRYPTION_KEY").ok();
    let options = OpenOptions {
        key_file_env: key_file_env.as_deref(),
        key_env: key_env.as_deref(),
        allow_ephemeral_key: env_flag("CASHPILOT_ALLOW_EPHEMERAL_KEY"),
        accept_unreadable_credentials: env_flag("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS"),
    };
    let (_store, _report) = ServerStore::open(data_dir, options).map_err(|e| e.to_string())?;
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [compat, storage, action, flag, path]
            if compat == "compat"
                && storage == "storage"
                && action == "migrate"
                && flag == "--database"
                && !path.is_empty() =>
        {
            match migrate(Path::new(path), CredentialMigration::SkipForCompatibility) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Storage migration failed: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        [compat, action, flag, dir]
            if compat == "compat"
                && action == "upgrade"
                && flag == "--data-dir"
                && !dir.is_empty() =>
        {
            match compat_upgrade_data_dir(Path::new(dir)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!(
                        "Server 4.0 compat upgrade failed: {}",
                        shown_error(&error, Path::new(dir))
                    );
                    ExitCode::FAILURE
                }
            }
        }
        [action, flag, path] if action == "upgrade" && flag == "--database" && !path.is_empty() => {
            match upgrade_database_and_credentials(Path::new(path)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!(
                        "Server 4.0 upgrade failed: {}",
                        shown_error(&error, db_data_dir(Path::new(path)))
                    );
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!(
                "Usage:\n  cashpilot-store-server compat storage migrate --database <path>\n  cashpilot-store-server compat upgrade --data-dir <dir>\n  cashpilot-store-server upgrade --database <path>"
            );
            ExitCode::from(2)
        }
    }
}
