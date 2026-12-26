//! What this build does not fill yet: one table, read by the state answer
//! (`AppState::not_ready`), by the screens through it, and by the release gate.
//!
//! An empty list or a zero in the state answer is a claim ("no services", "$0.00").
//! A name in this table takes that claim back: the screens show "not available yet".
//! `apps/desktop/NOT-READY.md` lists the same names, and a test compares the two.

use crate::app::Engines;

/// The engines that can be a stand-in in the product. The keychain is always real, and no part
/// of the app asks the registrar: the background helper has a manager of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Runtime,
    LanFence,
    Firewall,
    Pairing,
    Catalog,
    Scheduler,
    Upstream,
}

impl Engine {
    pub const ALL: [Engine; 7] = [
        Engine::Runtime,
        Engine::LanFence,
        Engine::Firewall,
        Engine::Pairing,
        Engine::Catalog,
        Engine::Scheduler,
        Engine::Upstream,
    ];

    /// Whether `engines` holds a stand-in in this place.
    pub fn is_stand_in(self, engines: &Engines) -> bool {
        match self {
            Engine::Runtime => engines.runtime.stand_in(),
            Engine::LanFence => engines.lan_fence.stand_in(),
            Engine::Firewall => engines.firewall.stand_in(),
            Engine::Pairing => engines.pairing.stand_in(),
            Engine::Catalog => engines.catalog.stand_in(),
            Engine::Scheduler => engines.scheduler.stand_in(),
            Engine::Upstream => engines.upstream.stand_in(),
        }
    }
}

/// Where a name of the table stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A field of `AppState`.
    Field,
    /// A field that the screens read and that `AppState` does not have.
    NotSent,
    /// Not a field: something the app does, or a screen offers.
    Work,
}

/// Whether the code that fills the entry exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// It exists: the entry ends by itself when its engines are real.
    Written,
    /// It does not: a real engine alone does not end the entry.
    Missing,
}

/// One part that this build does not fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotReady {
    pub name: &'static str,
    pub place: Place,
    pub code: Code,
    /// The stand-ins it depends on.
    pub engines: &'static [Engine],
    /// What is wrong today, for a reader of the table.
    pub why: &'static str,
    /// The part of the work that fills it.
    pub later: &'static str,
    /// The parts of a field that are filled all the same. The screens may use these.
    /// `*` stands for a list whose items are real, and which can lack some.
    pub filled: &'static [&'static str],
}

const fn entry(
    name: &'static str,
    place: Place,
    code: Code,
    engines: &'static [Engine],
    why: &'static str,
    later: &'static str,
) -> NotReady {
    NotReady {
        name,
        place,
        code,
        engines,
        why,
        later,
        filled: &[],
    }
}

const fn partly(entry: NotReady, filled: &'static [&'static str]) -> NotReady {
    NotReady { filled, ..entry }
}

const START: &str = "shared start";
const DATA: &str = "dashboard data";
const LOOPS: &str = "usage and proxy loops";

use Code::{Missing, Written};
use Engine::{Catalog, Firewall, LanFence, Pairing, Runtime, Scheduler, Upstream};
use Place::{Field, Work};

/// The table. Every name is here once.
#[rustfmt::skip]
pub const NOT_READY: &[NotReady] = &[
    // Fields that are always empty.
    entry("stateBackups", Field, Missing, &[Runtime], "always empty", "service data backup"),
    entry("stalls", Field, Missing, &[Runtime], "always empty", LOOPS),
    entry("serverCommands", Field, Missing, &[Firewall], "always null", "worker API"),
    // Fields that are filled in part.
    partly(entry("route", Field, Missing, &[Runtime], "no proxy is read, and no data limit of a proxy is enforced; `proxied` is not sent", LOOPS),
        &["proxiedOnly"]),
    partly(entry("notifications", Field, Missing, &[Runtime, Catalog],
        "only the alert for a service that stopped sending is missing", DATA),
        &["*"]),
    // Work that this build does not do.
    entry("history", Work, Missing, &[], "the earnings from before a join are not copied to the server", "history of a joined computer, required before 4.0.0"),
    entry("stateRestore", Work, Missing, &[Runtime], "no backup of a service can be put back", "service data backup"),
    entry("usage", Work, Missing, &[Runtime], "no processor, memory or traffic is measured", LOOPS),
    entry("activity", Work, Missing, &[Runtime], "nothing records what a service talks to", LOOPS),
    entry("nativeServices", Work, Missing, &[], "no service can run without Docker, and one of an earlier version cannot be looked after", "services without Docker"),
    entry("secureVm", Work, Missing, &[], "the Secure VM cannot be installed, used or removed", "Secure VM"),
];

/// What the state answer of an app names that was put together without the real parts of
/// `desktop-start`, as in a test. The app that is shipped has them all, and a test there says so.
#[rustfmt::skip]
pub const STAND_INS: &[NotReady] = &[
    entry("runtime", Field, Written, &[Runtime], "the Docker engine is a stand-in", START),
    entry("isolation", Field, Written, &[LanFence], "the LAN fence is a stand-in", START),
    entry("outdatedServices", Field, Written, &[Catalog], "compared with an empty catalog", START),
    entry("retryingDevices", Field, Written, &[Catalog], "looked up in an empty catalog", START),
    entry("collection", Work, Written, &[Scheduler], "nothing reads the balances", START),
    entry("joining", Work, Written, &[Pairing, Upstream], "no server can be joined, and nothing is reported to one", START),
];

/// The calls of the screens that no command answers, each with the one entry that waits for it.
/// The table loses that entry only when they work.
#[rustfmt::skip]
pub const COMMANDS: &[(&str, &[&str])] = &[
    ("stateRestore", &["choose_restore_file", "restore_state_backup", "unfinished_restores", "discard_partial_restore"]),
    ("usage", &["get_usage"]),
    ("activity", &["get_activity", "get_activity_detail", "set_activity_enabled", "delete_activity_data", "refresh_activity_networks"]),
    ("secureVm", &["secure_vm_status", "secure_vm_install", "secure_vm_pick_iso", "secure_vm_set_media", "secure_vm_verify", "secure_vm_undo", "secure_vm_place", "secure_vm_undo_plan", "secure_vm_open_screen", "secure_vm_start", "secure_vm_stop", "secure_vm_remove_host_copies"]),
    ("route", &["get_proxies_state", "save_proxy", "delete_proxy", "check_proxy_list", "add_proxy_list", "test_proxy", "deploy_proxied_copy", "stop_proxied_copy", "start_proxied_copy", "remove_proxied_copy", "reset_proxy_usage", "deploy_service_routed"]),
    ("serverCommands", &["set_server_commands", "allow_server_commands_through_firewall", "retry_server_commands_firewall_removal"]),
    ("stateBackups", &["confirm_state_backup", "undo_state_backup", "export_state_backup"]),
];

/// The names that may stay in the table when the app is released. An entry needs a
/// written reason and a decision of the owner, and the same line in `NOT-READY.md`.
/// `secureVm`, `serverCommands` and `route` hold only while the setup and the start keep an earlier
/// version that uses them (`handover::guard`, `StopUnlessMayReplace` in `project.nsi`).
pub const ACCEPTED: &[(&str, &str)] = &[
    (
        "secureVm",
        "An earlier version with the Secure VM is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard.",
    ),
    (
        "serverCommands",
        "An earlier version that takes commands from its server is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard.",
    ),
    (
        "route",
        "An earlier version with a copy that uses a proxy is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard.",
    ),
    (
        "stateBackups",
        "No new backup of the data of a service is made. An earlier version with such a backup on record is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard.",
    ),
    (
        "stateRestore",
        "The backups of an earlier version stay on the disk, untouched. An earlier version with a restore that did not finish is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard.",
    ),
    (
        "usage",
        "The screens say that usage is not available yet, and every service earns without it. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade notice.",
    ),
    (
        "activity",
        "The screens say that this is not available yet, and every service earns without it. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade notice.",
    ),
    (
        "stalls",
        "No alert comes for a service that runs and does nothing. The upgrade page says so. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade notice.",
    ),
];

/// Names that never go on the list of accepted ones.
pub const NEVER_ACCEPTED: &[&str] = &["backgroundHelper", "helperUpdate"];

impl NotReady {
    /// Whether the entry holds for an app with these engines.
    pub fn holds(&self, engines: &Engines) -> bool {
        self.code == Code::Missing || self.engines.iter().any(|e| e.is_stand_in(engines))
    }
}

/// The names the state answer sends as `notReady`.
pub fn not_ready(engines: &Engines) -> Vec<String> {
    let all = STAND_INS.iter().chain(NOT_READY);
    let open = all.filter(|e| e.holds(engines));
    open.map(|e| e.name.to_owned()).collect()
}

/// The names of `table` that keep a release back: every one that is not accepted.
pub fn blocks_release<'a>(table: &[NotReady], accepted: &[(&str, &str)]) -> Vec<&'a str> {
    let accepted = |name: &str| {
        !NEVER_ACCEPTED.contains(&name)
            && accepted
                .iter()
                .any(|(n, why)| *n == name && !why.trim().is_empty())
    };
    let open = table.iter().filter(|e| !accepted(e.name));
    open.map(|e| e.name).collect()
}
