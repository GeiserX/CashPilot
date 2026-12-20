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

/// The new archive's access rules could not be confirmed private (Go
/// `errArchivePermissions`). Its text is the whole error `run` prints.
#[derive(Debug)]
pub struct ArchivePermissionsError(pub String);

impl std::fmt::Display for ArchivePermissionsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ArchivePermissionsError {}

/// Create a private file without overwriting an earlier restore (Go `createArchive`,
/// `archive_other.go`): mode 0600 on Unix.
#[cfg(not(windows))]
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

/// Create a private file without overwriting an earlier restore (Go `createArchive`,
/// `archive_windows.go`): a protected DACL for the current user only, set at creation and
/// read back before any plaintext is written.
#[cfg(windows)]
pub fn create_archive(path: &Path) -> io::Result<File> {
    crate::archive_windows::create_archive(path)
}

fn or_unknown(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "?".to_owned(),
        Some(Value::String(s)) if s.is_empty() => "?".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// Go `filepath.Join(dir, name)` for the paths this command prints. Trailing separators
/// go, except the one a root needs: `/` stays `/` and `C:\` stays `C:\`, never the
/// drive-relative `C:`.
fn join(dir: &str, name: &str) -> PathBuf {
    let trimmed = dir.trim_end_matches(['/', std::path::MAIN_SEPARATOR]);
    let base = if trimmed.len() < dir.len()
        && Path::new(&dir[..=trimmed.len()]).has_root()
        && !Path::new(trimmed).has_root()
    {
        // The separator just stripped is the root's own (`/`, `C:\`).
        dir[..=trimmed.len()].to_owned()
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
        Err(e) => {
            let _ = writeln!(
                stderr,
                "error: {}",
                crate::restore::header_error(&bundle, &e)
            );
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
            let path = match archive_output_path(&out, name) {
                Ok(path) => path,
                Err(e) => {
                    let _ = writeln!(stderr, "error: {e}");
                    return 1;
                }
            };
            let mut f = match create(&path) {
                Ok(f) => f,
                Err(e)
                    if e.get_ref()
                        .is_some_and(|i| i.is::<ArchivePermissionsError>()) =>
                {
                    let _ = writeln!(
                        stderr,
                        "error: {e}. Choose an --out folder on a drive that supports Windows permissions."
                    );
                    return 1;
                }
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

/// Archive group names come from untrusted backup bytes. They must remain one
/// filename component on every platform before being joined to `--out`.
fn archive_output_path(out: &str, name: &str) -> Result<PathBuf, String> {
    // One plain file name only. A `:` is refused too: on Windows `C:` is a
    // drive prefix that makes `Path::join` drop `out`, and `a:b` names an
    // NTFS alternate data stream.
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':', '\0']) {
        return Err(format!("refusing unsafe archive name {name:?}"));
    }
    if windows_reserved(name) {
        return Err(format!("refusing unsafe archive name {name:?}"));
    }
    let file = format!("{name}.tar");
    let mut parts = Path::new(&file).components();
    if !matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) {
        return Err(format!("refusing unsafe archive name {name:?}"));
    }
    Ok(join(out, &file))
}

/// A Windows device name (`CON`, `NUL`, `COM1`, ...) opens the device even with an
/// extension, and a trailing dot or space is stripped by Windows, so both are
/// refused on every platform: a backup made on one OS is unpacked on another.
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

#[cfg(test)]
mod tests {
    use super::{archive_output_path, join};
    use std::io;
    use std::path::Path;

    struct FailingWriter;

    impl io::Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("output failed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct FlushFailWriter {
        bytes: Vec<u8>,
    }

    impl io::Write for FlushFailWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }

    /// Go `filepath.Join` keeps a root's separator: `/` and `C:\` stay roots.
    #[test]
    fn join_keeps_a_root_and_trims_other_trailing_separators() {
        assert_eq!(join("/", "identity.tar"), Path::new("/identity.tar"));
        assert_eq!(join("//", "identity.tar"), Path::new("/identity.tar"));
        assert_eq!(join("out/", "identity.tar"), Path::new("out/identity.tar"));
        assert_eq!(join("./out", "identity.tar"), Path::new("out/identity.tar"));
        assert_eq!(join("", "identity.tar"), Path::new("identity.tar"));
        #[cfg(windows)]
        {
            assert_eq!(join(r"C:\", "identity.tar"), Path::new(r"C:\identity.tar"));
            assert_eq!(join(r"C:\\", "identity.tar"), Path::new(r"C:\identity.tar"));
            assert_eq!(
                join(r"D:\out\", "identity.tar"),
                Path::new(r"D:\out\identity.tar")
            );
            assert!(
                join(r"C:\", "identity.tar").has_root(),
                "not drive-relative"
            );
        }
    }

    #[test]
    fn archive_output_rejects_path_components() {
        assert!(archive_output_path("out", "../escape").is_err());
        assert!(archive_output_path("out", r"..\escape").is_err());
        assert!(archive_output_path("out", "C:").is_err());
        assert!(archive_output_path("out", "C:escape").is_err());
        assert!(archive_output_path("out", "node:stream").is_err());
        assert!(archive_output_path("out", "nul\0byte").is_err());
        for bad in [
            "",
            ".",
            "..",
            "/abs",
            "a/b",
            r"a\b",
            "CON",
            "nul",
            "Com1",
            "lpt9",
            "aux.x",
            "COM\u{b9}",
            "node.",
            "node ",
        ] {
            assert!(archive_output_path("out", bad).is_err(), "{bad:?}");
        }
        for good in ["node", "comet", "com", "lpt", "a\u{b9}x", "console"] {
            assert!(archive_output_path("out", good).is_ok(), "{good:?}");
        }
        assert_eq!(
            archive_output_path("out", "node").unwrap(),
            join("out", "node.tar")
        );
    }

    #[test]
    fn keygen_reports_output_failure() {
        let mut out = FailingWriter;
        let mut err = Vec::new();
        fn secret(_: &str) -> io::Result<String> {
            Ok(String::new())
        }
        fn create(_: &Path) -> io::Result<std::fs::File> {
            Err(io::Error::other("not used"))
        }
        let mut secret = secret;
        let mut create = create;
        assert_eq!(
            super::run(
                &["keygen".to_owned()],
                &mut out,
                &mut err,
                &mut secret,
                &mut create
            ),
            1
        );
        assert!(
            String::from_utf8(err)
                .unwrap()
                .contains("could not write key output")
        );
    }

    #[test]
    fn keygen_reports_flush_failure() {
        let mut out = FlushFailWriter { bytes: Vec::new() };
        let mut err = Vec::new();
        fn secret(_: &str) -> io::Result<String> {
            Ok(String::new())
        }
        fn create(_: &Path) -> io::Result<std::fs::File> {
            Err(io::Error::other("not used"))
        }
        let mut secret = secret;
        let mut create = create;
        assert_eq!(
            super::run(
                &["keygen".to_owned()],
                &mut out,
                &mut err,
                &mut secret,
                &mut create
            ),
            1
        );
        assert!(
            String::from_utf8(err)
                .unwrap()
                .contains("could not flush key output")
        );
    }
}
