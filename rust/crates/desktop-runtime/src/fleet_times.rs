//! Canonical fleet device offline and reap thresholds, matching Go
//! `app.go:801-807` (`fleetOfflineAfter`, `fleetOfflineAfterMobile`,
//! `fleetReapAfter`).

/// Offline grace for Docker workers and non-mobile devices: 180 seconds
/// (~3 missed 60 s heartbeats).
pub const FLEET_OFFLINE_AFTER_SECS: i64 = 180;

/// Offline grace for mobile devices: 45 minutes (~3 missed 15 min Android
/// WorkManager periods).
pub const FLEET_OFFLINE_AFTER_MOBILE_SECS: i64 = 45 * 60;

/// Time after which an already-offline fleet device is reaped: 1 hour.
pub const FLEET_REAP_AFTER_SECS: i64 = 60 * 60;

/// Return the offline grace duration in seconds for `kind`.
pub fn fleet_offline_after_secs(kind: &str) -> i64 {
    if kind == "mobile" {
        FLEET_OFFLINE_AFTER_MOBILE_SECS
    } else {
        FLEET_OFFLINE_AFTER_SECS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_fleet_time_thresholds() {
        assert_eq!(FLEET_OFFLINE_AFTER_SECS, 180);
        assert_eq!(FLEET_OFFLINE_AFTER_MOBILE_SECS, 45 * 60);
        assert_eq!(FLEET_REAP_AFTER_SECS, 60 * 60);
        assert_eq!(fleet_offline_after_secs("worker"), 180);
        assert_eq!(fleet_offline_after_secs("docker"), 180);
        assert_eq!(fleet_offline_after_secs("mobile"), 45 * 60);
    }
}
