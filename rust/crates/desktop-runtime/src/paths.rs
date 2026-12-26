//! Go-compatible Desktop app folder resolution and `--data-dir` safety checks.

use cashpilot_store_desktop::DATABASE_NAME;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// Frozen macOS application support folder name (Go `internal/config/config.go:23`).
pub const MACOS_APP_ID: &str = "com.cashpilot.desktop";
/// Frozen Windows Roaming AppData folder name (Go `internal/config/config.go:748`).
pub const WINDOWS_APP_DIR: &str = "CashPilot Desktop";
/// Frozen Linux XDG data folder name (Go `internal/config/config.go:758`).
pub const LINUX_APP_DIR: &str = "cashpilot-desktop";
/// Environment variable that overrides the Desktop app folder.
pub const DATA_DIR_ENV: &str = "CASHPILOT_DESKTOP_DATA_DIR";

/// Target OS selector for deterministic cross-platform path resolution in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    MacOs,
    Windows,
    Linux,
}

impl TargetOs {
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Self::Linux
        }
    }
}

/// Resolve the Desktop app folder using the live process environment.
/// Precedence: `--data-dir` > `CASHPILOT_DESKTOP_DATA_DIR` > OS default.
pub fn resolve_app_dir(cli_data_dir: Option<&Path>) -> Result<PathBuf, String> {
    resolve_app_dir_and_override(cli_data_dir).map(|(dir, _)| dir)
}

/// Resolve both the Desktop app folder and whether a non-default override is active
/// (`Some(dir)` when `--data-dir` or `CASHPILOT_DESKTOP_DATA_DIR` selects a non-default folder).
pub fn resolve_app_dir_and_override(
    cli_data_dir: Option<&Path>,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    // An override that is set but cannot be decoded is refused, never read as unset:
    // cleanup would otherwise act on a separate default install.
    let cli_given = cli_data_dir.is_some_and(|d| !d.to_string_lossy().trim().is_empty());
    if !cli_given && std::env::var_os(DATA_DIR_ENV).is_some_and(|v| v.to_str().is_none()) {
        return Err(format!(
            "{DATA_DIR_ENV} is not valid Unicode; pass the folder with --data-dir instead"
        ));
    }
    let mut env = BTreeMap::new();
    for key in [
        DATA_DIR_ENV,
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "XDG_DATA_HOME",
    ] {
        if let Ok(val) = std::env::var(key) {
            env.insert(key.to_owned(), val);
        }
    }
    resolve_app_dir_and_override_for(TargetOs::current(), cli_data_dir, &env)
}

/// Pure, testable resolver returning `(resolved_app_dir, custom_data_dir_if_non_default)`.
/// Precedence: `--data-dir` > `CASHPILOT_DESKTOP_DATA_DIR` > OS default (`C1B-SPEC.md`).
pub fn resolve_app_dir_and_override_for(
    os: TargetOs,
    cli_data_dir: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let explicit = if let Some(dir) = cli_data_dir {
        if !dir.to_string_lossy().trim().is_empty() {
            Some(dir.to_path_buf())
        } else {
            None
        }
    } else {
        None
    }
    .or_else(|| {
        env.get(DATA_DIR_ENV)
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
    });

    if let Some(chosen_raw) = explicit {
        // Resolve relative explicit paths once against the current working directory
        // so helper registrations (`--data-dir`) never depend on a service manager's cwd (#10).
        let chosen = resolve_explicit_path(&chosen_raw, os)?;
        // An explicit choice is always carried as `--data-dir <chosen>`, even when it
        // equals this session's default: the helper's supervisor may resolve the default
        // from another environment (a systemd user manager without this shell's
        // `XDG_DATA_HOME`, say) and would then open a different folder.
        return Ok((chosen.clone(), Some(chosen)));
    }

    let default_dir = resolve_app_dir_for(os, None, env)?;
    // On Linux, if the folder came from `XDG_DATA_HOME` rather than `$HOME/.local/share`,
    // carry it as an explicit `--data-dir` so a systemd user manager without that
    // environment variable still opens the migrated folder.
    if os == TargetOs::Linux
        && env
            .get("XDG_DATA_HOME")
            .is_some_and(|v| !v.is_empty() && v.starts_with('/'))
    {
        return Ok((default_dir.clone(), Some(default_dir)));
    }
    Ok((default_dir, None))
}

fn resolve_explicit_path(p: &Path, os: TargetOs) -> Result<PathBuf, String> {
    // The target OS's own rules decide what is absolute: the helper gets the same
    // string and must open the same folder from any working directory. On a Unix
    // target `C:\x` is a relative name; on Windows `C:x` depends on the drive's
    // current directory, so it is refused instead of guessed.
    let s = p.to_string_lossy();
    let absolute = match os {
        TargetOs::Windows => {
            let b = s.as_bytes();
            if b.len() >= 2
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && !(b.len() >= 3 && matches!(b[2], b'\\' | b'/'))
            {
                return Err(format!(
                    "data-dir {} is relative to a drive's current folder; pass a full path such as C:\\CashPilotClub",
                    p.display()
                ));
            }
            is_absolute_any_os(p)
        }
        TargetOs::MacOs | TargetOs::Linux => s.starts_with('/'),
    };
    if absolute {
        return Ok(p.to_path_buf());
    }
    let cwd = std::env::current_dir()
        .map_err(|e| format!("cannot resolve relative data-dir {}: {e}", p.display()))?;
    Ok(cwd.join(p))
}

/// Pure, testable resolver matching Go `internal/config/config.go:727-760`,
/// extended with `--data-dir` precedence so the helper and uninstaller share
/// the exact custom folder (including Windows paths with spaces).
pub fn resolve_app_dir_for(
    os: TargetOs,
    cli_data_dir: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    if let Some(dir) = cli_data_dir
        && !dir.to_string_lossy().trim().is_empty()
    {
        return resolve_explicit_path(dir, os);
    }
    if let Some(override_dir) = env.get(DATA_DIR_ENV)
        && !override_dir.trim().is_empty()
    {
        return resolve_explicit_path(Path::new(override_dir), os);
    }

    match os {
        TargetOs::MacOs => {
            let home = env
                .get("HOME")
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "could not determine HOME directory on macOS".to_owned())?;
            Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(MACOS_APP_ID))
        }
        TargetOs::Windows => {
            if let Some(appdata) = env.get("APPDATA").filter(|v| !v.is_empty()) {
                return Ok(join_windows_path(appdata, WINDOWS_APP_DIR));
            }
            let home = env
                .get("USERPROFILE")
                .or_else(|| env.get("HOME"))
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    "could not determine APPDATA or USERPROFILE on Windows".to_owned()
                })?;
            Ok(join_windows_path(
                &join_windows_path(home, "AppData\\Roaming").to_string_lossy(),
                WINDOWS_APP_DIR,
            ))
        }
        TargetOs::Linux => {
            // Per XDG Base Directory Specification, ignore relative XDG_DATA_HOME values (#10).
            // Absolute means rooted at `/`, whatever OS runs the resolver.
            if let Some(xdg) = env.get("XDG_DATA_HOME").filter(|v| !v.is_empty())
                && xdg.starts_with('/')
            {
                return Ok(Path::new(xdg).join(LINUX_APP_DIR));
            }
            let home = env
                .get("HOME")
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "could not determine HOME directory on Linux".to_owned())?;
            Ok(PathBuf::from(home)
                .join(".local")
                .join("share")
                .join(LINUX_APP_DIR))
        }
    }
}

/// Whether `s` is absolute, so it names the same folder from any working directory:
/// rooted at `/` on Unix; `X:\`, `X:/` or a UNC `\\` prefix on Windows. The host's own
/// rule (`Path::is_absolute`) is accepted too: in production the host is the target and
/// both rules agree, while a test that simulates another target keeps its host's
/// absolute temporary folders.
pub fn is_absolute_for(os: TargetOs, s: &str) -> bool {
    Path::new(s).is_absolute() || is_absolute_on_target(os, s)
}

fn is_absolute_on_target(os: TargetOs, s: &str) -> bool {
    match os {
        TargetOs::MacOs | TargetOs::Linux => s.starts_with('/'),
        TargetOs::Windows => {
            let b = s.as_bytes();
            (b.len() >= 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && matches!(b[2], b'\\' | b'/'))
                || s.starts_with("\\\\")
                || s.starts_with("//")
        }
    }
}

/// The data folder that a helper whose own environment is `vars` opens when it has no
/// `--data-dir`, resolved the way Go 2.4.0 `appDataDir` does: a non-empty
/// `CASHPILOT_DESKTOP_DATA_DIR` verbatim, else the OS default from the helper's own
/// `HOME` / `XDG_DATA_HOME` / `APPDATA` / `USERPROFILE`. It fails rather than guesses
/// whenever the answer would depend on the helper's working folder or on a rule where
/// Go 2.4 and 3.x differ: a relative or blank value, a `..` component, or a missing base.
pub fn helper_env_app_dir_for(
    os: TargetOs,
    vars: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    fn checked<'v>(os: TargetOs, name: &str, value: &'v str) -> Result<&'v str, String> {
        if value.trim().is_empty() {
            return Err(format!("{name} is blank"));
        }
        if !is_absolute_for(os, value) {
            return Err(format!("{name} is not an absolute path"));
        }
        if value.split(['/', '\\']).any(|c| c == "..") {
            return Err(format!("{name} contains '..'"));
        }
        Ok(value)
    }
    let get = |k: &str| vars.get(k).map(String::as_str).filter(|v| !v.is_empty());
    if let Some(dir) = get(DATA_DIR_ENV) {
        return Ok(PathBuf::from(checked(os, DATA_DIR_ENV, dir)?));
    }
    match os {
        TargetOs::MacOs => {
            let home = get("HOME").ok_or_else(|| "HOME is not set".to_owned())?;
            Ok(PathBuf::from(checked(os, "HOME", home)?)
                .join("Library")
                .join("Application Support")
                .join(MACOS_APP_ID))
        }
        TargetOs::Linux => {
            if let Some(xdg) = get("XDG_DATA_HOME") {
                return Ok(PathBuf::from(checked(os, "XDG_DATA_HOME", xdg)?).join(LINUX_APP_DIR));
            }
            let home = get("HOME").ok_or_else(|| "HOME is not set".to_owned())?;
            Ok(PathBuf::from(checked(os, "HOME", home)?)
                .join(".local")
                .join("share")
                .join(LINUX_APP_DIR))
        }
        TargetOs::Windows => {
            if let Some(appdata) = get("APPDATA") {
                return Ok(join_windows_path(
                    checked(os, "APPDATA", appdata)?,
                    WINDOWS_APP_DIR,
                ));
            }
            let home = get("USERPROFILE")
                .ok_or_else(|| "APPDATA and USERPROFILE are not set".to_owned())?;
            Ok(join_windows_path(
                &join_windows_path(checked(os, "USERPROFILE", home)?, "AppData\\Roaming")
                    .to_string_lossy(),
                WINDOWS_APP_DIR,
            ))
        }
    }
}

fn join_windows_path(base: &str, leaf: &str) -> PathBuf {
    let base = base.trim_end_matches(['\\', '/']);
    PathBuf::from(format!("{base}\\{leaf}"))
}

/// Refuse unsafe data folders before recursive deletion (`--uninstall-cleanup --delete-data`).
/// Matches Go `uninstall.go:179-191`, and additionally rejects any path containing `..`
/// (which could escape across symlinks) and requires `config.json` or
/// `data/cashpilot-desktop.db` when `require_marker` is true.
pub fn safe_data_dir(dir: &Path, home: Option<&Path>) -> Result<(), String> {
    safe_data_dir_with_marker(dir, home, false)
}

/// Same as `safe_data_dir`, additionally verifying that `dir` contains a Desktop
/// marker file (`config.json` or `data/cashpilot-desktop.db`) when it exists on disk.
/// Written into a data folder right before `--delete-data` removes it, and removed
/// last, so a retry after a partial deletion still finds the folder authorized.
pub const ERASE_MARKER_FILE: &str = ".cashpilot-erasing";

pub fn safe_data_dir_for_delete(dir: &Path, home: Option<&Path>) -> Result<(), String> {
    safe_data_dir_with_marker(dir, home, true)
}

fn safe_data_dir_with_marker(
    dir: &Path,
    home: Option<&Path>,
    require_marker: bool,
) -> Result<(), String> {
    let raw = dir.to_string_lossy();
    if raw.trim().is_empty() {
        return Err("data folder path is empty".to_owned());
    }
    if has_parent_dir_traversal(dir) {
        return Err(format!(
            "refusing data folder containing parent-directory traversal ('..'): {}",
            dir.display()
        ));
    }
    if !is_absolute_any_os(dir) {
        return Err(format!(
            "data folder path must be absolute: {}",
            dir.display()
        ));
    }
    if is_root_any_os(dir) {
        return Err(format!(
            "refusing to delete a filesystem or drive root: {}",
            dir.display()
        ));
    }
    if let Some(home_dir) = home
        && (same_path_normalized_for(dir, home_dir, TargetOs::current())
            || paths_refer_to_same_existing_entry(dir, home_dir)?)
    {
        return Err(format!(
            "refusing to delete the user home folder: {}",
            dir.display()
        ));
    }
    // Reject symlinks (including dangling symlinks whose `exists()` is false while
    // `symlink_metadata()` succeeds) so uninstall cannot bypass the marker check or
    // delete shared keychain secrets for an unverified target (#7/#17/#18/#45).
    // Inspect the final named component: `link/` or `link/.` would make the OS follow
    // the link, so rebuild the path without trailing separators and `.` components.
    let named: std::path::PathBuf = dir.components().collect();
    let dir = named.as_path();
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!(
                "refusing data folder {} because it is a symbolic link",
                dir.display()
            ));
        }
        Ok(_) if require_marker => {
            let has_config = dir.join("config.json").is_file();
            let has_db = dir.join("data").join(DATABASE_NAME).is_file();
            let erasing = dir.join(ERASE_MARKER_FILE).is_file();
            if !has_config && !has_db && !erasing {
                return Err(format!(
                    "refusing to delete {} because it contains neither config.json nor data/{DATABASE_NAME}",
                    dir.display()
                ));
            }
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "refusing unreadable data folder {}: {e}",
                dir.display()
            ));
        }
    }
    Ok(())
}

fn has_parent_dir_traversal(path: &Path) -> bool {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return true;
    }
    // Also catch backslash-separated `..` on Unix hosts when testing Windows paths.
    path.to_string_lossy()
        .split(['/', '\\'])
        .any(|seg| seg == "..")
}

/// Returns true if `path` is absolute on the current OS or looks like a Windows drive/UNC path.
pub fn is_absolute_any_os(path: &Path) -> bool {
    if path.is_absolute() {
        return true;
    }
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || s.starts_with("\\\\")
}

fn is_root_any_os(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let trimmed = s.trim();
    if trimmed == "/" || trimmed == "\\" {
        return true;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    if bytes.len() == 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return true;
    }
    let has_normal = path.components().any(|c| matches!(c, Component::Normal(_)));
    !has_normal
}

fn paths_refer_to_same_existing_entry(a: &Path, b: &Path) -> Result<bool, String> {
    let ca = match std::fs::canonicalize(a) {
        Ok(p) => Some(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(format!(
                "refusing deletion because target path {} cannot be resolved: {e}",
                a.display()
            ));
        }
    };
    let cb = match std::fs::canonicalize(b) {
        Ok(p) => Some(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(format!(
                "refusing deletion because home path {} cannot be resolved: {e}",
                b.display()
            ));
        }
    };
    Ok(matches!((ca, cb), (Some(pa), Some(pb)) if pa == pb))
}

fn same_path_normalized_for(a: &Path, b: &Path, os: TargetOs) -> bool {
    let na = normalize_for_compare(a, os);
    let nb = normalize_for_compare(b, os);
    if os == TargetOs::Windows {
        na.eq_ignore_ascii_case(&nb)
    } else {
        na == nb
    }
}

fn normalize_for_compare(p: &Path, os: TargetOs) -> String {
    let raw = p.to_string_lossy();
    let unified = if os == TargetOs::Windows {
        raw.replace('\\', "/")
    } else {
        raw.into_owned()
    };
    let mut collapsed = String::with_capacity(unified.len());
    let mut prev_slash = false;
    for ch in unified.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
                prev_slash = true;
            }
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    if collapsed.len() > 1 {
        collapsed.trim_end_matches('/').to_owned()
    } else {
        collapsed
    }
}
