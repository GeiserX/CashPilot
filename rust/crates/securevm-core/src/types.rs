//! The shared Secure VM vocabulary of `internal/securevm/securevm.go`: the
//! guard's network and fence words, the proof's steps, and the removal
//! report. Field order and JSON names follow Go, so the files and binding
//! JSON stay byte for byte the same.

use crate::gojson::GoTime;
use serde::{Deserialize, Serialize};

// securevm.go:19-33
pub const NET_CONNECTED: &str = "connected";
pub const NET_DISCONNECTED: &str = "disconnected";
pub const NET_OFF: &str = "off";
pub const NET_ABSENT: &str = "absent";
pub const NET_UNKNOWN: &str = "unknown";

pub const FENCE_HELD: &str = "held";
pub const FENCE_CUT: &str = "cut";
pub const FENCE_REPROVE: &str = "reprove-needed";
pub const FENCE_UNPROVEN: &str = "unproven";
pub const FENCE_UNKNOWN: &str = "unknown";

// securevm.go:157-173
pub const KIND_RED: &str = "red";
pub const KIND_GREEN: &str = "green";
pub const KIND_CHECK: &str = "check";
pub const KIND_FUNCTION: &str = "function";

pub const WENT_RED: &str = "went-red";
pub const STAYED_GREEN: &str = "stayed-green";
pub const HELD: &str = "held";
pub const BROKEN: &str = "broken";
pub const LEAK: &str = "leak";
pub const NOT_PROVEN: &str = "unproven";
pub const NOT_APPLICABLE: &str = "n/a";

/// One run of Verify (`securevm.Proof`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Proof {
    pub at: GoTime,
    pub green: bool,
    /// `nil` in Go when no step ran: JSON `null`.
    pub steps: Option<Vec<ProofStep>>,
    pub why: String,
}

/// One proof step (`securevm.ProofStep`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProofStep {
    pub id: String,
    pub kind: String,
    pub outcome: String,
    pub detail: String,
}

/// What Undo removed, kept and left (`securevm.RemoveResult`). `None` is a
/// Go nil slice, JSON `null`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoveResult {
    pub removed: Option<Vec<String>>,
    pub kept: Option<Vec<String>>,
    pub left: Option<Vec<String>>,
}

/// What Undo will delete and keep, read before it runs (`securevm.UndoPlan`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct UndoPlan {
    pub earners: Vec<String>,
    /// Nobody can say what is in the VM now, so `earners` may miss some.
    #[serde(rename = "earnersUnread", default)]
    pub earners_unread: bool,
    pub kept: Vec<String>,
}

/// Go's `append(nil-or-slice, x)`: a nil slice becomes a one-item slice.
pub fn push(v: &mut Option<Vec<String>>, s: impl Into<String>) {
    v.get_or_insert_with(Vec::new).push(s.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_json_is_go_shape() {
        // Go: json.Marshal(securevm.Proof{}) at 9aeb83bc.
        assert_eq!(
            crate::gojson::marshal(&Proof::default()).unwrap(),
            r#"{"at":"0001-01-01T00:00:00Z","green":false,"steps":null,"why":""}"#
        );
        assert_eq!(
            crate::gojson::marshal(&RemoveResult::default()).unwrap(),
            r#"{"removed":null,"kept":null,"left":null}"#
        );
        // SecureVMUndoPlan with no planner returns empty, non-nil slices. `earnersUnread` is newer
        // than Go.
        assert_eq!(
            crate::gojson::marshal(&UndoPlan::default()).unwrap(),
            r#"{"earners":[],"earnersUnread":false,"kept":[]}"#
        );
    }
}
