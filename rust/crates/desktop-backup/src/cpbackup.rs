//! B14: the `cpbackup` command, which opens a `.cpbackup` on the user's own machine.
//! Port of Go `cmd/cpbackup/main.go` (CashPilot-Desktop 9aeb83bc).
//!
//! ```text
//! cpbackup decrypt FILE --out DIR
//! cpbackup keygen
//! ```
//!
//! `decrypt` writes one tar per backed-up folder into DIR. It opens files from
//! CashPilot Desktop and from the CashPilot web app alike. The passphrase or private
//! key is read from the terminal without echo (or from stdin when piped), never from
//! the command line.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use cashpilot_backup::{BackupError, MODE_PASSPHRASE, OpenCredential, RecipientPrivateKey};
use serde_json::Value;

use crate::restore::read_bundle_file;
use crate::split::split_archives;

const USAGE: &str = "usage: cpbackup decrypt FILE --out DIR | cpbackup keygen";

/// Go's `statebackup` wording for each error the shared crate returns.
pub fn go_error(e: &BackupError, recipient: bool) -> String {
    let msg = match e {
        BackupError::NotABundle | BackupError::MalformedHeader(_) if !recipient => {
            "the backup's header is malformed".to_owned()
        }
        BackupError::NotABundle | BackupError::MalformedHeader(_) | BackupError::InvalidKey(_) => {
            "the backup's header is malformed, or the private key is not valid X25519".to_owned()
        }
        BackupError::UnsupportedVersion(v) => format!("unsupported backup version {v}"),
        BackupError::MissingCredential(_) if recipient => {
            "this backup needs the private key matching the public key it was made for".to_owned()
        }
        BackupError::MissingCredential(_) => {
            "this backup needs the passphrase it was made with".to_owned()
        }
        BackupError::UnknownMode(m) => format!("unknown backup mode {}", crate::split::go_quote(m)),
        BackupError::DecryptFailed => "could not decrypt this backup: the passphrase or key is wrong, or the file was altered. There is no recovery path".to_owned(),
        BackupError::ChecksumMismatch => {
            "the backup decrypted but its contents do not match the recorded checksum".to_owned()
        }
        BackupError::PassphraseTooShort | BackupError::RandomnessFailed => e.to_string(),
    };
    format!("backup: {msg}")
}

/// Read one line without echo from a terminal, or plainly from a pipe (Go `readSecret`).
pub fn read_secret(prompt: &str) -> io::Result<String> {
    use std::io::IsTerminal;
    if io::stdin().is_terminal() {
        eprint!("{prompt}");
        let secret = rpassword::read_password();
        eprintln!();
        return secret;
    }
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

/// Create a private file without overwriting an earlier restore (Go `createArchive`,
/// `archive_other.go`).
pub fn create_archive(path: &Path) -> io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn or_unknown(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "?".to_owned(),
        Some(Value::String(s)) if s.is_empty() => "?".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// Go `filepath.Join(dir, name)` for the paths this command prints.
fn join(dir: &str, name: &str) -> PathBuf {
    let trimmed = dir.trim_end_matches(['/', std::path::MAIN_SEPARATOR]);
    let base = if trimmed.is_empty() && !dir.is_empty() {
        std::path::MAIN_SEPARATOR.to_string()
    } else {
        trimmed.strip_prefix("./").unwrap_or(trimmed).to_owned()
    };
    Path::new(&base).join(name)
}

/// The command, with its I/O injected (Go `run`). Returns the exit code: 0 done,
/// 1 failed, 2 usage.
pub fn run(
    args: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    secret: &mut dyn FnMut(&str) -> io::Result<String>,
    create: &mut dyn FnMut(&Path) -> io::Result<File>,
) -> i32 {
    let Some(cmd) = args.first() else {
        let _ = writeln!(stderr, "{USAGE}");
        return 2;
    };
    match cmd.as_str() {
        "keygen" => {
            return match cashpilot_backup::generate_recipient_keypair() {
                Ok((private, public)) => {
                    let _ = writeln!(
                        stdout,
                        "private key (keep this, offline; it opens your backups): {}",
                        private.to_hex()
                    );
                    let _ = writeln!(
                        stdout,
                        "public key (paste this into CashPilotClub): {public}"
                    );
                    0
                }
                Err(e) => {
                    let _ = writeln!(stderr, "error: {e}");
                    1
                }
            };
        }
        "decrypt" => {}
        _ => {
            let _ = writeln!(stderr, "{USAGE}");
            return 2;
        }
    }

    // Go's flag set: the file may come before or after --out.
    let mut rest: &[String] = &args[1..];
    let mut file = String::new();
    if let Some(first) = rest.first()
        && !first.starts_with('-')
    {
        file = first.clone();
        rest = &rest[1..];
    }
    let mut out = String::new();
    let mut i = 0;
    while i < rest.len() {
        let arg = &rest[i];
        if arg == "--" {
            i += 1;
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        let name = arg.trim_start_matches('-');
        let (key, inline) = match name.split_once('=') {
            Some((k, v)) => (k, Some(v.to_owned())),
            None => (name, None),
        };
        match key {
            "out" => {
                if let Some(v) = inline {
                    out = v;
                } else if let Some(v) = rest.get(i + 1) {
                    out = v.clone();
                    i += 1;
                } else {
                    let _ = writeln!(stderr, "flag needs an argument: -out");
                    let _ = writeln!(stderr, "Usage of decrypt:");
                    let _ = writeln!(
                        stderr,
                        "  -out string\n    \tfolder to write the tar files into (created if missing)"
                    );
                    return 2;
                }
            }
            "h" | "help" => {
                let _ = writeln!(stderr, "Usage of decrypt:");
                let _ = writeln!(
                    stderr,
                    "  -out string\n    \tfolder to write the tar files into (created if missing)"
                );
                return 2;
            }
            other => {
                let _ = writeln!(stderr, "flag provided but not defined: -{other}");
                let _ = writeln!(stderr, "Usage of decrypt:");
                let _ = writeln!(
                    stderr,
                    "  -out string\n    \tfolder to write the tar files into (created if missing)"
                );
                return 2;
            }
        }
        i += 1;
    }
    if file.is_empty()
        && let Some(arg) = rest.get(i)
    {
        file = arg.clone();
    }
    if file.is_empty() || out.is_empty() {
        let _ = writeln!(stderr, "{USAGE}");
        return 2;
    }

    let bundle = match read_bundle_file(Path::new(&file)) {
        Ok(b) => b,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };
    let header = match cashpilot_backup::read_header(&bundle) {
        Ok(h) => h,
        Err(BackupError::UnsupportedVersion(v)) => {
            let _ = writeln!(stderr, "error: backup: unsupported backup version {v}");
            return 1;
        }
        Err(_) => {
            let _ = writeln!(stderr, "error: backup: not a CashPilotClub backup file");
            return 1;
        }
    };
    let passphrase_mode = header.mode == MODE_PASSPHRASE;
    let prompt = if passphrase_mode {
        "Passphrase: "
    } else {
        "Private key (hex): "
    };
    let typed = match secret(prompt) {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };
    let opened = if passphrase_mode {
        cashpilot_backup::open_bundle(&bundle, OpenCredential::Passphrase(&typed))
            .map_err(|e| go_error(&e, false))
    } else if header.mode == cashpilot_backup::MODE_RECIPIENT {
        let key = typed.trim();
        if key.is_empty() {
            Err(go_error(&BackupError::MissingCredential(""), true))
        } else {
            RecipientPrivateKey::from_hex(key)
                .map_err(|e| go_error(&e, true))
                .and_then(|k| {
                    cashpilot_backup::open_bundle(&bundle, OpenCredential::RecipientPrivateKey(&k))
                        .map_err(|e| go_error(&e, true))
                })
        }
    } else {
        Err(go_error(
            &BackupError::UnknownMode(header.mode.clone()),
            false,
        ))
    };
    let payload = match opened {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };
    let archives = match split_archives(&payload) {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };

    let metadata = header.metadata.clone().unwrap_or_default();
    let mut targets: BTreeMap<String, String> = BTreeMap::new();
    if let Some(Value::Array(list)) = metadata.get("targets") {
        for t in list {
            if let Value::String(s) = t {
                let trimmed = s.trim_end_matches('/');
                let name = &trimmed[trimmed.rfind('/').map_or(0, |i| i + 1)..];
                targets.insert(name.to_owned(), s.clone());
            }
        }
    }
    if let Err(e) = create_out_dir(&out) {
        let _ = writeln!(stderr, "error: {e}");
        return 1;
    }
    let mut written: Vec<PathBuf> = Vec::new();
    let code = (|| {
        for (name, data) in &archives {
            let path = join(&out, &format!("{name}.tar"));
            let mut f = match create(&path) {
                Ok(f) => f,
                Err(e) => {
                    let _ = writeln!(
                        stderr,
                        "error: {} already exists or cannot be written ({e}). Use an empty --out folder.",
                        path.display()
                    );
                    return 1;
                }
            };
            written.push(path.clone());
            let werr = f.write_all(data).is_err();
            let cerr = f.sync_all().is_err();
            drop(f);
            if werr || cerr {
                let _ = writeln!(stderr, "error: could not write {}", path.display());
                return 1;
            }
        }
        0
    })();
    if code != 0 {
        for path in &written {
            if let Err(e) = std::fs::remove_file(path)
                && e.kind() != io::ErrorKind::NotFound
            {
                let _ = writeln!(stderr, "error: could not clean up {}: {e}", path.display());
            }
        }
        return code;
    }
    let _ = writeln!(
        stdout,
        "{} from {}, checksum verified.",
        or_unknown(metadata.get("slug")),
        or_unknown(metadata.get("worker"))
    );
    for name in archives.keys() {
        let wher = targets
            .get(name)
            .filter(|w| !w.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("/{name}"));
        let _ = writeln!(
            stdout,
            "  {}  ->  restores {wher}",
            join(&out, &format!("{name}.tar")).display()
        );
    }
    0
}

fn create_out_dir(out: &str) -> io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(out)
}
