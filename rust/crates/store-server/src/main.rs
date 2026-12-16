use std::{env, path::Path, process::ExitCode};

use cashpilot_store_server::{CredentialMigration, migrate, upgrade_existing_to_v4};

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
        [action, flag, path] if action == "upgrade" && flag == "--database" && !path.is_empty() => {
            match upgrade_existing_to_v4(Path::new(path)) {
                Ok(_) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Server 4.0 upgrade failed: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!(
                "Usage:\n  cashpilot-store-server compat storage migrate --database <path>\n  cashpilot-store-server upgrade --database <path>"
            );
            ExitCode::from(2)
        }
    }
}
