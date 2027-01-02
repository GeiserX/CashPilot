use crate::{BrowserSpec, drift};
use cashpilot_desktop_instances::{CheckId, CheckOutcome, SecurityCheck, SecurityScorecard};
use serde_json::Value;

/// What the worker knows and an inspect does not say. `None` means it was not checked, or too
/// long ago.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Observed {
    /// The LAN fence's own probe passed, or the tunnel's exit was read through the tunnel.
    pub network_proven: Option<bool>,
    /// Docker calls go through the socket proxy with the policy this worker expects.
    pub socket_proxy: Option<bool>,
    /// The policy file read back from the container is the one the worker wrote.
    pub policy_matches: Option<bool>,
}

/// The scorecard of a running browser, and `None` for one that does not run.
pub fn scorecard(
    inspect: &Value,
    spec: &BrowserSpec,
    observed: Observed,
    now: i64,
) -> Option<SecurityScorecard> {
    if inspect["State"]["Running"].as_bool() != Some(true) {
        return None;
    }
    use CheckOutcome::{Degraded, Pass, Unfenced, Unverified};
    let mut checks = Vec::new();
    let mut add = |id, outcome, detail: String| {
        checks.push(SecurityCheck {
            id,
            outcome,
            detail,
        });
    };

    let changed = drift(inspect, spec).ok();
    let is_network = |field: &str| matches!(field, "NetworkMode" | "Networks" | "Dns");
    let network_changed = changed
        .as_ref()
        .is_none_or(|all| all.iter().any(|d| is_network(d.field)));
    match (network_changed, observed.network_proven) {
        (true, _) => add(
            CheckId::Network,
            Unfenced,
            "The container is not on the network the worker gave it.".into(),
        ),
        (false, Some(false)) => add(
            CheckId::Network,
            Unfenced,
            "The network check failed.".into(),
        ),
        (false, Some(true)) => add(CheckId::Network, Pass, "The network check passed.".into()),
        // The scorecard writes the text of a network that was not checked.
        (false, None) => {}
    }

    if let Some(changed) = &changed {
        let other: Vec<_> = changed.iter().filter(|d| !is_network(d.field)).collect();
        let outcome = if other.iter().any(|d| d.breaks_fence) {
            Unfenced
        } else if other.is_empty() {
            Pass
        } else {
            Degraded
        };
        let detail = if other.is_empty() {
            "The container has every limit it was created with.".into()
        } else {
            let fields: Vec<_> = other.iter().map(|d| d.field).collect();
            format!("Changed since it was created: {}.", fields.join(", "))
        };
        add(CheckId::Container, outcome, detail);
    }

    if let Some(health) = Health::read(inspect) {
        let (outcome, detail) = if health.unsandboxed > 0 {
            (
                Unfenced,
                format!(
                    "{} Chrome processes run outside the sandbox.",
                    health.unsandboxed
                ),
            )
        } else if health.renderers == 0 {
            (Unverified, "No page process was running to check.".into())
        } else {
            (
                Pass,
                format!("{} page processes, all sandboxed.", health.renderers),
            )
        };
        add(CheckId::Sandbox, outcome, detail);
        if health.debugging > 0 {
            add(
                CheckId::RemoteControl,
                Unfenced,
                "Chrome runs with remote control on.".into(),
            );
        } else if health.listeners > 0 {
            add(
                CheckId::RemoteControl,
                Degraded,
                format!(
                    "{} network ports are open inside the browser's container.",
                    health.listeners
                ),
            );
        } else if health.browser > 0 {
            add(
                CheckId::RemoteControl,
                Pass,
                "Chrome runs with remote control off.".into(),
            );
        }
    }

    for (id, seen, yes, no) in [
        (
            CheckId::Policy,
            observed.policy_matches,
            "The extension list is the one the worker wrote.",
            "The extension list is not the one the worker wrote.",
        ),
        (
            CheckId::SocketProxy,
            observed.socket_proxy,
            "Docker calls go through the socket proxy.",
            "The worker does not reach Docker through the expected socket proxy.",
        ),
    ] {
        if let Some(ok) = seen {
            add(
                id,
                if ok { Pass } else { Degraded },
                if ok { yes } else { no }.into(),
            );
        }
    }
    Some(SecurityScorecard::new(checks, now))
}

/// The line `cashpilot-browser-check` prints.
#[derive(Debug, PartialEq, Eq)]
struct Health {
    browser: u32,
    renderers: u32,
    unsandboxed: u32,
    debugging: u32,
    /// Ports that the browser's user opened. None is expected.
    listeners: u32,
}

impl Health {
    /// `None` when the newest check did not finish, or is from before the last start.
    fn read(inspect: &Value) -> Option<Self> {
        let health = &inspect["State"]["Health"];
        // After a start Docker keeps the old results and says "starting".
        if !matches!(health["Status"].as_str(), Some("healthy" | "unhealthy")) {
            return None;
        }
        let output = health["Log"].as_array()?.last()?["Output"].as_str()?;
        let mut words = output.trim().split(' ');
        if words.next() != Some("cashpilot-browser") {
            return None;
        }
        let mut number = |name: &str| -> Option<u32> {
            words
                .next()?
                .strip_prefix(name)?
                .strip_prefix('=')?
                .parse()
                .ok()
        };
        number("display")?;
        let read = Self {
            browser: number("browser")?,
            renderers: number("renderers")?,
            unsandboxed: number("unsandboxed")?,
            debugging: number("debugging")?,
            listeners: number("listeners")?,
        };
        words.next().is_none().then_some(read)
    }
}
