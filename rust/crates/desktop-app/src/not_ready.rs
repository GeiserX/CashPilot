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
const DATA: &str = "dashboard data";
const CATALOG: &str = "catalog record";
const COLLECTORS: &str = "live collectors";
const LOOPS: &str = "usage and proxy loops";
const FLEET: &str = "fleet API";
const IN_USE: &str = "in-use list";

use Code::{Missing, Written};
use Engine::{Catalog, Firewall, LanFence, Pairing, Registrar, Runtime, Scheduler, Upstream};
use Place::{Field, NotSent, Work};

/// The table. Every name is here once.
#[rustfmt::skip]
pub const NOT_READY: &[NotReady] = &[
    // A stand-in answers, and the code that passes a real answer on exists.
    entry("runtime", Field, Written, &[Runtime], "the Docker engine is a stand-in", START),
    entry("isolation", Field, Written, &[LanFence], "the LAN fence is a stand-in", START),
    entry("outdatedServices", Field, Written, &[Catalog], "compared with an empty catalog", START),
    entry("retryingDevices", Field, Written, &[Catalog], "looked up in an empty catalog", START),
    // Fields that are always empty.
    entry("services", Field, Missing, &[Catalog], "always empty", CATALOG),
    entry("collectorFields", Field, Missing, &[Catalog], "always empty", CATALOG),
    entry("credentialChecks", Field, Missing, &[Catalog], "always empty", CATALOG),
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
    partly(entry("route", Field, Missing, &[Runtime], "no proxy is read; `proxied` is not sent", LOOPS),
        &["proxiedOnly"]),
    partly(entry("reminders", Field, Missing, &[], "nothing computes the reminders in the window", DATA),
        &["joined", "serverUrl"]),
    partly(entry("notifications", Field, Missing, &[Runtime, Catalog],
        "only the alerts whose source is real are in the list", DATA),
        &["*"]),
    // Fields that the screens read and Rust does not send.
    entry("balanceReaders", NotSent, Missing, &[Catalog], "not sent", COLLECTORS),
    entry("inUse", NotSent, Missing, &[Runtime], "not sent", IN_USE),
    entry("inUseUnknown", NotSent, Missing, &[Runtime], "not sent", IN_USE),
    entry("inUseAllUnknown", NotSent, Missing, &[Runtime], "not sent", IN_USE),
    // Work that this build does not do.
    entry("collection", Work, Missing, &[Scheduler], "no balance is collected, and the saved interval has no effect", COLLECTORS),
    entry("holdDirect", Work, Missing, &[Runtime], "a proxy-only setting, saved or from CASHPILOT_PROXIED_ONLY, does not reach Docker yet, so a service that runs already keeps this computer's own IP", START),
    entry("backgroundHelper", Work, Missing, &[Registrar], "it starts and does no work, also where it replaced a working one of an earlier version; it holds no lock on its data folder", "helper shell"),
    entry("helperUpdate", Work, Missing, &[], "after an update a running 4.x helper stays until the next sign-in; only the Windows setup program restarts it", "helper shell"),
];

/// The names that may stay in the table when the app is released. An entry needs a
/// written reason and a decision of the owner, and the same line in `NOT-READY.md`.
pub const ACCEPTED: &[(&str, &str)] = &[];

/// Names that never go on the list of accepted ones.
pub const NEVER_ACCEPTED: &[&str] = &["backgroundHelper", "helperUpdate", "holdDirect"];

impl NotReady {
    /// Whether the entry holds for an app with these engines.
    pub fn holds(&self, engines: &Engines) -> bool {
        self.code == Code::Missing || self.engines.iter().any(|e| e.is_stand_in(engines))
    }
}

/// The names the state answer sends as `notReady`.
pub fn not_ready(engines: &Engines) -> Vec<String> {
    let open = NOT_READY.iter().filter(|e| e.holds(engines));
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
