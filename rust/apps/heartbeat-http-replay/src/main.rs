//! Drive the in-process heartbeat router with one disposable fleet per input.
#![forbid(unsafe_code)]

use std::io;

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_fleet::worker::{Account, Registry};
use cashpilot_heartbeat_api::{ActivityMode, AuthKeyKind, Caller, Receipt, routes};
use serde::Deserialize;
use serde_json::json;
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    first_worker_id: u64,
    ui_version: String,
    account: Account,
    requests: Vec<Probe>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Activity {
    Disabled,
    Accept,
    Retry,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    caller: Option<String>,
    activity: Activity,
    body: String,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let scenario: Scenario = serde_json::from_reader(io::stdin().lock())?;
    let app = routes(
        Registry::new(scenario.first_worker_id),
        scenario.ui_version,
        scenario.account,
    );
    let mut replies = Vec::with_capacity(scenario.requests.len());
    for probe in scenario.requests {
        let mut request = Request::post("/api/workers/heartbeat")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(probe.body))?;
        if let Some(client_id) = probe.caller {
            request.extensions_mut().insert(Caller {
                client_id,
                activity: match probe.activity {
                    Activity::Disabled => ActivityMode::Disabled,
                    Activity::Accept => ActivityMode::Accept,
                    Activity::Retry => ActivityMode::Retry,
                },
                key_kind: AuthKeyKind::OwnKey,
            });
        }
        let response = app.clone().oneshot(request).await?;
        let status = response.status().as_u16();
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str())
            .transpose()?
            .map(str::to_owned);
        let receipt = response.extensions().get::<Receipt>().map(|r| {
            json!({
                "client_id": r.client_id,
                "complete": r.complete,
                "reference_version": r.reference_version,
                "version_skew": r.version_skew,
            })
        });
        let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024).await?;
        replies.push(json!([status, mime, std::str::from_utf8(&bytes)?, receipt]));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
