//! The pinned tools, root-safe file writes and the guest-agent injection the
//! admin step uses (`internal/macvm/pins.go`, `files.go`, `image.go`).

use crate::bridge::normalize_mac;
use crate::host::MacHost;
use crate::names::{MacNames, SOFTNET_EXE, TART_APP, tart_exe};
use cashpilot_securevm_core::gojson::path_err;
use cashpilot_securevm_core::{Ctx, read_json};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

/// pins.go:5 `Pin`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pin {
    pub name: &'static str,
    pub version: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: i64,
}

/// pins.go:19
pub const TART_PIN: Pin = Pin {
    name: "tart",
    version: "2.42.0",
    url: "https://github.com/cirruslabs/tart/releases/download/2.42.0/tart.tar.gz",
    sha256: "a95dda214b5f676298430d665a8174992e6b300dd20c653385b60481ae819ddf",
    size: 0,
};
/// pins.go:26
pub const SOFTNET_PIN: Pin = Pin {
    name: "softnet",
    version: "0.26.0",
    url: "https://github.com/cirruslabs/softnet/releases/download/0.26.0/softnet.tar.gz",
    sha256: "8469759f9cdfaaba52a150b629877985129308461702bc074c3ad7727837db82",
    size: 0,
};
/// pins.go:32
pub const AGENT_PIN: Pin = Pin {
    name: "tart-guest-agent",
    version: "0.15.0",
    url: "https://github.com/cirruslabs/tart-guest-agent/releases/download/v0.15.0/tart-guest-agent-darwin-all.tar.gz",
    sha256: "eb47f402f18e742a8ea96344115ca776179f9c4c67494bc0c46a10a68db280b7",
    size: 0,
};
/// pins.go:40
pub const IPSW_PIN: Pin = Pin {
    name: "macOS",
    version: "26.6.2 (25G83)",
    url: "https://updates.cdn-apple.com/2026SummerFCS/fullrestores/140-75212/A2A24B94-1FC1-45A3-93F7-C51B02AF1F4D/UniversalMac_26.6.2_25G83_Restore.ipsw",
    sha256: "885503b7f4b06609e9a512f2befd40f59730640a3f1233e3892d60affdd51c95",
    size: 19_772_231_540,
};

/// files.go:47 `errLink`.
pub const ERR_LINK: &str = "refused: the path runs through a link or a non-folder";

/// files.go:51 `SafeDir`: makes `rel` under `root`, root:wheel 755, refusing
/// any existing part that is not a real folder.
pub fn safe_dir<H: MacHost>(h: &H, root: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut cur = root.to_path_buf();
    match fs::symlink_metadata(&cur) {
        Ok(m) if m.is_dir() => {}
        _ => return Err(format!("{}: {ERR_LINK}", cur.display())),
    }
    for part in rel.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            if part == ".." {
                return Err(ERR_LINK.into());
            }
            continue;
        }
        cur = cur.join(part);
        match fs::symlink_metadata(&cur) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                mkdir(&cur, 0o755).map_err(|e| path_err("mkdir", &cur, &e))?;
                h.lchown(&cur, 0, 0)
                    .map_err(|e| path_err("lchown", &cur, &e))?;
            }
            Err(e) => return Err(path_err("lstat", &cur, &e)),
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                return Err(format!("{}: {ERR_LINK}", cur.display()));
            }
            Ok(_) => {}
        }
    }
    Ok(cur)
}

/// files.go:85 `SafeWrite`.
pub fn safe_write<H: MacHost>(
    h: &H,
    root: &Path,
    rel: &str,
    b: &[u8],
    perm: u32,
) -> Result<(), String> {
    let (dir_rel, base) = match rel.rsplit_once('/') {
        Some((d, b)) => (d, b),
        None => (".", rel),
    };
    let dir = safe_dir(h, root, dir_rel)?;
    let path = dir.join(base);
    if let Ok(m) = fs::symlink_metadata(&path) {
        if !m.file_type().is_file() {
            return Err(format!("{}: {ERR_LINK}", path.display()));
        }
        fs::remove_file(&path).map_err(|e| path_err("remove", &path, &e))?;
    }
    let mut f = open_nofollow(&path, true, perm).map_err(|e| path_err("open", &path, &e))?;
    f.write_all(b).map_err(|e| path_err("write", &path, &e))?;
    // files.go:111-115: chown and chmod the open file, not the path.
    h.fchown(&f, 0, 0)
        .map_err(|e| path_err("chown", &path, &e))?;
    set_file_perm(&f, perm).map_err(|e| path_err("chmod", &path, &e))?;
    Ok(())
}

/// files.go:119 `copyFile`: a new file `dst`, mode `perm`.
pub fn copy_file(src: &Path, dst: &Path, perm: u32) -> Result<(), String> {
    let mut input = fs::File::open(src).map_err(|e| path_err("open", src, &e))?;
    match input.metadata() {
        Ok(m) if m.is_file() => {}
        _ => return Err(format!("{} is not a regular file", src.display())),
    }
    let mut out = open_nofollow(dst, true, perm).map_err(|e| path_err("open", dst, &e))?;
    io::copy(&mut input, &mut out).map_err(|e| path_err("write", dst, &e))?;
    Ok(())
}

/// files.go:13 `openLog`: truncated, mode `perm`, never through a link.
pub fn open_log(path: &Path, perm: u32) -> io::Result<fs::File> {
    let f = open_trunc_nofollow(path, perm)?;
    set_file_perm(&f, perm)?;
    Ok(f)
}

/// A new folder under `dir` that only its maker can enter, from the moment it
/// exists. The default mode would leave it open to every user.
pub(crate) fn private_dir(prefix: &str, dir: &Path) -> Result<tempfile::TempDir, String> {
    let mut b = tempfile::Builder::new();
    b.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(fs::Permissions::from_mode(0o700));
    }
    b.tempdir_in(dir)
        .map_err(|e| path_err("mkdirtemp", dir, &e))
}

fn mkdir(p: &Path, perm: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(perm).create(p)
    }
    #[cfg(not(unix))]
    {
        let _ = perm;
        fs::create_dir(p)
    }
}

/// `(*os.File).Chmod`.
fn set_file_perm(f: &fs::File, perm: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(fs::Permissions::from_mode(perm))
    }
    #[cfg(not(unix))]
    {
        let _ = (f, perm);
        Ok(())
    }
}

pub(crate) fn set_perm(p: &Path, perm: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(perm))
    }
    #[cfg(not(unix))]
    {
        let _ = (p, perm);
        Ok(())
    }
}

fn open_nofollow(p: &Path, excl: bool, perm: u32) -> io::Result<fs::File> {
    let mut o = OpenOptions::new();
    o.write(true);
    if excl {
        o.create_new(true);
    } else {
        o.create(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(perm).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(not(unix))]
    let _ = perm;
    o.open(p)
}

fn open_trunc_nofollow(p: &Path, perm: u32) -> io::Result<fs::File> {
    let mut o = OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(perm).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(not(unix))]
    let _ = perm;
    o.open(p)
}

/// image.go:127 `fileHashIs`.
pub fn file_hash_is(path: &Path, want: &str) -> Result<bool, String> {
    let mut f = fs::File::open(path).map_err(|e| path_err("open", path, &e))?;
    let mut h = Sha256::new();
    io::copy(&mut f, &mut h).map_err(|e| path_err("read", path, &e))?;
    Ok(hex::encode(h.finalize()) == want)
}

/// image.go:142 `Extract`.
///
/// The files belong to the user that runs it, not to the user ids the archive
/// names: one of them can be a user of this Mac, who could then change a tool
/// before root installs it.
pub fn extract<H: MacHost>(h: &H, ctx: &Ctx, archive: &Path, dir: &Path) -> Result<(), String> {
    match fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(path_err("unlinkat", dir, &e)),
    }
    fs::create_dir_all(dir).map_err(|e| path_err("mkdir", dir, &e))?;
    let a = archive.display().to_string();
    let d = dir.display().to_string();
    h.run(
        ctx,
        "/usr/bin/tar",
        &["--no-same-owner", "-xzf", &a, "-C", &d],
    )
    .map(|_| ())
    .map_err(|e| e.message)
}

/// image.go:154 `Tools`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tools {
    pub dir: PathBuf,
    pub tart: PathBuf,
    pub tart_app: PathBuf,
    pub softnet: PathBuf,
    pub agent: PathBuf,
}

/// image.go:163 `ToolsAt`.
pub fn tools_at(dir: &Path) -> Tools {
    Tools {
        dir: dir.to_path_buf(),
        tart_app: dir.join("tart").join(TART_APP),
        tart: tart_exe(&dir.join("tart")),
        softnet: dir.join("softnet").join(SOFTNET_EXE),
        agent: dir.join("agent").join("tart-guest-agent"),
    }
}

/// image.go:197 `IPSWPath`.
pub fn ipsw_path(tart_home: &Path) -> PathBuf {
    let base = IPSW_PIN.url.rsplit('/').next().unwrap_or(IPSW_PIN.url);
    tart_home.join("cache").join("IPSWs").join(base)
}

/// image.go:255 `VMConfig`.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct VmConfig {
    #[serde(rename = "macAddress")]
    pub mac: String,
    pub os: String,
    pub arch: String,
}

/// image.go:261 `ReadVMConfig`.
pub fn read_vm_config(n: &MacNames, tart_home: &Path) -> Result<VmConfig, String> {
    let c: VmConfig = read_json(&n.vm_dir(tart_home).join("config.json")).map_err(|e| e.message)?;
    if normalize_mac(&c.mac).is_none() || c.os != "darwin" {
        return Err("the VM's config.json is not a macOS VM's".into());
    }
    Ok(c)
}

/// image.go:274 `guestAgentPlist`.
pub const GUEST_AGENT_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>org.cashpilot.guest-agent</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/local/libexec/tart-guest-agent</string>
    <string>--run-rpc</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardErrorPath</key><string>/var/log/cashpilot-guest-agent.log</string>
</dict>
</plist>
"#;

static ATTACHED_WHOLE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"<string>/dev/(disk[0-9]+)</string>").unwrap());

/// image.go:296 `Inject`: the guest agent, its LaunchDaemon and the Setup
/// Assistant marker, written into the stopped VM's disk.
pub fn inject<H: MacHost>(h: &H, ctx: &Ctx, disk: &Path, agent: &Path) -> Result<(), String> {
    inject_at(h, ctx, disk, agent, Path::new("/private/var/run"))
}

/// [`inject`] with the folder its mount point goes under.
///
/// The VM's owner controls every mode and owner on that disk, and a mounted
/// volume's root folder covers the mode of the folder it is mounted on. So the
/// volume goes one level below a folder only root can enter: no other user
/// can reach a folder on it and swap it for a link while root writes there.
fn inject_at<H: MacHost>(
    h: &H,
    ctx: &Ctx,
    disk: &Path,
    agent: &Path,
    run_dir: &Path,
) -> Result<(), String> {
    let d = disk.display().to_string();
    let out = h
        .run(
            ctx,
            "/usr/bin/hdiutil",
            &[
                "attach",
                "-imagekey",
                "diskimage-class=CRawDiskImage",
                "-nomount",
                "-noverify",
                "-plist",
                &d,
            ],
        )
        .map_err(|e| format!("could not open the VM's disk: {}", e.message))?;
    let pc = ctx.without_cancel().with_timeout(Duration::from_secs(30));
    let (mut whole, slices, aerr) = attached_disk(h, &pc, &out);
    if whole.is_empty()
        && let Some(m) = ATTACHED_WHOLE.captures(&out)
    {
        whole = m[1].to_owned();
    }
    let res = (|| {
        if let Some(e) = aerr {
            return Err(e);
        }
        let vol = data_volume(h, ctx, &slices)?;
        // Kept, so nothing ever deletes through a volume that did not unmount.
        let guard = private_dir("cashpilot-vmdisk.", run_dir)?.keep();
        let mnt = guard.join("data");
        let r = (|| {
            mkdir(&mnt, 0o700).map_err(|e| path_err("mkdir", &mnt, &e))?;
            let m = mnt.display().to_string();
            h.run(
                ctx,
                "/sbin/mount_apfs",
                &["-o", "nobrowse,nosuid,nodev", &format!("/dev/{vol}"), &m],
            )
            .map_err(|e| format!("could not mount the VM's data volume: {}", e.message))?;
            let r = (|| {
                let agent_bytes = fs::read(agent).map_err(|e| path_err("open", agent, &e))?;
                safe_write(
                    h,
                    &mnt,
                    "usr/local/libexec/tart-guest-agent",
                    &agent_bytes,
                    0o755,
                )?;
                safe_write(
                    h,
                    &mnt,
                    "Library/LaunchDaemons/org.cashpilot.guest-agent.plist",
                    GUEST_AGENT_PLIST.as_bytes(),
                    0o644,
                )?;
                safe_write(h, &mnt, "private/var/db/.AppleSetupDone", &[], 0o644)
            })();
            let _ = h.run(&ctx.without_cancel(), "/sbin/umount", &[&m]);
            r
        })();
        let _ = fs::remove_dir(&mnt);
        let _ = fs::remove_dir(&guard);
        r
    })();
    let mut res = res;
    if !whole.is_empty() {
        let bg = ctx.without_cancel();
        if h.run(&bg, "/usr/bin/hdiutil", &["detach", &whole]).is_err()
            && let Err(f) = h.run(&bg, "/usr/bin/hdiutil", &["detach", "-force", &whole])
            && res.is_ok()
        {
            res = Err(format!("could not release the VM's disk: {}", f.message));
        }
    }
    res
}

/// image.go:360 `attachedDisk`: the whole disk, its APFS slices, and the
/// error Go returns beside them.
fn attached_disk<H: MacHost>(
    h: &H,
    ctx: &Ctx,
    plist: &str,
) -> (String, Vec<String>, Option<String>) {
    let js = match plist_json(h, ctx, plist) {
        Ok(j) => j,
        Err(e) => return (String::new(), Vec::new(), Some(e)),
    };
    #[derive(serde::Deserialize)]
    struct Entity {
        #[serde(rename = "dev-entry", default)]
        dev: String,
        #[serde(rename = "content-hint", default)]
        content: String,
    }
    #[derive(serde::Deserialize)]
    struct A {
        #[serde(rename = "system-entities", default)]
        entities: Vec<Entity>,
    }
    let a: A = match serde_json::from_str(&js) {
        Ok(a) => a,
        Err(e) => return (String::new(), Vec::new(), Some(e.to_string())),
    };
    let mut whole = String::new();
    let mut slices = Vec::new();
    for e in a.entities {
        let d = e.dev.strip_prefix("/dev/").unwrap_or(&e.dev).to_owned();
        if e.content == "GUID_partition_scheme" {
            whole = d;
        } else if e.content == "Apple_APFS" {
            slices.push(d);
        }
    }
    if whole.is_empty() || slices.is_empty() {
        return (
            whole,
            Vec::new(),
            Some("the VM's disk holds no macOS volume".into()),
        );
    }
    (whole, slices, None)
}

/// image.go:391 `dataVolume`.
fn data_volume<H: MacHost>(h: &H, ctx: &Ctx, slices: &[String]) -> Result<String, String> {
    let out = h
        .run(ctx, "/usr/sbin/diskutil", &["apfs", "list", "-plist"])
        .map_err(|e| e.message)?;
    let js = plist_json(h, ctx, &out)?;
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Store {
        #[serde(default)]
        device_identifier: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Vol {
        #[serde(default)]
        device_identifier: String,
        #[serde(default)]
        roles: Vec<String>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Container {
        #[serde(default)]
        physical_stores: Vec<Store>,
        #[serde(default)]
        volumes: Vec<Vol>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct L {
        #[serde(default)]
        containers: Vec<Container>,
    }
    let l: L = serde_json::from_str(&js).map_err(|e| e.to_string())?;
    for c in l.containers {
        let ours = c
            .physical_stores
            .iter()
            .any(|ps| slices.contains(&ps.device_identifier));
        if !ours {
            continue;
        }
        for v in c.volumes {
            if v.roles.iter().any(|r| r == "Data") {
                return Ok(v.device_identifier);
            }
        }
    }
    Err("the VM's disk has no Data volume; macOS did not finish installing".into())
}

/// image.go:438 `plistJSON`: `plutil -convert json -o - -` on stdin.
fn plist_json<H: MacHost>(h: &H, ctx: &Ctx, plist: &str) -> Result<String, String> {
    let args: Vec<String> = ["-convert", "json", "-o", "-", "-"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    h.run_input(ctx, Some(plist), "/usr/bin/plutil", &args)
        .map_err(|e| e.message)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn tools_and_ipsw_paths_match_go() {
        let t = tools_at(Path::new("/Users/u/Library/Caches/CashPilot/securevm"));
        assert_eq!(
            t.tart,
            PathBuf::from(
                "/Users/u/Library/Caches/CashPilot/securevm/tart/tart.app/Contents/MacOS/tart"
            )
        );
        assert_eq!(
            t.softnet,
            PathBuf::from("/Users/u/Library/Caches/CashPilot/securevm/softnet/softnet")
        );
        assert_eq!(
            t.agent,
            PathBuf::from("/Users/u/Library/Caches/CashPilot/securevm/agent/tart-guest-agent")
        );
        assert_eq!(
            ipsw_path(Path::new("/Users/u/.tart")),
            PathBuf::from("/Users/u/.tart/cache/IPSWs/UniversalMac_26.6.2_25G83_Restore.ipsw")
        );
    }

    /// The volume's own root folder may be open to everyone, so only the
    /// folder above the mount point keeps other users out.
    #[test]
    fn the_guest_volume_is_mounted_where_only_root_can_reach_it() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let run = d.path().canonicalize().unwrap();
        let agent = run.join("agent");
        fs::write(&agent, b"agent").unwrap();
        let mounts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut h = crate::fake::FakeHost::new();
        h.answer(
            "/usr/bin/plutil",
            Ok(r#"{"system-entities":[{"dev-entry":"/dev/disk9","content-hint":"GUID_partition_scheme"},{"dev-entry":"/dev/disk9s2","content-hint":"Apple_APFS"}],
                "Containers":[{"PhysicalStores":[{"DeviceIdentifier":"disk9s2"}],"Volumes":[{"DeviceIdentifier":"disk10s5","Roles":["Data"]}]}]}"#),
        );
        let (seen, top) = (mounts.clone(), run.clone());
        h.on_run = Some(Box::new(move |line| {
            if let Some(m) =
                line.strip_prefix("/sbin/mount_apfs -o nobrowse,nosuid,nodev /dev/disk10s5 ")
            {
                let m = PathBuf::from(m);
                // What a mount does: the volume's mode replaces the folder's.
                fs::set_permissions(&m, fs::Permissions::from_mode(0o777)).unwrap();
                let closed = m
                    .ancestors()
                    .skip(1)
                    .take_while(|p| *p != top)
                    .any(|p| fs::metadata(p).unwrap().permissions().mode() & 0o077 == 0);
                seen.borrow_mut().push((m, closed));
            }
        }));
        inject_at(&h, &Ctx::background(), &run.join("disk.img"), &agent, &run).unwrap();
        let mounts = mounts.borrow();
        assert_eq!(mounts.len(), 1);
        assert!(mounts[0].1, "{} can be reached", mounts[0].0.display());
        assert_eq!(
            fs::read(mounts[0].0.join("usr/local/libexec/tart-guest-agent")).unwrap(),
            b"agent"
        );
    }

    #[test]
    fn staged_tools_are_out_of_reach_and_never_get_the_archive_owner() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = private_dir(".stage.", d.path()).unwrap();
        assert_eq!(
            fs::metadata(p.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let h = crate::fake::FakeHost::new();
        extract(
            &h,
            &Ctx::background(),
            Path::new("/a.tar.gz"),
            &p.path().join("t"),
        )
        .unwrap();
        assert!(
            h.calls.borrow()[0].starts_with("/usr/bin/tar --no-same-owner -xzf /a.tar.gz -C "),
            "{:?}",
            h.calls.borrow()
        );
    }

    #[test]
    fn file_hash_checks_sha256() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a");
        fs::write(&p, b"abc").unwrap();
        assert!(
            file_hash_is(
                &p,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            )
            .unwrap()
        );
        assert!(!file_hash_is(&p, TART_PIN.sha256).unwrap());
    }
}
