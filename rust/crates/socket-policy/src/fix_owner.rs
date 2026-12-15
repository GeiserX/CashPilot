//! Descriptor-relative ownership repair for `/data` and `/fleet` (P1-1, P1-2).
//!
//! Opens each directory and file once with `O_NOFOLLOW`, inspects `fstat` on
//! the opened file descriptor (owner, device, file type, and link count), and
//! applies `fchown` / `fchmod` to that same descriptor. Never follows symlinks,
//! never crosses filesystem boundaries (`st_dev`) or mount points listed in
//! `/proc/self/mountinfo`, never chmods unless `fchown` succeeded on a
//! root-owned top-level directory, and skips recursive repair if `mountinfo`
//! cannot be read.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Maximum directory recursion depth for ownership repair (M3).
pub const MAX_WALK_DEPTH: usize = 256;

/// Options for [`repair_dir`].
#[derive(Clone)]
pub struct RepairOptions {
    pub recursive: bool,
    pub chmod_root: Option<u32>,
    pub from_uid: u32,
    pub to_uid: u32,
    pub to_gid: u32,
    pub mountinfo_path: PathBuf,
}

/// Summary of a repair pass.
#[derive(Default, PartialEq, Eq)]
pub struct RepairReport {
    pub top_chowned: bool,
    pub top_chmodded: bool,
    pub entries_chowned: usize,
    pub skipped_recursive_mountinfo: bool,
    pub skipped_symlink_root: bool,
    pub skipped_owner_uid: Option<u32>,
    pub errors: Vec<String>,
}

/// Parse `/proc/self/mountinfo` content and return mount points strictly under
/// `target/` (with octal escapes like `\040` decoded).
pub fn parse_submounts(mountinfo: &str, target: &Path) -> HashSet<String> {
    let base = target.to_string_lossy();
    let trimmed = base.trim_end_matches('/');
    let prefix = format!("{trimmed}/");
    let mut mounts = HashSet::new();
    for line in mountinfo.lines() {
        let mut fields = line.split(' ');
        // Field 5 (0-indexed: 4) is the mount point in Linux proc mountinfo.
        if let Some(raw_mp) = fields.nth(4) {
            let decoded = unescape_mountinfo(raw_mp);
            if decoded.starts_with(&prefix) {
                mounts.insert(decoded.trim_end_matches('/').to_owned());
            }
        }
    }
    mounts
}

fn unescape_mountinfo(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && (b'0'..=b'7').contains(&bytes[i + 1])
            && (b'0'..=b'7').contains(&bytes[i + 2])
            && (b'0'..=b'7').contains(&bytes[i + 3])
        {
            let val =
                ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(unix)]
mod unix_impl {
    use super::{MAX_WALK_DEPTH, RepairOptions, RepairReport, parse_submounts};
    use std::collections::HashSet;
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    fn fstat_fd(fd: RawFd) -> io::Result<libc::stat> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is a valid open file descriptor and `st` is valid writable memory.
        let rc = unsafe { libc::fstat(fd, &mut st) };
        if rc != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(st)
        }
    }

    fn fchown_fd(fd: RawFd, uid: u32, gid: u32) -> io::Result<()> {
        // SAFETY: `fd` is an open file descriptor owned by this process.
        let rc = unsafe { libc::fchown(fd, uid as libc::uid_t, gid as libc::gid_t) };
        if rc != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn fchmod_fd(fd: RawFd, mode: u32) -> io::Result<()> {
        // SAFETY: `fd` is an open file descriptor owned by this process.
        let rc = unsafe { libc::fchmod(fd, mode as libc::mode_t) };
        if rc != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn open_root_dir(target: &Path) -> Result<OwnedFd, io::Error> {
        let c_path = CString::new(target.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in path"))?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `c_path` is a valid NUL-terminated C string.
        let fd = unsafe { libc::open(c_path.as_ptr(), flags) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: `fd` was just returned by `open` and is owned exclusively here.
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn open_child_nofollow(dir_fd: RawFd, name: &CStr) -> Result<OwnedFd, io::Error> {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        // SAFETY: `dir_fd` is an open directory fd and `name` is a valid NUL-terminated C string.
        let fd = unsafe { libc::openat(dir_fd, name.as_ptr(), flags) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: `fd` was just returned by `openat` and is owned exclusively here.
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn read_dir_entries(dir_fd: RawFd) -> io::Result<Vec<CString>> {
        // SAFETY: dup'ing a valid open directory fd yields an independent fd for fdopendir.
        let dup_fd = unsafe { libc::fcntl(dir_fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `dup_fd` is an open directory fd; `fdopendir` takes ownership on success.
        let dir = unsafe { libc::fdopendir(dup_fd) };
        if dir.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: `fdopendir` failed, so we still own `dup_fd`.
            unsafe { libc::close(dup_fd) };
            return Err(err);
        }

        let mut names = Vec::new();
        loop {
            // SAFETY: `dir` is a valid DIR* stream.
            let entry = unsafe { libc::readdir(dir) };
            if entry.is_null() {
                break;
            }
            // SAFETY: `d_name` is a NUL-terminated string inside the dirent returned by readdir.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let bytes = name.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            names.push(name.to_owned());
        }
        // SAFETY: closes `dir` and its underlying `dup_fd`.
        unsafe { libc::closedir(dir) };
        Ok(names)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_dir<F, S>(
        dir_fd: RawFd,
        cur_path: &str,
        root_dev: libc::dev_t,
        mounts: &HashSet<String>,
        opts: &RepairOptions,
        report: &mut RepairReport,
        chown_fn: &F,
        stat_fn: &S,
        depth: usize,
    ) where
        F: Fn(RawFd, u32, u32) -> io::Result<()>,
        S: Fn(RawFd) -> io::Result<libc::stat>,
    {
        if depth >= MAX_WALK_DEPTH {
            report.errors.push(format!(
                "max walk depth ({MAX_WALK_DEPTH}) exceeded at {cur_path}; skipping subtree"
            ));
            return;
        }
        let entries = match read_dir_entries(dir_fd) {
            Ok(v) => v,
            Err(e) => {
                report
                    .errors
                    .push(format!("cannot read directory {cur_path}: {e}"));
                return;
            }
        };

        for name in entries {
            let name_str = name.to_string_lossy();
            let child_path = format!("{cur_path}/{name_str}");
            // P1-2: skip mount points BEFORE opening or walking into them.
            if mounts.contains(&child_path) {
                continue;
            }

            let child_fd = match open_child_nofollow(dir_fd, &name) {
                Ok(fd) => fd,
                Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                    // Symlink: never follow or chown.
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    report.errors.push(format!("cannot open {child_path}: {e}"));
                    continue;
                }
            };

            let st = match stat_fn(child_fd.as_raw_fd()) {
                Ok(st) => st,
                Err(e) => {
                    report.errors.push(format!("cannot stat {child_path}: {e}"));
                    continue;
                }
            };

            // P1-1: never cross filesystem boundaries.
            if st.st_dev != root_dev {
                continue;
            }

            let ftype = st.st_mode & libc::S_IFMT;
            if ftype == libc::S_IFDIR {
                if st.st_uid == opts.from_uid {
                    match chown_fn(child_fd.as_raw_fd(), opts.to_uid, opts.to_gid) {
                        Ok(()) => report.entries_chowned += 1,
                        Err(e) => report
                            .errors
                            .push(format!("fchown {child_path} failed: {e}")),
                    }
                }
                walk_dir(
                    child_fd.as_raw_fd(),
                    &child_path,
                    root_dev,
                    mounts,
                    opts,
                    report,
                    chown_fn,
                    stat_fn,
                    depth + 1,
                );
            } else if ftype == libc::S_IFREG {
                // P1-1: check link count and owner on the opened fd before fchown.
                if st.st_nlink == 1 && st.st_uid == opts.from_uid {
                    match chown_fn(child_fd.as_raw_fd(), opts.to_uid, opts.to_gid) {
                        Ok(()) => report.entries_chowned += 1,
                        Err(e) => report
                            .errors
                            .push(format!("fchown {child_path} failed: {e}")),
                    }
                }
            }
        }
    }

    pub fn repair_dir_with_stat<F, M, S>(
        target: &Path,
        opts: &RepairOptions,
        chown_fn: F,
        chmod_fn: M,
        stat_fn: S,
    ) -> RepairReport
    where
        F: Fn(RawFd, u32, u32) -> io::Result<()>,
        M: Fn(RawFd, u32) -> io::Result<()>,
        S: Fn(RawFd) -> io::Result<libc::stat>,
    {
        let mut report = RepairReport::default();

        let root_fd = match open_root_dir(target) {
            Ok(fd) => fd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return report,
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                report.skipped_symlink_root = true;
                return report;
            }
            Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => {
                // On Linux/macOS, O_DIRECTORY|O_NOFOLLOW on a symlink may return ENOTDIR or ELOOP.
                if std::fs::symlink_metadata(target)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    report.skipped_symlink_root = true;
                }
                return report;
            }
            Err(e) => {
                report
                    .errors
                    .push(format!("cannot open {}: {e}", target.display()));
                return report;
            }
        };

        let root_st = match stat_fn(root_fd.as_raw_fd()) {
            Ok(st) => st,
            Err(e) => {
                report
                    .errors
                    .push(format!("cannot stat {}: {e}", target.display()));
                return report;
            }
        };

        // P1-2: chown top folder only if owned by `from_uid` (root), and chmod
        // only after a successful chown.
        if root_st.st_uid == opts.from_uid {
            match chown_fn(root_fd.as_raw_fd(), opts.to_uid, opts.to_gid) {
                Ok(()) => {
                    report.top_chowned = true;
                    if let Some(mode) = opts.chmod_root {
                        match chmod_fn(root_fd.as_raw_fd(), mode) {
                            Ok(()) => report.top_chmodded = true,
                            Err(e) => report
                                .errors
                                .push(format!("fchmod {} failed: {e}", target.display())),
                        }
                    }
                }
                Err(e) => {
                    report
                        .errors
                        .push(format!("fchown {} failed: {e}", target.display()));
                }
            }
        }

        // M2 (P1-2): never recurse into a share root owned by a foreign user.
        if root_st.st_uid != opts.from_uid && root_st.st_uid != opts.to_uid {
            report.skipped_owner_uid = Some(root_st.st_uid);
            return report;
        }

        if !opts.recursive {
            return report;
        }

        // P1-2: if reading mountinfo fails, skip recursive repair and report.
        let mountinfo = match std::fs::read_to_string(&opts.mountinfo_path) {
            Ok(text) => text,
            Err(e) => {
                report.skipped_recursive_mountinfo = true;
                report.errors.push(format!(
                    "cannot read {} ({e}); skipping recursive repair of {}",
                    opts.mountinfo_path.display(),
                    target.display()
                ));
                return report;
            }
        };
        let mounts = parse_submounts(&mountinfo, target);
        let cur_path = target.to_string_lossy().trim_end_matches('/').to_owned();
        walk_dir(
            root_fd.as_raw_fd(),
            &cur_path,
            root_st.st_dev,
            &mounts,
            opts,
            &mut report,
            &chown_fn,
            &stat_fn,
            0,
        );
        report
    }

    pub fn repair_dir_with<F, M>(
        target: &Path,
        opts: &RepairOptions,
        chown_fn: F,
        chmod_fn: M,
    ) -> RepairReport
    where
        F: Fn(RawFd, u32, u32) -> io::Result<()>,
        M: Fn(RawFd, u32) -> io::Result<()>,
    {
        repair_dir_with_stat(target, opts, chown_fn, chmod_fn, fstat_fd)
    }

    pub fn repair_dir(target: &Path, opts: &RepairOptions) -> RepairReport {
        repair_dir_with(target, opts, fchown_fd, fchmod_fd)
    }
}

#[cfg(unix)]
pub use unix_impl::{repair_dir, repair_dir_with, repair_dir_with_stat};

#[cfg(not(unix))]
pub fn repair_dir(_target: &Path, _opts: &RepairOptions) -> RepairReport {
    RepairReport::default()
}

/// CLI entrypoint for `fix-owner [--recursive] [--chmod-root OCTAL] [--mountinfo PATH] <target> <uid> <gid>`.
pub fn run_cli(args: &[String]) -> u8 {
    let mut recursive = false;
    let mut chmod_root: Option<u32> = None;
    let mut mountinfo_path = PathBuf::from("/proc/self/mountinfo");
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--recursive" => {
                recursive = true;
                i += 1;
            }
            "--chmod-root" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("entrypoint: --chmod-root requires an octal mode");
                    return 64;
                };
                match u32::from_str_radix(val.trim_start_matches('0'), 8)
                    .or_else(|_| u32::from_str_radix(val, 8))
                {
                    Ok(mode) => chmod_root = Some(mode),
                    Err(_) => {
                        eprintln!("entrypoint: invalid --chmod-root mode {val:?}");
                        return 64;
                    }
                }
                i += 2;
            }
            "--mountinfo" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("entrypoint: --mountinfo requires a path");
                    return 64;
                };
                mountinfo_path = PathBuf::from(val);
                i += 2;
            }
            other if other.starts_with('-') => {
                eprintln!("entrypoint: unknown fix-owner flag {other:?}");
                return 64;
            }
            other => {
                positional.push(other.to_owned());
                i += 1;
            }
        }
    }

    if positional.len() != 3 {
        eprintln!(
            "usage: fix-owner [--recursive] [--chmod-root 0700] [--mountinfo PATH] <target> <uid> <gid>"
        );
        return 64;
    }

    let target = PathBuf::from(&positional[0]);
    let Ok(to_uid) = positional[1].parse::<u32>() else {
        eprintln!("entrypoint: invalid uid {:?}", positional[1]);
        return 64;
    };
    let Ok(to_gid) = positional[2].parse::<u32>() else {
        eprintln!("entrypoint: invalid gid {:?}", positional[2]);
        return 64;
    };

    let opts = RepairOptions {
        recursive,
        chmod_root,
        from_uid: 0,
        to_uid,
        to_gid,
        mountinfo_path,
    };
    let report = repair_dir(&target, &opts);
    if let Some(uid) = report.skipped_owner_uid {
        eprintln!(
            "entrypoint: skipping ownership repair of {} (owner uid {uid})",
            target.display()
        );
    }
    if report.skipped_symlink_root {
        eprintln!(
            "entrypoint: {} is a symlink; ownership not changed",
            target.display()
        );
    }
    for err in &report.errors {
        eprintln!("entrypoint: {err}");
    }
    if !report.errors.is_empty() {
        eprintln!(
            "entrypoint: ownership repair of {} finished with {} error(s)",
            target.display(),
            report.errors.len()
        );
    }
    0
}

/// Check if `args` starts with `"fix-owner"`, and if so run [`run_cli`].
pub fn maybe_run_cli() -> Option<u8> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "fix-owner" {
        return None;
    }
    let rest: Vec<String> = match args.map(|a| a.into_string()).collect() {
        Ok(v) => v,
        Err(_) => {
            eprintln!("entrypoint: fix-owner arguments must be valid UTF-8");
            return Some(64);
        }
    };
    Some(run_cli(&rest))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use std::io;
    use std::os::unix::fs::symlink;

    fn current_uid() -> u32 {
        // SAFETY: getuid() has no preconditions and never fails.
        unsafe { libc::getuid() }
    }

    #[test]
    fn p1_1_and_p1_2_descriptor_walker_skips_symlinks_hardlinks_mounts_and_foreign_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let outside_file = outside.join("secret");
        fs::write(&outside_file, "x").unwrap();

        let data = tmp.path().join("data");
        fs::create_dir(&data).unwrap();
        let regular = data.join("cashpilot.db");
        fs::write(&regular, "db").unwrap();
        symlink(&outside, data.join("link_dir")).unwrap();
        symlink(&outside_file, data.join("link_file")).unwrap();
        let hardlinked = data.join("hardlinked.db");
        fs::hard_link(&outside_file, &hardlinked).unwrap();

        let mounted = data.join("submount");
        fs::create_dir(&mounted).unwrap();
        let inside_mount = mounted.join("should_not_touch.db");
        fs::write(&inside_mount, "m").unwrap();

        let mountinfo = tmp.path().join("mountinfo");
        fs::write(
            &mountinfo,
            format!(
                "42 1 8:1 / {} rw,relatime - ext4 /dev/sda1 rw\n",
                mounted.display()
            ),
        )
        .unwrap();

        let chowned_inodes = RefCell::new(Vec::<u64>::new());
        let chmodded = RefCell::new(Vec::<u32>::new());
        let uid = current_uid();
        let opts = RepairOptions {
            recursive: true,
            chmod_root: Some(0o700),
            from_uid: uid,
            to_uid: 1000,
            to_gid: 0,
            mountinfo_path: mountinfo.clone(),
        };

        let report = repair_dir_with(
            &data,
            &opts,
            |fd, _, _| {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                assert_eq!(unsafe { libc::fstat(fd, &mut st) }, 0);
                chowned_inodes.borrow_mut().push(st.st_ino);
                Ok(())
            },
            |_fd, mode| {
                chmodded.borrow_mut().push(mode);
                Ok(())
            },
        );

        assert!(report.top_chowned);
        assert!(report.top_chmodded);
        assert_eq!(*chmodded.borrow(), vec![0o700]);
        assert!(report.errors.is_empty(), "{:?}", report.errors);

        let ino = |p: &Path| {
            use std::os::unix::fs::MetadataExt;
            fs::symlink_metadata(p).unwrap().ino()
        };
        let seen = chowned_inodes.borrow();
        assert!(seen.contains(&ino(&data)));
        assert!(seen.contains(&ino(&regular)));
        assert!(!seen.contains(&ino(&hardlinked)), "hardlinked file chowned");
        assert!(!seen.contains(&ino(&outside)), "symlink target dir chowned");
        assert!(
            !seen.contains(&ino(&outside_file)),
            "symlink target file chowned"
        );
        assert!(!seen.contains(&ino(&mounted)), "mounted subdir chowned");
        assert!(
            !seen.contains(&ino(&inside_mount)),
            "file inside mount chowned"
        );

        // P1-2: foreign-owned top dir (from_uid != actual uid) is neither chowned nor chmodded.
        let foreign_opts = RepairOptions {
            from_uid: uid.wrapping_add(1),
            ..opts.clone()
        };
        let report_foreign = repair_dir_with(&data, &foreign_opts, |_, _, _| Ok(()), |_, _| Ok(()));
        assert!(!report_foreign.top_chowned);
        assert!(!report_foreign.top_chmodded);

        // P1-2: failed top-level fchown must NOT run fchmod, and must report the error.
        let chmod_called = RefCell::new(false);
        let report_fail = repair_dir_with(
            &data,
            &opts,
            |_, _, _| Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied")),
            |_, _| {
                *chmod_called.borrow_mut() = true;
                Ok(())
            },
        );
        assert!(!report_fail.top_chowned);
        assert!(!report_fail.top_chmodded);
        assert!(!*chmod_called.borrow(), "fchmod ran after failed fchown");
        assert!(!report_fail.errors.is_empty());

        // P1-2: unreadable mountinfo skips recursive repair and reports the error.
        let bad_mi_opts = RepairOptions {
            mountinfo_path: tmp.path().join("no-such-mountinfo"),
            ..opts
        };
        let report_mi = repair_dir_with(&data, &bad_mi_opts, |_, _, _| Ok(()), |_, _| Ok(()));
        assert!(report_mi.skipped_recursive_mountinfo);
        assert_eq!(report_mi.entries_chowned, 0);
        assert!(!report_mi.errors.is_empty());
    }

    #[test]
    fn m2_foreign_owner_root_does_not_recurse_and_l4_skips_different_st_dev_and_m3_caps_depth() {
        use std::os::unix::fs::MetadataExt;

        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        fs::create_dir(&data).unwrap();
        let child = data.join("root_owned.db");
        fs::write(&child, "db").unwrap();
        let other_dev_dir = data.join("other_dev");
        fs::create_dir(&other_dev_dir).unwrap();
        let other_dev_file = other_dev_dir.join("nested.db");
        fs::write(&other_dev_file, "m").unwrap();
        let mountinfo = tmp.path().join("mountinfo");
        fs::write(&mountinfo, "").unwrap();

        let data_ino = fs::symlink_metadata(&data).unwrap().ino();
        let child_ino = fs::symlink_metadata(&child).unwrap().ino();
        let other_dev_ino = fs::symlink_metadata(&other_dev_dir).unwrap().ino();
        let other_dev_file_ino = fs::symlink_metadata(&other_dev_file).unwrap().ino();

        let opts = RepairOptions {
            recursive: true,
            chmod_root: Some(0o700),
            from_uid: 0,
            to_uid: 1000,
            to_gid: 0,
            mountinfo_path: mountinfo.clone(),
        };

        // M2: foreign-owned top dir (uid 99) containing a root-owned child (uid 0).
        // Neither top dir nor child may be chowned.
        let chowned_foreign = RefCell::new(Vec::<u64>::new());
        let report_foreign = repair_dir_with_stat(
            &data,
            &opts,
            |fd, _, _| {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                assert_eq!(unsafe { libc::fstat(fd, &mut st) }, 0);
                chowned_foreign.borrow_mut().push(st.st_ino);
                Ok(())
            },
            |_, _| Ok(()),
            |fd| {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstat(fd, &mut st) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                st.st_uid = if st.st_ino == data_ino { 99 } else { 0 };
                Ok(st)
            },
        );
        assert!(!report_foreign.top_chowned);
        assert!(!report_foreign.top_chmodded);
        assert_eq!(
            report_foreign.entries_chowned,
            0,
            "recursed into foreign-owned share root: {:?}",
            chowned_foreign.borrow()
        );
        assert!(chowned_foreign.borrow().is_empty());
        assert_eq!(report_foreign.skipped_owner_uid, Some(99));

        // L4: different st_dev on child subdir with empty mountinfo must not cross mount.
        let chowned_dev = RefCell::new(Vec::<u64>::new());
        let report_dev = repair_dir_with_stat(
            &data,
            &opts,
            |fd, _, _| {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                assert_eq!(unsafe { libc::fstat(fd, &mut st) }, 0);
                chowned_dev.borrow_mut().push(st.st_ino);
                Ok(())
            },
            |_, _| Ok(()),
            |fd| {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstat(fd, &mut st) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                st.st_uid = 0;
                if st.st_ino == other_dev_ino || st.st_ino == other_dev_file_ino {
                    st.st_dev = st.st_dev.wrapping_add(1);
                }
                Ok(st)
            },
        );
        assert!(report_dev.top_chowned);
        assert!(chowned_dev.borrow().contains(&child_ino));
        assert!(
            !chowned_dev.borrow().contains(&other_dev_ino),
            "crossed st_dev boundary into dir"
        );
        assert!(
            !chowned_dev.borrow().contains(&other_dev_file_ino),
            "crossed st_dev boundary into file"
        );

        // M3: deep tree (> 256 levels) hits the depth cap and logs without failing.
        let deep_root = tmp.path().join("deep");
        fs::create_dir(&deep_root).unwrap();
        let mut dir_fds: Vec<libc::c_int> = Vec::new();
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let c_root = CString::new(deep_root.as_os_str().as_bytes()).unwrap();
            let c_a = CString::new("a").unwrap();
            let mut cur_fd =
                unsafe { libc::open(c_root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
            assert!(cur_fd >= 0);
            dir_fds.push(cur_fd);
            for _ in 0..270 {
                assert_eq!(unsafe { libc::mkdirat(cur_fd, c_a.as_ptr(), 0o700) }, 0);
                let nxt = unsafe {
                    libc::openat(
                        cur_fd,
                        c_a.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                    )
                };
                assert!(nxt >= 0);
                dir_fds.push(nxt);
                cur_fd = nxt;
            }
            for &fd in &dir_fds {
                unsafe { libc::close(fd) };
            }
        }
        let report_deep = repair_dir_with_stat(
            &deep_root,
            &opts,
            |_, _, _| Ok(()),
            |_, _| Ok(()),
            |fd| {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstat(fd, &mut st) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                st.st_uid = 0;
                Ok(st)
            },
        );
        // Clean up the deep tree via unlinkat so tempdir drop never hits PATH_MAX.
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let c_root = CString::new(deep_root.as_os_str().as_bytes()).unwrap();
            let c_a = CString::new("a").unwrap();
            let mut stack =
                vec![unsafe { libc::open(c_root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) }];
            loop {
                let top = *stack.last().unwrap();
                let nxt =
                    unsafe { libc::openat(top, c_a.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
                if nxt < 0 {
                    break;
                }
                stack.push(nxt);
            }
            while stack.len() > 1 {
                unsafe { libc::close(stack.pop().unwrap()) };
                let parent = *stack.last().unwrap();
                unsafe { libc::unlinkat(parent, c_a.as_ptr(), libc::AT_REMOVEDIR) };
            }
            unsafe { libc::close(stack.pop().unwrap()) };
        }
        assert!(
            report_deep
                .errors
                .iter()
                .any(|e| e.contains("max walk depth")),
            "expected max walk depth error, got: {:?}",
            report_deep.errors
        );
    }
}
