//! Shared CLI for `.cpbackup` `keygen` and `decrypt` (`app/state_backup.py:619-689`).
//!
//! Exposed as `cashpilot-server backup <keygen|decrypt>` and `cashpilot-worker backup <keygen|decrypt>`,
//! and via `compat-python.sh` as `python -m app.state_backup <keygen|decrypt>`.

use crate::{
    ArchivePermissionsError, BackupError, MAX_ARCHIVE_BYTES, MAX_HEADER_BYTES, MODE_PASSPHRASE,
    MODE_RECIPIENT, OpenCredential, RecipientPrivateKey, create_private_file,
    generate_recipient_keypair, open_bundle, read_header, split_archives,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

const USAGE: &str = "usage: cashpilot backup <keygen | decrypt BUNDLE --out DIR>";
/// Upper bound on a `.cpbackup` file read into memory: max decrypted archive + max header + AEAD/framing slack.
pub const MAX_BUNDLE_FILE_BYTES: u64 =
    (MAX_ARCHIVE_BYTES as u64) + (MAX_HEADER_BYTES as u64) + 64 * 1024;

fn format_error(e: &BackupError) -> String {
    match e {
        BackupError::NotABundle => "Not a CashPilotClub backup bundle.".to_owned(),
        BackupError::UnsupportedVersion(v) => format!("Unsupported bundle version {v}."),
        BackupError::MalformedHeader(_) => "Bundle header is malformed.".to_owned(),
        BackupError::MissingCredential(_) => e.to_string(),
        BackupError::InvalidKey(_) => {
            "Bundle header is malformed, or the private key is not valid X25519.".to_owned()
        }
        BackupError::UnknownMode(m) => format!("Unknown bundle mode {m:?}."),
        BackupError::DecryptFailed => {
            "Could not decrypt this bundle. Either the passphrase or key is wrong, or the file has been altered. There is no recovery path — that is the point of the design.".to_owned()
        }
        BackupError::ChecksumMismatch => {
            "Bundle decrypted but its contents do not match the recorded checksum.".to_owned()
        }
        BackupError::PassphraseTooShort | BackupError::RandomnessFailed => e.to_string(),
    }
}

fn read_bundle_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if meta.len() > MAX_BUNDLE_FILE_BYTES {
        return Err(format!(
            "{} is larger than the {} MB backup limit.",
            path.display(),
            MAX_ARCHIVE_BYTES / (1024 * 1024)
        ));
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    let mut limited = file.take(MAX_BUNDLE_FILE_BYTES + 1);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if buf.len() as u64 > MAX_BUNDLE_FILE_BYTES {
        return Err(format!(
            "{} is larger than the {} MB backup limit.",
            path.display(),
            MAX_ARCHIVE_BYTES / (1024 * 1024)
        ));
    }
    Ok(buf)
}

fn or_unknown(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "?".to_owned(),
        Some(Value::String(s)) if s.is_empty() => "?".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn create_out_dir(out: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(out)
}

fn windows_reserved(name: &str) -> bool {
    if name.ends_with(['.', ' ']) {
        return true;
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let (Some(head), Some(tail)) = (upper.get(..3), upper.get(3..)) else {
        return false;
    };
    matches!(head, "COM" | "LPT")
        && matches!(
            tail,
            "0" | "1"
                | "2"
                | "3"
                | "4"
                | "5"
                | "6"
                | "7"
                | "8"
                | "9"
                | "\u{b9}"
                | "\u{b2}"
                | "\u{b3}"
        )
}

fn archive_output_path(out: &Path, name: &str) -> Result<PathBuf, String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':', '\0'])
        || windows_reserved(name)
    {
        return Err(format!("refusing unsafe archive name {name:?}"));
    }
    let file = format!("{name}.tar");
    let mut parts = Path::new(&file).components();
    if !matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    ) {
        return Err(format!("refusing unsafe archive name {name:?}"));
    }
    Ok(out.join(file))
}

/// Run `keygen` or `decrypt` with injected I/O and secret reader.
/// Returns exit code: 0 = success, 1 = runtime error, 2 = CLI usage error.
pub fn run(
    args: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    secret_reader: &mut dyn FnMut(&str) -> io::Result<String>,
) -> u8 {
    let Some(cmd) = args.first().map(String::as_str) else {
        let _ = writeln!(stderr, "{USAGE}");
        return 2;
    };
    match cmd {
        "-h" | "--help" => {
            let _ = writeln!(stdout, "{USAGE}");
            return 0;
        }
        "keygen" => {
            if args.len() > 1 {
                if args.len() == 2 && matches!(args[1].as_str(), "-h" | "--help") {
                    let _ = writeln!(stdout, "usage: cashpilot backup keygen");
                    return 0;
                }
                let _ = writeln!(stderr, "usage: cashpilot backup keygen");
                return 2;
            }
            return match generate_recipient_keypair() {
                Ok((private, public)) => {
                    if let Err(e) = writeln!(
                        stdout,
                        "private key (keep this, offline; it opens your backups): {}",
                        private.to_hex()
                    ) {
                        let _ = writeln!(stderr, "error: could not write key output: {e}");
                        return 1;
                    }
                    if let Err(e) = writeln!(
                        stdout,
                        "public key (paste this into CashPilotClub): {public}"
                    ) {
                        let _ = writeln!(stderr, "error: could not write key output: {e}");
                        return 1;
                    }
                    if let Err(e) = stdout.flush() {
                        let _ = writeln!(stderr, "error: could not flush key output: {e}");
                        1
                    } else {
                        0
                    }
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

    // Parse `decrypt BUNDLE --out DIR` (accepts `--out DIR` before or after `BUNDLE`, or `--out=DIR`).
    let mut bundle_arg: Option<String> = None;
    let mut out_arg: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        if matches!(arg.as_str(), "-h" | "--help") {
            let _ = writeln!(stdout, "usage: cashpilot backup decrypt BUNDLE --out DIR");
            return 0;
        }
        if arg == "--out" {
            let Some(val) = args.get(i + 1) else {
                let _ = writeln!(stderr, "error: --out requires a folder path\n{USAGE}");
                return 2;
            };
            out_arg = Some(val.clone());
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--out=") {
            out_arg = Some(val.to_owned());
            i += 1;
        } else if arg.starts_with('-') {
            let _ = writeln!(stderr, "error: unknown option {arg:?}\n{USAGE}");
            return 2;
        } else if bundle_arg.is_none() {
            bundle_arg = Some(arg.clone());
            i += 1;
        } else {
            let _ = writeln!(stderr, "error: unexpected argument {arg:?}\n{USAGE}");
            return 2;
        }
    }
    let (Some(bundle_path), Some(out_dir)) = (bundle_arg, out_arg) else {
        let _ = writeln!(stderr, "{USAGE}");
        return 2;
    };
    if out_dir.is_empty() {
        let _ = writeln!(stderr, "{USAGE}");
        return 2;
    }

    let bundle = match read_bundle_bounded(Path::new(&bundle_path)) {
        Ok(b) => b,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };
    let header = match read_header(&bundle) {
        Ok(h) => h,
        Err(e) => {
            let _ = writeln!(stderr, "error: {}", format_error(&e));
            return 1;
        }
    };

    let prompt = if header.mode == MODE_PASSPHRASE {
        "Passphrase: "
    } else {
        "Private key (hex): "
    };
    let secret = match secret_reader(prompt) {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };

    let payload = if header.mode == MODE_PASSPHRASE {
        open_bundle(&bundle, OpenCredential::Passphrase(&secret)).map_err(|e| format_error(&e))
    } else if header.mode == MODE_RECIPIENT {
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            Err(
                "This bundle needs the private key matching the recipient it was created for."
                    .to_owned(),
            )
        } else {
            RecipientPrivateKey::from_hex(trimmed)
                .map_err(|e| format_error(&e))
                .and_then(|key| {
                    open_bundle(&bundle, OpenCredential::RecipientPrivateKey(&key))
                        .map_err(|e| format_error(&e))
                })
        }
    } else {
        Err(format_error(&BackupError::UnknownMode(header.mode.clone())))
    };
    drop(secret);

    let payload = match payload {
        Ok(p) => p,
        Err(msg) => {
            let _ = writeln!(stderr, "error: {msg}");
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

    let out_path = Path::new(&out_dir);
    let mut output_paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    for name in archives.keys() {
        match archive_output_path(out_path, name) {
            Ok(p) => {
                output_paths.insert(name.clone(), p);
            }
            Err(msg) => {
                let _ = writeln!(stderr, "error: {msg}");
                return 1;
            }
        }
    }

    if let Err(e) = create_out_dir(out_path) {
        let _ = writeln!(stderr, "error: {e}");
        return 1;
    }

    // Match 3.x: check all destination files before writing any of them.
    let taken: Vec<String> = output_paths
        .values()
        .filter(|p| fs::symlink_metadata(p).is_ok())
        .map(|p| p.display().to_string())
        .collect();
    if !taken.is_empty() {
        let _ = writeln!(
            stderr,
            "error: {} already exists. Use an empty --out folder.",
            taken.join(", ")
        );
        return 1;
    }

    let mut written: Vec<PathBuf> = Vec::new();
    let write_ok = (|| -> Result<(), String> {
        for (name, data) in &archives {
            let path = &output_paths[name];
            let mut f = match create_private_file(path) {
                Ok(f) => f,
                Err(e)
                    if e.get_ref()
                        .is_some_and(|i| i.is::<ArchivePermissionsError>()) =>
                {
                    return Err(format!(
                        "{e}. Choose an --out folder on a drive that supports private permissions."
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(format!(
                        "{} already exists. Use an empty --out folder.",
                        path.display()
                    ));
                }
                Err(e) => return Err(format!("cannot create {}: {e}", path.display())),
            };
            written.push(path.clone());
            if let Err(e) = f.write_all(data).and_then(|()| f.sync_all()) {
                return Err(format!("could not write {}: {e}", path.display()));
            }
        }
        Ok(())
    })();

    if let Err(msg) = write_ok {
        for p in &written {
            let _ = fs::remove_file(p);
        }
        let _ = writeln!(stderr, "error: {msg}");
        return 1;
    }

    let metadata = header.metadata.unwrap_or_default();
    let mut targets: BTreeMap<String, String> = BTreeMap::new();
    if let Some(Value::Array(list)) = metadata.get("targets") {
        for t in list {
            if let Value::String(s) = t {
                let trimmed = s.trim_end_matches('/');
                let base = &trimmed[trimmed.rfind('/').map_or(0, |i| i + 1)..];
                targets.insert(base.to_owned(), s.clone());
            }
        }
    }
    let _ = writeln!(
        stdout,
        "{} from {}, checksum verified.",
        or_unknown(metadata.get("slug")),
        or_unknown(metadata.get("worker"))
    );
    for (name, path) in &output_paths {
        let target = targets
            .get(name)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("/{name}"));
        let _ = writeln!(stdout, "  {}  ->  restores {target}", path.display());
    }
    0
}
