//! Runtime install guides (R23, `GetRuntimeGuides`) and managed runtime roadmap
//! (R24, `ManagedRuntimePlan`).
//!
//! Ported from Go `internal/runtime/runtime.go:94-102, 2352-2459` and
//! `app.go:1762-1764, 2488-2490`.

use cashpilot_desktop_app::i18n;
use serde::{Deserialize, Serialize};

/// One container runtime installation guide (Go `runtime.InstallGuide`,
/// `internal/runtime/runtime.go:94-102`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallGuide {
    pub id: String,
    pub name: String,
    pub description: String,
    pub platforms: Vec<String>,
    pub url: String,
    /// `None` serializes as `null` in Go when a slice is nil (e.g. Docker Desktop
    /// guides have no `Commands`), while non-empty commands serialize as a JSON array.
    pub commands: Option<Vec<String>>,
    pub notes: Vec<String>,
}

impl InstallGuide {
    /// Whether this guide applies to `os_name` (Go `InstallGuide.Supports`,
    /// `internal/runtime/runtime.go:2417-2424`).
    pub fn supports(&self, os_name: &str) -> bool {
        self.platforms.iter().any(|p| p == os_name)
    }
}

/// Static managed runtime roadmap (Go `runtime.ManagedRuntimePlan`,
/// `internal/runtime/runtime.go:2437-2442`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedRuntimePlan {
    pub summary: String,
    pub phases: Vec<String>,
    pub risks: Vec<String>,
    pub providers: Vec<String>,
}

/// Current Go-style `GOOS` string for this target (`"darwin"`, `"windows"`, `"linux"`, ...).
pub fn current_goos() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

/// Return the install guides for the current OS (Go `runtime.InstallGuides`,
/// `internal/runtime/runtime.go:2352-2415`).
pub fn install_guides(locale: &str) -> Vec<InstallGuide> {
    install_guides_for_os(current_goos(), locale)
}

/// Return the install guides filtered for `os_name` (`"darwin"`, `"windows"`, `"linux"`),
/// matching Go `internal/runtime/runtime.go:2352-2435`.
pub fn install_guides_for_os(os_name: &str, locale: &str) -> Vec<InstallGuide> {
    let guides = vec![
        InstallGuide {
            id: "docker-desktop-macos".to_owned(),
            name: "Docker Desktop".to_owned(),
            description: i18n::t(
                locale,
                "go.runtime.guide.dockerDesktopMacos.description",
                &[],
            ),
            platforms: vec!["darwin".to_owned()],
            url: "https://www.docker.com/products/docker-desktop/".to_owned(),
            commands: None,
            notes: vec![
                i18n::t(locale, "go.runtime.guide.recommended", &[]),
                i18n::t(locale, "go.runtime.guide.dockerSubscription", &[]),
            ],
        },
        InstallGuide {
            id: "docker-desktop-windows".to_owned(),
            name: "Docker Desktop".to_owned(),
            description: i18n::t(
                locale,
                "go.runtime.guide.dockerDesktopWindows.description",
                &[],
            ),
            platforms: vec!["windows".to_owned()],
            url: "https://www.docker.com/products/docker-desktop/".to_owned(),
            commands: None,
            notes: vec![
                i18n::t(locale, "go.runtime.guide.recommended", &[]),
                i18n::t(locale, "go.runtime.guide.dockerDesktopWindows.wsl2", &[]),
                i18n::t(locale, "go.runtime.guide.dockerSubscription", &[]),
            ],
        },
        InstallGuide {
            id: "docker-engine".to_owned(),
            name: "Docker Engine".to_owned(),
            description: i18n::t(locale, "go.runtime.guide.dockerEngine.description", &[]),
            platforms: vec!["linux".to_owned()],
            url: "https://docs.docker.com/engine/install/".to_owned(),
            commands: linux_commands(os_name),
            notes: vec![
                i18n::t(locale, "go.runtime.guide.dockerEngine.group", &[]),
                i18n::t(locale, "go.runtime.guide.dockerEngine.restartSession", &[]),
            ],
        },
        InstallGuide {
            id: "colima".to_owned(),
            name: "Colima".to_owned(),
            description: i18n::t(locale, "go.runtime.guide.colima.description", &[]),
            platforms: vec!["darwin".to_owned()],
            url: "https://colima.run/".to_owned(),
            commands: Some(vec![
                "brew install colima docker".to_owned(),
                "colima start --runtime docker".to_owned(),
            ]),
            notes: vec![
                i18n::t(locale, "go.runtime.guide.colima.alternative", &[]),
                i18n::t(locale, "go.runtime.guide.colima.context", &[]),
            ],
        },
        InstallGuide {
            id: "lima".to_owned(),
            name: "Lima".to_owned(),
            description: i18n::t(locale, "go.runtime.guide.lima.description", &[]),
            platforms: vec!["darwin".to_owned()],
            url: "https://lima-vm.io/".to_owned(),
            commands: Some(vec![
                "brew install lima docker".to_owned(),
                "limactl start template://docker".to_owned(),
            ]),
            notes: vec![
                i18n::t(locale, "go.runtime.guide.lima.technical", &[]),
                i18n::t(locale, "go.runtime.guide.lima.steppingStone", &[]),
            ],
        },
        InstallGuide {
            id: "podman".to_owned(),
            name: "Podman".to_owned(),
            description: i18n::t(locale, "go.runtime.guide.podman.description", &[]),
            platforms: vec![
                "darwin".to_owned(),
                "windows".to_owned(),
                "linux".to_owned(),
            ],
            url: "https://podman.io/docs/installation".to_owned(),
            commands: Some(podman_commands(os_name)),
            notes: vec![
                i18n::t(locale, "go.runtime.guide.podman.compatibility", &[]),
                i18n::t(locale, "go.runtime.guide.podman.testing", &[]),
            ],
        },
    ];
    guides.into_iter().filter(|g| g.supports(os_name)).collect()
}

/// A machine is the Linux that Podman needs on macOS and Windows. On Linux it runs by
/// itself, and the app looks for the socket of the user's own Podman.
fn podman_commands(os_name: &str) -> Vec<String> {
    if os_name != "linux" {
        return vec!["podman machine init --now".to_owned()];
    }
    vec![
        "# Ubuntu, Debian\nsudo apt-get update &&\nsudo apt-get install podman".to_owned(),
        "# Fedora\nsudo dnf install podman".to_owned(),
        "# Arch\nsudo pacman -S podman".to_owned(),
        "# After the installation\nsystemctl --user enable --now podman.socket".to_owned(),
    ]
}

/// Each entry is one box that a person copies whole, so its label is a comment. Ubuntu,
/// Debian and Fedora have no `docker-ce` of their own: Docker's source comes first, as
/// <https://docs.docker.com/engine/install/> says.
fn linux_commands(os_name: &str) -> Option<Vec<String>> {
    if os_name != "linux" {
        return None;
    }
    const PACKAGES: &str =
        "docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin";
    let apt = |label: &str, distro: &str, codename: &str| {
        [
            format!("# {label}\nsudo apt-get update"),
            "sudo apt-get install -y ca-certificates curl".to_owned(),
            "sudo install -m 0755 -d /etc/apt/keyrings".to_owned(),
            format!("sudo curl -fsSL https://download.docker.com/linux/{distro}/gpg -o /etc/apt/keyrings/docker.asc"),
            "sudo chmod a+r /etc/apt/keyrings/docker.asc".to_owned(),
            format!(
                "echo \"deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/{distro} $(. /etc/os-release && echo \"{codename}\") stable\" | sudo tee /etc/apt/sources.list.d/docker.list"
            ),
            "sudo apt-get update".to_owned(),
            format!("sudo apt-get install {PACKAGES}"),
        ]
        .join(" &&\n")
    };
    Some(vec![
        apt("Ubuntu", "ubuntu", "${UBUNTU_CODENAME:-$VERSION_CODENAME}"),
        apt("Debian", "debian", "$VERSION_CODENAME"),
        [
            "# Fedora\nsudo dnf config-manager addrepo --from-repofile https://download.docker.com/linux/fedora/docker-ce.repo",
            &format!("sudo dnf install {PACKAGES}"),
            "sudo systemctl enable --now docker",
        ]
        .join(" &&\n"),
        "# Arch\nsudo pacman -S docker docker-compose &&\nsudo systemctl enable --now docker"
            .to_owned(),
        "# After the installation\nsudo usermod -aG docker $USER".to_owned(),
    ])
}

/// Static managed runtime roadmap text (Go `runtime.ManagedRuntimeRoadmap`,
/// `internal/runtime/runtime.go:2444-2459`).
pub fn managed_runtime_roadmap() -> ManagedRuntimePlan {
    ManagedRuntimePlan {
        summary: "CashPilot Club will first support existing Docker-compatible runtimes, then add a managed VM appliance so untrusted passive-income containers can run away from the host OS.".to_owned(),
        providers: vec![
            "cashpilot-vm-docker".to_owned(),
            "cashpilot-vm-containerd".to_owned(),
            "rootless-linux".to_owned(),
        ],
        phases: vec![
            "macOS: Lima-style VM using Apple Virtualization where available.".to_owned(),
            "Windows: WSL2 distro appliance with a private Docker-compatible daemon.".to_owned(),
            "Linux: rootless runtime first, rootful opt-in for services that need host networking or capabilities.".to_owned(),
        ],
        risks: vec![
            "VM lifecycle, networking, disk growth, image updates, and support bundles become product responsibilities.".to_owned(),
            "Privileged containers may still require explicit compatibility warnings.".to_owned(),
            "Bundling Docker Desktop itself remains out of scope; the managed runtime uses open building blocks.".to_owned(),
        ],
    }
}
