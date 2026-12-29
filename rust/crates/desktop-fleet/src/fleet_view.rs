//! What the dashboard shows while this computer is joined to a server (Go `fleetView`): the
//! figures of the whole account for the services that run here, as the server says them.

use crate::upstream::UpstreamSharedState;
use cashpilot_desktop_app::shown_address;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// One service of [`FleetView`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetViewPlatform {
    pub slug: String,
    /// `None`: there is no reading. That is not 0.
    pub usd: Option<f64>,
    /// Another computer of the user runs it too, so this one did not earn it alone.
    pub shared: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetView {
    pub server_url: String,
    /// When the server said this.
    pub reported_at: String,
    pub window_days: i64,
    pub currency: String,
    pub platforms: Vec<FleetViewPlatform>,
    /// `None`: nothing is known. That is not 0.
    pub total_usd: Option<f64>,
    /// The services that the server has no reading of.
    pub without_readings: Vec<String>,
}

/// The figures as the server sends them (Go `upstream.FleetEarnings`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct FleetEarnings {
    #[serde(deserialize_with = "or_default")]
    window_days: i64,
    #[serde(deserialize_with = "or_default")]
    currency: String,
    #[serde(deserialize_with = "or_default")]
    platforms: Vec<FleetPlatform>,
    total_usd: Option<f64>,
    #[serde(deserialize_with = "or_default")]
    platforms_without_readings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
struct FleetPlatform {
    #[serde(deserialize_with = "or_default")]
    slug: String,
    usd: Option<f64>,
    #[serde(deserialize_with = "or_default")]
    shared_with_other_workers: bool,
}

/// Go reads `null` as the zero value.
fn or_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(
    from: D,
) -> Result<T, D::Error> {
    Ok(Option::deserialize(from)?.unwrap_or_default())
}

pub(crate) fn parse_earnings(raw: &Value) -> Option<FleetEarnings> {
    FleetEarnings::deserialize(raw).ok()
}

/// `None` when there is nothing to show: this computer is joined to no server, or that one said
/// nothing yet. Another process can join again before the heartbeats here follow, also the same
/// server with another key, and what the join before that was told is not shown for the new one.
pub(crate) fn fleet_view(
    upstream_url: &str,
    revision: &str,
    st: &UpstreamSharedState,
) -> Option<FleetView> {
    let server = upstream_url.trim();
    let (told_by, told_to) = &st.answered_by;
    if server.is_empty() || told_by.trim() != server || told_to != revision {
        return None;
    }
    let said = parse_earnings(st.fleet_earnings.as_ref()?)?;
    let currency = said.currency.trim();
    Some(FleetView {
        server_url: shown_address(server).trim_end_matches('/').to_owned(),
        reported_at: st.fleet_earnings_at.clone(),
        window_days: said.window_days,
        currency: if currency.is_empty() { "USD" } else { currency }.to_owned(),
        platforms: said
            .platforms
            .into_iter()
            .map(|p| FleetViewPlatform {
                slug: p.slug,
                usd: p.usd,
                shared: p.shared_with_other_workers,
            })
            .collect(),
        total_usd: said.total_usd,
        without_readings: said.platforms_without_readings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn address() -> String {
        let login = ["user", ":", "word", "@"].concat();
        format!("http://{login}server:8080/")
    }

    fn shown(url: &str, earnings: Option<Value>) -> Option<FleetView> {
        shown_to("rev", url, earnings)
    }

    fn shown_to(revision: &str, url: &str, earnings: Option<Value>) -> Option<FleetView> {
        let st = UpstreamSharedState {
            answered_by: (address(), "rev".to_owned()),
            fleet_earnings: earnings,
            fleet_earnings_at: "2026-12-25T10:00:00Z".to_owned(),
            ..UpstreamSharedState::default()
        };
        fleet_view(url, revision, &st)
    }

    /// Go `upstream_fleetview_test.go`.
    #[test]
    fn it_shows_what_the_server_said_and_unknown_stays_unknown() {
        let said = json!({
            "window_days": 30,
            "currency": null,
            "platforms": [
                {"slug": "grass", "usd": 4.25, "shared_with_other_workers": true},
                {"slug": "storj", "usd": null},
            ],
            "total_usd": null,
            "platforms_without_readings": ["storj"],
        });
        let url = format!(" {} ", address());
        let view = shown(&url, Some(said.clone())).unwrap();
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            json!({
                "serverUrl": "http://server:8080",
                "reportedAt": "2026-12-25T10:00:00Z",
                "windowDays": 30,
                "currency": "USD",
                "platforms": [
                    {"slug": "grass", "usd": 4.25, "shared": true},
                    {"slug": "storj", "usd": null, "shared": false},
                ],
                "totalUsd": null,
                "withoutReadings": ["storj"],
            })
        );
        // Joined to none, whatever is still in memory. Joined, and the server said nothing yet.
        assert_eq!(shown("", Some(said.clone())), None);
        // Another process joined another server, and the heartbeats here did not follow yet.
        assert_eq!(shown("http://other:8080", Some(said.clone())), None);
        // The same server, joined again.
        assert_eq!(shown_to("rev-new", &url, Some(said)), None);
        assert_eq!(shown(&url, None), None);
    }
}
