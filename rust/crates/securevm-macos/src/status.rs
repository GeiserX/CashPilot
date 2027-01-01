//! The root side's records (`internal/macvm/status.go`, `proof.go:94-100`).

use crate::bridge::Prefix4;
use cashpilot_securevm_core::GoTime;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::net::IpAddr;

/// status.go:16
pub const STATUS_VERSION: i64 = 1;

pub use cashpilot_securevm_core::types::{
    FENCE_CUT, FENCE_HELD, FENCE_REPROVE, FENCE_UNKNOWN, FENCE_UNPROVEN, NET_ABSENT, NET_CONNECTED,
    NET_DISCONNECTED, NET_OFF,
};

/// status.go:37 `Status`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Status {
    pub version: i64,
    pub written_at: GoTime,
    pub vm: String,
    pub network: String,
    pub fence: String,
    pub reason: String,
    pub changes: Option<Vec<String>>,
    pub proved_at: GoTime,
    pub proving: bool,
    pub start_error: String,
    pub guest_limit: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub other_copies: String,
    pub free_disk: i64,
    pub blocked: Option<u64>,
    pub blocked_since: GoTime,
}

/// status.go:65 `Install`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Install {
    pub owner: String,
    #[serde(rename = "ownerUid")]
    pub owner_uid: i64,
    pub owner_home: String,
    pub tart_home: String,
    pub mac: String,
    pub installed_at: GoTime,
    pub tart: String,
    pub softnet: String,
    pub app: String,
}

/// status.go:81 `Desired`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Desired {
    pub bridge: String,
    pub port: String,
    #[serde(with = "go_addr")]
    pub gateway: Option<IpAddr>,
    #[serde(with = "go_prefix")]
    pub subnet: Option<Prefix4>,
    pub softnet_block: String,
    pub rules: String,
    pub table: String,
    pub started_at: GoTime,
    /// The softnet process that owns `port`: its pid and its start time. macOS
    /// gives the names in `bridge` and `port` to the next VM once ours is off,
    /// so they mean the Secure VM only while exactly this process runs. Go has
    /// no such field; a record without it proves nothing.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub softnet_process: String,
}

/// proof.go:94 `Proven`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Proven {
    pub at: GoTime,
    pub host_build: String,
    pub tart: String,
    pub softnet: String,
    pub green: bool,
}

/// Go's `netip.Addr` text marshalling: `""` for the zero address.
pub mod go_addr {
    use super::*;
    pub fn serialize<S: Serializer>(a: &Option<IpAddr>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&a.map(|a| a.to_string()).unwrap_or_default())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<IpAddr>, D::Error> {
        let s = String::deserialize(d)?;
        if s.is_empty() {
            return Ok(None);
        }
        s.parse().map(Some).map_err(serde::de::Error::custom)
    }
}

/// Go's `netip.Prefix` text marshalling: `""` for the zero prefix.
pub mod go_prefix {
    use super::*;
    pub fn serialize<S: Serializer>(p: &Option<Prefix4>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&p.map(|p| p.to_string()).unwrap_or_default())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Prefix4>, D::Error> {
        let s = String::deserialize(d)?;
        if s.is_empty() {
            return Ok(None);
        }
        s.parse().map(Some).map_err(serde::de::Error::custom)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use cashpilot_securevm_core::gojson::marshal_indent;

    /// Go: `json.MarshalIndent(macvm.Status{Version: 1, VM: "CashPilot-VM",
    /// Network: "absent", Fence: "unproven", Reason: "no Secure VM is
    /// installed"}, "", "  ")` at 9aeb83bc.
    #[test]
    fn status_json_is_go_bytes() {
        let st = Status {
            version: STATUS_VERSION,
            vm: "CashPilot-VM".into(),
            network: NET_ABSENT.into(),
            fence: FENCE_UNPROVEN.into(),
            reason: "no Secure VM is installed".into(),
            ..Status::default()
        };
        assert_eq!(
            marshal_indent(&st).unwrap(),
            r#"{
  "version": 1,
  "writtenAt": "0001-01-01T00:00:00Z",
  "vm": "CashPilot-VM",
  "network": "absent",
  "fence": "unproven",
  "reason": "no Secure VM is installed",
  "changes": null,
  "provedAt": "0001-01-01T00:00:00Z",
  "proving": false,
  "startError": "",
  "guestLimit": false,
  "freeDisk": 0,
  "blocked": null,
  "blockedSince": "0001-01-01T00:00:00Z"
}"#
        );
    }

    #[test]
    fn install_and_desired_json_are_go_bytes() {
        let inst = Install {
            owner: "alice".into(),
            owner_uid: 501,
            owner_home: "/Users/alice".into(),
            tart_home: "/Users/alice/.tart".into(),
            mac: "5a:94:ef:e4:0c:72".into(),
            installed_at: GoTime::parse("2026-12-20T10:00:00+01:00").unwrap(),
            tart: "2.42.0".into(),
            softnet: "0.26.0".into(),
            app: "2.3.0".into(),
        };
        assert_eq!(
            cashpilot_securevm_core::gojson::marshal(&inst).unwrap(),
            r#"{"owner":"alice","ownerUid":501,"ownerHome":"/Users/alice","tartHome":"/Users/alice/.tart","mac":"5a:94:ef:e4:0c:72","installedAt":"2026-12-20T10:00:00+01:00","tart":"2.42.0","softnet":"0.26.0","app":"2.3.0"}"#
        );
        let d = Desired::default();
        assert_eq!(
            cashpilot_securevm_core::gojson::marshal(&d).unwrap(),
            r#"{"bridge":"","port":"","gateway":"","subnet":"","softnetBlock":"","rules":"","table":"","startedAt":"0001-01-01T00:00:00Z"}"#
        );
        let back: Desired = serde_json::from_str(
            r#"{"bridge":"bridge100","port":"vmenet0","gateway":"192.168.64.1","subnet":"192.168.64.0/24","softnetBlock":"@host","rules":"r","table":"t","startedAt":"0001-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(back.subnet.unwrap().to_string(), "192.168.64.0/24");
    }
}
