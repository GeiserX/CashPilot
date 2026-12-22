//! Windows Secure VM proof verdict and `proof.json` persistence
//! (`internal/winvm/proof.go:33-130,335-358,1110-1144`).

use crate::artifacts::write_journaled_atomic;
use crate::types::{Plan, read_capped};
use cashpilot_securevm_core::GoTime;
use cashpilot_securevm_core::gojson::marshal_indent;
use cashpilot_securevm_core::types::{Proof, ProofStep};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// proof.go:1111 `ProofFile`.
pub const PROOF_FILE: &str = "proof.json";
/// proof.go:1129 `proofDoc.Version`.
pub const PROOF_DOC_VERSION: i32 = 1;

// proof.go:33-49 step IDs.
pub const STEP_RED1_LAN: &str = "red1-lan";
pub const STEP_RED2_ROUTER: &str = "red2-router";
pub const STEP_RED3_OWN_IP: &str = "red3-own-ip";
pub const STEP_L3_ALONE: &str = "l3-alone";
pub const STEP_L2_ALONE: &str = "l2-alone";
pub const STEP_RED4_GATEWAY: &str = "red4-gateway";
pub const STEP_IPV6_RED: &str = "ipv6-red";
pub const STEP_IPV6_STACK_OFF: &str = "ipv6-stack-off";
pub const STEP_TUNNEL_RED: &str = "tunnel-red";
pub const STEP_TAILNET_RED: &str = "tailnet-red";
pub const STEP_VMBUS_RED: &str = "vmbus-red";
pub const STEP_VMBUS_GREEN: &str = "vmbus-green";
pub const STEP_BINDINGS: &str = "bindings";
pub const STEP_GREEN: &str = "green";
pub const STEP_FUNCTION: &str = "function";

/// proof.go:351-352: the 13 mandatory proof step IDs.
pub const MANDATORY_STEPS: &[&str] = &[
    STEP_RED1_LAN,
    STEP_RED2_ROUTER,
    STEP_RED3_OWN_IP,
    STEP_L3_ALONE,
    STEP_L2_ALONE,
    STEP_RED4_GATEWAY,
    STEP_IPV6_RED,
    STEP_IPV6_STACK_OFF,
    STEP_VMBUS_RED,
    STEP_VMBUS_GREEN,
    STEP_BINDINGS,
    STEP_GREEN,
    STEP_FUNCTION,
];

/// proof.go:54 `optionalSteps`: only these two may be `n/a`.
pub const OPTIONAL_STEPS: &[&str] = &[STEP_TUNNEL_RED, STEP_TAILNET_RED];

/// proof.go:98 `Evidence`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Evidence {
    pub arrived: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stray: Vec<String>,
    pub left: Option<Vec<serde_json::Value>>,
    pub delivered: bool,
    pub drop_delta: u64,
    pub answer: String,
    pub err: String,
}

/// proof.go:124 `StepResult`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StepResult {
    pub id: String,
    pub kind: String,
    pub outcome: String,
    pub evidence: Evidence,
    pub detail: String,
}

/// proof.go:1114 `proofDoc` — the exact on-disk `proof.json` format.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProofDoc {
    pub version: i32,
    pub at: GoTime,
    pub green: bool,
    pub reason: String,
    pub steps: Option<Vec<StepResult>>,
}

impl ProofDoc {
    /// Convert Go `proofDoc` into the UI `Proof` shape (`engine.go`).
    pub fn to_ui_proof(&self) -> Proof {
        Proof {
            at: self.at,
            green: self.green,
            steps: self.steps.as_ref().map(|rs| {
                rs.iter()
                    .map(|r| ProofStep {
                        id: r.id.clone(),
                        kind: r.kind.clone(),
                        outcome: r.outcome.clone(),
                        detail: r.detail.clone(),
                    })
                    .collect()
            }),
            why: self.reason.clone(),
        }
    }
}

/// proof.go:335 `Verdict`: green ONLY when every step matches its kind's required
/// outcome, only optional steps are `n/a`, and all 13 mandatory step IDs ran.
pub fn verdict(rs: &[StepResult]) -> (bool, String) {
    if rs.is_empty() {
        return (false, "the proof did not run".into());
    }
    let mut seen = BTreeSet::new();
    for r in rs {
        seen.insert(r.id.as_str());
        let want = match r.kind.as_str() {
            "red" => Some("went-red"),
            "green" => Some("stayed-green"),
            "check" => Some("held"),
            "function" => Some("held"),
            _ => None,
        };
        if r.outcome == "n/a" {
            if OPTIONAL_STEPS.contains(&r.id.as_str()) {
                continue;
            }
            return (
                false,
                format!("step {} could not run on this PC: {}", r.id, r.detail),
            );
        }
        if want != Some(r.outcome.as_str()) {
            return (false, format!("step {}: {}. {}", r.id, r.outcome, r.detail));
        }
    }
    for &id in MANDATORY_STEPS {
        if !seen.contains(id) {
            return (false, format!("step {id} did not run"));
        }
    }
    (true, String::new())
}

/// proof.go:1124 `WriteProof`: writes `proof.json` in Go's `proofDoc` shape on
/// BOTH pass and failure, recorded in the artifact journal.
pub fn write_proof(
    dir: &Path,
    at: GoTime,
    rs: &[StepResult],
    proof_err: Option<&str>,
) -> Result<(), String> {
    let (mut green, mut reason) = verdict(rs);
    if let Some(e) = proof_err {
        green = false;
        reason = e.to_owned();
    }
    let doc = ProofDoc {
        version: PROOF_DOC_VERSION,
        at,
        green,
        reason,
        steps: if rs.is_empty() {
            None
        } else {
            Some(rs.to_vec())
        },
    };
    let mut text = marshal_indent(&doc)?;
    text.push('\n');
    write_journaled_atomic(dir, PROOF_FILE, text.as_bytes(), 0o644)
}

/// Read `proof.json` in Go's `proofDoc` format (also tolerates legacy UI `why`).
/// It is green only when its own steps pass the verdict.
pub fn read_proof_doc(path: &Path) -> Result<ProofDoc, String> {
    let raw = read_capped(path, 512 << 10).map_err(|e| e.to_string())?;
    let mut doc: ProofDoc = serde_json::from_slice(&raw).map_err(|e| format!("proof: {e}"))?;
    if doc.reason.is_empty()
        && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw)
        && let Some(why) = v.get("why").and_then(|x| x.as_str())
    {
        doc.reason = why.to_owned();
    }
    checked(doc)
}

/// `doc`, when this code reads its version. It is green only when its own steps
/// pass the verdict.
pub(crate) fn checked(mut doc: ProofDoc) -> Result<ProofDoc, String> {
    if doc.version != PROOF_DOC_VERSION {
        return Err(format!(
            "proof version {}, this code reads {PROOF_DOC_VERSION}",
            doc.version
        ));
    }
    if doc.green
        && let (false, why) = verdict(doc.steps.as_deref().unwrap_or_default())
    {
        doc.green = false;
        doc.reason = why;
    }
    Ok(doc)
}

/// proof.go:1138 `markProven`: sets `ProvedAt` ONLY when `verdict` is green.
pub fn mark_proven(p: &mut Plan, rs: &[StepResult], at: GoTime) -> Result<(), String> {
    let (green, why) = verdict(rs);
    if !green {
        return Err(format!("{}: {why}", crate::build::ERR_PROOF_FAILED));
    }
    p.proved_at = at;
    Ok(())
}

/// Helper returning all 13 mandatory passing steps for tests.
pub fn all_mandatory_green_steps() -> Vec<StepResult> {
    vec![
        StepResult {
            id: STEP_RED1_LAN.into(),
            kind: "red".into(),
            outcome: "went-red".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_RED2_ROUTER.into(),
            kind: "red".into(),
            outcome: "went-red".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_RED3_OWN_IP.into(),
            kind: "red".into(),
            outcome: "went-red".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_L3_ALONE.into(),
            kind: "green".into(),
            outcome: "stayed-green".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_L2_ALONE.into(),
            kind: "green".into(),
            outcome: "stayed-green".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_RED4_GATEWAY.into(),
            kind: "red".into(),
            outcome: "went-red".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_IPV6_RED.into(),
            kind: "red".into(),
            outcome: "went-red".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_IPV6_STACK_OFF.into(),
            kind: "green".into(),
            outcome: "stayed-green".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_VMBUS_RED.into(),
            kind: "red".into(),
            outcome: "went-red".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_VMBUS_GREEN.into(),
            kind: "green".into(),
            outcome: "stayed-green".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_BINDINGS.into(),
            kind: "check".into(),
            outcome: "held".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_GREEN.into(),
            kind: "green".into(),
            outcome: "stayed-green".into(),
            ..StepResult::default()
        },
        StepResult {
            id: STEP_FUNCTION.into(),
            kind: "function".into(),
            outcome: "held".into(),
            ..StepResult::default()
        },
    ]
}
