//! What this build does not fill yet: one table, read by the state answer
//! (`AppState::not_ready`), by the screens through it, and by the release gate.
//!
//! An empty list or a zero in the state answer is a claim ("no services", "$0.00").
//! A name in this table takes that claim back: the screens show "not available yet".
//! `apps/desktop/NOT-READY.md` lists the same names, and a test compares the two.

use crate::app::Engines;

/// The engines that can be a stand-in in the product. The keychain is always real.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Runtime,
    LanFence,
    Registrar,
    Firewall,
    Pairing,
    Catalog,
    Scheduler,
    Upstream,
}

impl Engine {
    pub const ALL: [Engine; 8] = [
        Engine::Runtime,
        Engine::LanFence,
        Engine::Registrar,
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
            Engine::Registrar => engines.registrar.stand_in(),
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
const ACTIONS: &str = "service actions";
const DEPLOY: &str = "deploy from the window";
const DATA: &str = "dashboard data";
const CREDENTIALS: &str = "credential commands";
const COLLECTORS: &str = "live collectors";
const LOOPS: &str = "usage and proxy loops";
const FLEET: &str = "fleet API";

use Code::{Missing, Written};
use Engine::{Catalog, Firewall, LanFence, Pairing, Registrar, Runtime, Scheduler, Upstream};
use Place::{Field, NotSent, Work};

/// The table. Every name is here once.
#[rustfmt::skip]
pub const NOT_READY: &[NotReady] = &[
    // Fields that are always empty.
    entry("collectorFields", Field, Missing, &[Catalog], "always empty", CREDENTIALS),
    entry("credentialChecks", Field, Missing, &[Catalog], "always empty", CREDENTIALS),
    entry("scaling", Field, Missing, &[Runtime, Catalog], "always empty", DATA),
    entry("copies", Field, Missing, &[Runtime], "always empty", DATA),
    entry("drift", Field, Missing, &[Runtime, Catalog], "always empty", DATA),
    entry("health", Field, Missing, &[Runtime], "always empty", DATA),
    entry("producerStates", Field, Missing, &[Runtime], "always empty; `looping` is not sent", DATA),
    entry("addedDevices", Field, Missing, &[], "always empty", COLLECTORS),
    entry("stateBackups", Field, Missing, &[Runtime], "always empty", "service data backup"),
    entry("stalls", Field, Missing, &[Runtime], "always empty", LOOPS),
    entry("stallsServer", Field, Missing, &[], "always empty", LOOPS),
    entry("fleet", Field, Missing, &[Upstream], "always null", FLEET),
    entry("pairing", Field, Missing, &[Pairing, Upstream], "always null", FLEET),
    entry("serverCommands", Field, Missing, &[Firewall], "always null", "worker API"),
    entry("workerTargets", Field, Missing, &[], "always empty", FLEET),
    // Fields that are filled in part.
    partly(entry("summary", Field, Missing, &[], "every number is zero and none was computed; `accounts` and `fiatCurrencies` are not sent", DATA),
        &["displayCurrency"]),
    partly(entry("route", Field, Missing, &[Runtime], "no proxy is read, and no data limit of a proxy is enforced; `proxied` is not sent", LOOPS),
        &["proxiedOnly"]),
    partly(entry("reminders", Field, Missing, &[], "nothing computes the reminders in the window", DATA),
        &["joined", "serverUrl"]),
    partly(entry("notifications", Field, Missing, &[Runtime, Catalog],
        "only the alerts whose source is real are in the list", DATA),
        &["*"]),
    // Fields that the screens read and Rust does not send.
    entry("balanceReaders", NotSent, Missing, &[Catalog], "not sent", COLLECTORS),
    // Work that this build does not do.
    entry("serviceActions", Work, Missing, &[Runtime], "no service can be started, stopped or looked at from here", ACTIONS),
    entry("imageUpdates", Work, Missing, &[Runtime], "no new build of an image is looked for", ACTIONS),
    entry("deploy", Work, Missing, &[Runtime], "no service can be deployed", DEPLOY),
    entry("wallet", Work, Missing, &[Runtime], "the wallet of a service cannot be made or shown", DEPLOY),
    entry("customServices", Work, Missing, &[], "no service of your own can be added", DEPLOY),
    entry("composeExport", Work, Missing, &[], "no Compose file can be saved", DEPLOY),
    entry("sessionConsent", Work, Missing, &[], "the risk notice of an app that you run yourself cannot be accepted", CREDENTIALS),
    entry("payouts", Work, Missing, &[], "no payout can be recorded or saved to a file", DATA),
    entry("importers", Work, Missing, &[], "nothing can be imported", "import and export"),
    entry("stateRestore", Work, Missing, &[Runtime], "no backup of a service can be put back", "service data backup"),
    entry("usage", Work, Missing, &[Runtime], "no processor, memory or traffic is measured", LOOPS),
    entry("activity", Work, Missing, &[Runtime], "nothing records what a service talks to", LOOPS),
    entry("secureVm", Work, Missing, &[], "the Secure VM cannot be installed, used or removed", "Secure VM"),
    entry("collection", Work, Missing, &[Scheduler], "no balance is collected, and the saved interval has no effect", COLLECTORS),
    entry("removal", Work, Missing, &[Runtime], "no service can be removed, so the notice of a discontinued service has no Remove button", ACTIONS),
    entry("backgroundHelper", Work, Missing, &[Registrar], "it starts and does no work, also where it replaced a working one of an earlier version", "helper shell"),
    entry("helperUpdate", Work, Missing, &[], "after an update a running 4.x helper stays until the next sign-in; only the Windows setup program restarts it", "helper shell"),
];

/// What the state answer of an app names that was put together without the real parts of
/// `desktop-start`, as in a test. The app that is shipped has them all, and a test there says so.
#[rustfmt::skip]
pub const STAND_INS: &[NotReady] = &[
    entry("runtime", Field, Written, &[Runtime], "the Docker engine is a stand-in", START),
    entry("isolation", Field, Written, &[LanFence], "the LAN fence is a stand-in", START),
    entry("outdatedServices", Field, Written, &[Catalog], "compared with an empty catalog", START),
    entry("retryingDevices", Field, Written, &[Catalog], "looked up in an empty catalog", START),
];

/// The calls of the screens that no command answers, each with the one entry that waits for it.
/// The table loses that entry only when they work.
#[rustfmt::skip]
pub const COMMANDS: &[(&str, &[&str])] = &[
    ("serviceActions", &["start_service", "stop_service", "stop_service_copy", "start_service_copy", "get_logs", "get_copy_logs", "container_cli", "refresh_deployments", "enable_isolation"]),
    ("imageUpdates", &["get_image_updates", "save_image_updates", "run_image_updates"]),
    ("deploy", &["preflight_service", "deploy_service", "deploy_service_leaving_route", "deploy_service_with_admin_approval", "deploy_admin_step"]),
    ("wallet", &["deploy_service_wallet", "reveal_wallet_seed"]),
    ("customServices", &["list_custom_services", "save_custom_service", "delete_custom_service"]),
    ("composeExport", &["export_compose"]),
    ("sessionConsent", &["accept_session_risk", "revoke_session_risk"]),
    ("payouts", &["list_payouts", "record_payout", "remove_payout", "export_income_csv"]),
    ("importers", &["preview_import", "apply_import"]),
    ("stateRestore", &["choose_restore_file", "restore_state_backup", "unfinished_restores", "discard_partial_restore"]),
    ("usage", &["get_usage"]),
    ("activity", &["get_activity", "get_activity_detail", "set_activity_enabled", "delete_activity_data", "refresh_activity_networks"]),
    ("secureVm", &["secure_vm_status", "secure_vm_install", "secure_vm_pick_iso", "secure_vm_set_media", "secure_vm_verify", "secure_vm_undo", "secure_vm_place", "secure_vm_undo_plan", "secure_vm_open_screen", "secure_vm_start", "secure_vm_stop", "secure_vm_remove_host_copies"]),
    ("backgroundHelper", &["install_background_helper"]),
    ("collection", &["collect_service"]),
    ("collectorFields", &["save_credentials", "get_credentials"]),
    ("credentialChecks", &["test_service_credentials"]),
    ("drift", &["ignore_drift"]),
    ("fleet", &["get_fleet_state", "add_fleet_device", "remove_fleet_device"]),
    ("pairing", &["get_mode_state", "start_as_lead", "switch_to_lead", "join_cash_pilot"]),
    ("reminders", &["reminder_action"]),
    ("removal", &["plan_service_removal", "remove_service_report"]),
    ("route", &["get_proxies_state", "save_proxy", "delete_proxy", "check_proxy_list", "add_proxy_list", "test_proxy", "deploy_proxied_copy", "stop_proxied_copy", "start_proxied_copy", "remove_proxied_copy", "reset_proxy_usage", "deploy_service_routed"]),
    ("serverCommands", &["set_server_commands", "allow_server_commands_through_firewall", "retry_server_commands_firewall_removal"]),
    ("stateBackups", &["confirm_state_backup", "undo_state_backup", "export_state_backup"]),
    ("summary", &["get_earnings_summary"]),
    ("workerTargets", &["deploy_to_worker", "command_worker_copy"]),
];

/// The names that may stay in the table when the app is released. An entry needs a
/// written reason and a decision of the owner, and the same line in `NOT-READY.md`.
pub const ACCEPTED: &[(&str, &str)] = &[];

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
