//! Names and paths of the macOS Secure VM (`internal/macvm/names.go`), keyed
//! by instance. The default instance is Go's names byte for byte.

use cashpilot_securevm_core::InstanceId;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// names.go:27
pub const ERR_UNSUPPORTED: &str = "the macOS Secure VM needs a Mac with Apple silicon";
/// names.go:30
pub const VM_NAME: &str = "CashPilot-VM";
/// names.go:33
pub const LABEL: &str = "org.cashpilot.securevm";
/// names.go:38
pub const ANCHOR: &str = "com.apple/cashpilot-vm";
/// names.go:62
pub const ROOT_DIR: &str = "/Library/Application Support/CashPilot/SecureVM";

// names.go:80-84
pub const DAEMON_EXE: &str = "cashpilot-securevm";
pub const SOFTNET_EXE: &str = "softnet";
pub const TART_APP: &str = "tart.app";

// names.go:90-103
pub const INSTALL_FILE: &str = "install.json";
pub const DESIRED_FILE: &str = "desired.json";
pub const STATUS_FILE: &str = "status.json";
pub const PROOF_FILE: &str = "proof.json";
pub const DENY_FILE: &str = "deny.list";
pub const GUARD_LOG: &str = "guard.log";
pub const TART_LOG: &str = "tart.log";
pub const RULES_FILE: &str = "rules.pf";
pub const PF_TOKEN: &str = "pf-token";
pub const SHARING_ORIG: &str = "internet-sharing.orig";
/// proof.go:25
pub const VERDICT_FILE: &str = "proven.json";
/// Says that [`VERDICT_FILE`] is withdrawn: written when the verdict itself
/// cannot be removed, and removed after the next green one is saved.
pub const REVOKED_FILE: &str = "proven.revoked";

/// names.go:106
pub const SHARING_PLIST: &str =
    "/Library/Preferences/SystemConfiguration/com.apple.InternetSharing.default.plist";
/// names.go:109
pub const VNC_FILE: &str = "vnc.url";

// names.go:114-117
pub const REQUEST_PROVE: &str = "prove";
pub const REQUEST_START: &str = "start";
pub const REQUEST_RESTART: &str = "restart";

/// names.go:122
pub fn is_request(name: &str) -> bool {
    matches!(name, REQUEST_PROVE | REQUEST_START | REQUEST_RESTART)
}

static OWNER_NAME: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z_][a-z0-9_.-]{0,31}$").unwrap());

/// names.go:129
pub fn valid_owner(name: &str) -> bool {
    OWNER_NAME.is_match(name) && name != "root"
}

/// names.go:87
pub fn tart_exe(dir: &Path) -> PathBuf {
    dir.join(TART_APP)
        .join("Contents")
        .join("MacOS")
        .join("tart")
}

/// Go's `Paths` (names.go:42-59).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Paths {
    pub root: PathBuf,
    pub bin: PathBuf,
    pub state: PathBuf,
    pub request: PathBuf,
    pub owner: PathBuf,
    pub plist: PathBuf,
    /// [`SHARING_PLIST`]: one file for every instance (softnet's DHCP lease
    /// time), a field only so tests point it at a temp folder.
    pub sharing_plist: PathBuf,
}

impl Paths {
    /// names.go:68 `PathsAt`.
    pub fn at(root: impl Into<PathBuf>, plist: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            bin: root.join("bin"),
            state: root.join("state"),
            request: root.join("request"),
            owner: root.join("owner"),
            root,
            plist: plist.into(),
            sharing_plist: PathBuf::from(SHARING_PLIST),
        }
    }
}

/// Every name one macOS Secure VM instance owns on the host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MacNames {
    pub instance: InstanceId,
    /// The guest's Tart name (`VMName`).
    pub vm: String,
    /// The root LaunchDaemon's label (`Label`).
    pub label: String,
    /// The pf anchor of the fence (`Anchor`). Every child of `com.apple`
    /// is evaluated by the stock pf.conf, so each instance gets its own.
    pub anchor: String,
    pub paths: Paths,
}

impl MacNames {
    /// The product names of `id`. Default: Go's `ProductPaths()` and
    /// constants. Another instance: `-<slug>` (`.<slug>` for the label) on
    /// every name, and its own root folder beside, never inside, the default
    /// one, so a default Remove (`os.RemoveAll(Root)`) never reaches it.
    pub fn product(id: &InstanceId) -> Self {
        let label = id.suffixed(LABEL, ".");
        let root = id.suffixed(ROOT_DIR, "-");
        let plist = format!("/Library/LaunchDaemons/{label}.plist");
        Self::at(id, root, plist)
    }

    /// The names of `id` with its files under `root`, for tests.
    pub fn at(id: &InstanceId, root: impl Into<PathBuf>, plist: impl Into<PathBuf>) -> Self {
        Self {
            instance: id.clone(),
            vm: id.suffixed(VM_NAME, "-"),
            label: id.suffixed(LABEL, "."),
            anchor: id.suffixed(ANCHOR, "-"),
            paths: Paths::at(root, plist),
        }
    }

    /// names.go:147 `VMDir`.
    pub fn vm_dir(&self, tart_home: &Path) -> PathBuf {
        tart_home.join("vms").join(&self.vm)
    }

    /// names.go:151 `PreparedFile`.
    pub fn prepared_file(&self, tart_home: &Path) -> PathBuf {
        self.vm_dir(tart_home).join("cashpilot-prepared")
    }

    /// The file that holds the guest screen's `vnc://` URL: the instance's
    /// VNC endpoint (start.go:352-366 writes it, the app opens it).
    pub fn vnc_endpoint(&self) -> PathBuf {
        self.paths.owner.join(VNC_FILE)
    }

    /// The daemon's ProgramArguments after the executable. The default is
    /// Go's `--macvm daemon` exactly (install.go:41-42).
    pub fn daemon_args(&self) -> Vec<String> {
        let mut a = vec!["--macvm".to_owned(), "daemon".to_owned()];
        if let Some(s) = self.instance.slug() {
            a.push("--instance".to_owned());
            a.push(s.to_owned());
        }
        a
    }
}

/// names.go:134 `TartHome`: TART_HOME made absolute, else `~/.tart`.
pub fn tart_home(home: &Path, env_tart_home: Option<&str>) -> PathBuf {
    match env_tart_home {
        Some(h) if !h.is_empty() => std::path::absolute(h).unwrap_or_else(|_| PathBuf::from(h)),
        _ => home.join(".tart"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn default_instance_is_go_names() {
        let n = MacNames::product(&InstanceId::DEFAULT);
        assert_eq!(n.vm, "CashPilot-VM");
        assert_eq!(n.label, "org.cashpilot.securevm");
        assert_eq!(n.anchor, "com.apple/cashpilot-vm");
        // Go ProductPaths(), names.go:65-77.
        assert_eq!(
            n.paths,
            Paths {
                root: "/Library/Application Support/CashPilot/SecureVM".into(),
                bin: "/Library/Application Support/CashPilot/SecureVM/bin".into(),
                state: "/Library/Application Support/CashPilot/SecureVM/state".into(),
                request: "/Library/Application Support/CashPilot/SecureVM/request".into(),
                owner: "/Library/Application Support/CashPilot/SecureVM/owner".into(),
                plist: "/Library/LaunchDaemons/org.cashpilot.securevm.plist".into(),
                sharing_plist: SHARING_PLIST.into(),
            }
        );
        assert_eq!(
            n.vnc_endpoint(),
            PathBuf::from("/Library/Application Support/CashPilot/SecureVM/owner/vnc.url")
        );
        assert_eq!(n.daemon_args(), ["--macvm", "daemon"]);
        assert_eq!(
            n.vm_dir(Path::new("/Users/u/.tart")),
            PathBuf::from("/Users/u/.tart/vms/CashPilot-VM")
        );
        assert_eq!(
            tart_exe(&n.paths.bin),
            PathBuf::from(
                "/Library/Application Support/CashPilot/SecureVM/bin/tart.app/Contents/MacOS/tart"
            )
        );
    }

    #[test]
    fn second_instance_is_disjoint() {
        let a = MacNames::product(&InstanceId::DEFAULT);
        let b = MacNames::product(&InstanceId::parse("second").unwrap());
        assert_eq!(b.vm, "CashPilot-VM-second");
        assert_eq!(b.label, "org.cashpilot.securevm.second");
        assert_eq!(b.anchor, "com.apple/cashpilot-vm-second");
        assert_eq!(
            b.paths.root,
            PathBuf::from("/Library/Application Support/CashPilot/SecureVM-second")
        );
        assert_eq!(
            b.paths.plist,
            PathBuf::from("/Library/LaunchDaemons/org.cashpilot.securevm.second.plist")
        );
        assert_eq!(
            b.daemon_args(),
            ["--macvm", "daemon", "--instance", "second"]
        );
        assert_ne!(a.vm, b.vm);
        assert_ne!(a.label, b.label);
        assert_ne!(a.anchor, b.anchor);
        assert_ne!(a.vnc_endpoint(), b.vnc_endpoint());
        // Neither root holds the other, so one Remove never deletes the other.
        assert!(!b.paths.root.starts_with(&a.paths.root));
        assert!(!a.paths.root.starts_with(&b.paths.root));
        // Both share the parent whose lock serialises Install and Remove.
        assert_eq!(a.paths.root.parent(), b.paths.root.parent());
        let home = Path::new("/Users/u/.tart");
        assert_ne!(a.vm_dir(home), b.vm_dir(home));
    }

    #[test]
    fn owner_names_and_requests() {
        assert!(valid_owner("alice"));
        assert!(valid_owner("_svc.x-1"));
        assert!(!valid_owner("root"));
        assert!(!valid_owner("Alice"));
        assert!(!valid_owner("1abc"));
        assert!(!valid_owner(&"a".repeat(33)));
        assert!(is_request("prove") && is_request("start") && is_request("restart"));
        assert!(!is_request("stop"));
    }
}
