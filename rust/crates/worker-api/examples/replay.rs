//! Read trusted synthetic probes from stdin and replay them through one Tower router.
#![forbid(unsafe_code)]

use std::io;

use axum::{
    body::Body,
    http::{Request, header},
};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;

#[derive(Deserialize)]
struct Probe {
    method: String,
    path: String,
    #[serde(default)]
    body: Value,
    fixture: Value,
    #[serde(default)]
    authorized: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let probes: Vec<Probe> = serde_json::from_reader(io::stdin().lock())?;
    let app = routes();
    let mut replies = Vec::with_capacity(probes.len());
    for probe in probes {
        let mut request = Request::builder()
            .method(probe.method.as_str())
            .uri(probe.path)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(Fixture(probe.fixture));
        if probe.authorized {
            request = request.extension(Authorized);
        }
        let body = if probe.body.is_null() {
            Body::empty()
        } else {
            Body::from(serde_json::to_vec(&probe.body)?)
        };
        let response = app.clone().oneshot(request.body(body)?).await?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|value| value.to_str().map(str::to_owned))
            .transpose()?;
        let bytes = response.into_body().collect().await?.to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else if content_type
            .as_deref()
            .is_some_and(|value| value.starts_with("application/json"))
        {
            serde_json::from_slice(&bytes)?
        } else {
            Value::String(std::str::from_utf8(&bytes)?.to_owned())
        };
        replies.push(json!({ "status": status, "content_type": content_type, "body": body }));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
