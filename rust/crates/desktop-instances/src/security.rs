use serde::{Deserialize, Serialize};

/// The shield on a running browser's card. A stopped browser has none.
///
/// From the best to the worst, except that the last one is where serde needs its fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityPosture {
    /// Every check ran and passed.
    ProvenSafe,
    /// The way out was checked and holds. Another check has not run yet or is too old.
    FencedUnverified,
    /// The browser is still fenced, and one layer behind the fence is missing.
    Degraded,
    /// The fence, the tunnel or Chrome's sandbox does not hold.
    Unfenced,
    /// The way out has not been checked, so nothing here may say "fenced". Also the answer for
    /// a later worker's word.
    #[serde(other)]
    Unverified,
}

impl SecurityPosture {
    fn rank(self) -> u8 {
        match self {
            Self::ProvenSafe => 0,
            Self::FencedUnverified => 1,
            Self::Degraded => 2,
            Self::Unverified => 3,
            Self::Unfenced => 4,
        }
    }
}

/// Every check there is. The page has a text for each, so a new one is a compile error there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckId {
    /// The way out: the proven LAN fence, or the tunnel's network.
    Network,
    /// Every page process has its own process list and its own system call filter.
    Sandbox,
    /// The container still has every limit it was created with.
    Container,
    /// Chrome's remote control is off.
    RemoteControl,
    /// The list of extensions in the container is the one the worker wrote.
    Policy,
    /// Docker calls go through the socket proxy.
    SocketProxy,
    /// A check of a later worker. This version cannot say what it is about.
    #[serde(other)]
    Unknown,
}

impl CheckId {
    /// The checks that a browser must pass.
    pub const ALL: [Self; 6] = [
        Self::Network,
        Self::Sandbox,
        Self::Container,
        Self::RemoteControl,
        Self::Policy,
        Self::SocketProxy,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Pass,
    Degraded,
    Unfenced,
    /// Not checked. Also the answer for a later worker's word.
    #[serde(other)]
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityCheck {
    pub id: CheckId,
    pub outcome: CheckOutcome,
    /// What was seen, in English, for "Copy proof". Written by the worker from fixed texts and
    /// numbers: never text that came out of the container.
    pub detail: String,
}

/// Reading one works the posture out again, and keeps the worse of the two. So an answer cannot
/// say "proven safe" over checks that are missing or that this version does not know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Received")]
pub struct SecurityScorecard {
    pub posture: SecurityPosture,
    /// Every [`CheckId`] is here at least once.
    pub checks: Vec<SecurityCheck>,
    /// When the checks ran, in Unix seconds.
    pub checked_at: i64,
}

#[derive(Deserialize)]
struct Received {
    posture: SecurityPosture,
    checks: Vec<SecurityCheck>,
    checked_at: i64,
}

impl From<Received> for SecurityScorecard {
    fn from(received: Received) -> Self {
        let mut card = Self::new(received.checks, received.checked_at);
        if received.posture.rank() > card.posture.rank() {
            card.posture = received.posture;
        }
        card
    }
}

impl SecurityScorecard {
    /// The worst check decides. A check that is not in the list is added as unverified, so
    /// forgetting one can never make a browser look safer.
    pub fn new(mut checks: Vec<SecurityCheck>, checked_at: i64) -> Self {
        for id in CheckId::ALL {
            if !checks.iter().any(|check| check.id == id) {
                checks.push(SecurityCheck {
                    id,
                    outcome: CheckOutcome::Unverified,
                    detail: match id {
                        CheckId::Network => {
                            "The way out was not checked, so this browser is not known to be fenced."
                        }
                        _ => "Not checked.",
                    }
                    .to_owned(),
                });
            }
        }
        let has = |outcome| checks.iter().any(|check| check.outcome == outcome);
        // Nobody here can say what passed.
        let knows_not_all = checks.iter().any(|check| check.id == CheckId::Unknown);
        let network_holds = checks
            .iter()
            .filter(|check| check.id == CheckId::Network)
            .all(|check| check.outcome == CheckOutcome::Pass);
        let posture = if has(CheckOutcome::Unfenced) {
            SecurityPosture::Unfenced
        } else if !network_holds {
            SecurityPosture::Unverified
        } else if has(CheckOutcome::Degraded) {
            SecurityPosture::Degraded
        } else if has(CheckOutcome::Unverified) || knows_not_all {
            SecurityPosture::FencedUnverified
        } else {
            SecurityPosture::ProvenSafe
        };
        Self {
            posture,
            checks,
            checked_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_pass() -> Vec<SecurityCheck> {
        CheckId::ALL
            .into_iter()
            .map(|id| SecurityCheck {
                id,
                outcome: CheckOutcome::Pass,
                detail: String::new(),
            })
            .collect()
    }

    #[test]
    fn removing_any_check_takes_proven_safe_away() {
        assert_eq!(
            SecurityScorecard::new(all_pass(), 1).posture,
            SecurityPosture::ProvenSafe
        );
        for id in CheckId::ALL {
            let mut checks = all_pass();
            checks.retain(|check| check.id != id);
            let card = SecurityScorecard::new(checks, 1);
            let expected = if id == CheckId::Network {
                SecurityPosture::Unverified
            } else {
                SecurityPosture::FencedUnverified
            };
            assert_eq!(card.posture, expected, "without {id:?}");
            assert_eq!(card.checks.len(), CheckId::ALL.len());
        }
        assert_eq!(
            SecurityScorecard::new(Vec::new(), 1).posture,
            SecurityPosture::Unverified
        );
    }

    #[test]
    fn the_worst_check_decides() {
        for id in CheckId::ALL {
            let with = |outcome| {
                let mut checks = all_pass();
                checks.iter_mut().find(|c| c.id == id).unwrap().outcome = outcome;
                SecurityScorecard::new(checks, 1).posture
            };
            assert_eq!(with(CheckOutcome::Unfenced), SecurityPosture::Unfenced);
            // A way out that does not fully hold is never called fenced.
            let (degraded, unverified) = match id {
                CheckId::Network => (SecurityPosture::Unverified, SecurityPosture::Unverified),
                _ => (SecurityPosture::Degraded, SecurityPosture::FencedUnverified),
            };
            assert_eq!(with(CheckOutcome::Degraded), degraded, "{id:?}");
            assert_eq!(with(CheckOutcome::Unverified), unverified, "{id:?}");
        }
    }

    #[test]
    fn a_check_of_a_later_worker_is_never_proven_safe() {
        for (outcome, expected) in [
            (CheckOutcome::Pass, SecurityPosture::FencedUnverified),
            (CheckOutcome::Degraded, SecurityPosture::Degraded),
            (CheckOutcome::Unfenced, SecurityPosture::Unfenced),
        ] {
            let mut checks = all_pass();
            checks.push(SecurityCheck {
                id: CheckId::Unknown,
                outcome,
                detail: String::new(),
            });
            let card = SecurityScorecard::new(checks, 1);
            assert_eq!(card.posture, expected, "{outcome:?}");
        }
    }

    #[test]
    fn a_received_posture_is_never_better_than_its_checks() {
        let posture = |posture: &str, checks: Vec<SecurityCheck>| {
            let json = serde_json::json!({"posture": posture, "checks": checks, "checked_at": 1});
            serde_json::from_value::<SecurityScorecard>(json)
                .unwrap()
                .posture
        };
        assert_eq!(
            posture("proven_safe", all_pass()),
            SecurityPosture::ProvenSafe
        );
        assert_eq!(
            posture("proven_safe", Vec::new()),
            SecurityPosture::Unverified
        );
        // The worker may know more than its checks say.
        assert_eq!(posture("unfenced", all_pass()), SecurityPosture::Unfenced);
        assert_eq!(posture("degraded", all_pass()), SecurityPosture::Degraded);
    }
}
