//! Fixed, bodyless GET probes against the in-process storage status router.
#![forbid(unsafe_code)]

use std::{error::Error, io};

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_storage_status_api::{Caller, DisplayPaths, Fixture, routes};
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    path: String,
    role: Option<String>,
    fixture: Value,
}

fn boolean_leaves(value: &Value) -> bool {
    match value {
        Value::Bool(_) => true,
        Value::Array(items) => items.iter().all(boolean_leaves),
        Value::Object(fields) => fields.values().all(boolean_leaves),
        _ => false,
    }
}

impl Probe {
    fn request(self) -> Result<Request<Body>> {
        let field = match self.path.as_str() {
            "/api/settings/encryption-key" => "storage",
            "/api/settings/earner-secrets" => "workers",
            _ => return Err("unknown storage status path".into()),
        };
        let Some(fields) = self.fixture.as_object() else {
            return Err("expected an observation object".into());
        };
        if fields.len() != 1 || !fields.contains_key(field) || !boolean_leaves(&self.fixture) {
            return Err("expected boolean observations for the requested path".into());
        }

        let external = if self.fixture["storage"]["file_inside"] == true {
            "fixture/other"
        } else {
            "other"
        };
        let mut request = Request::get(self.path)
            .extension(DisplayPaths {
                data_file: "fixture/copy".into(),
                external_file: Some(external.into()),
            })
            .header(header::ACCEPT_LANGUAGE, "en")
            .header(header::ACCEPT_ENCODING, "identity")
            .extension(Fixture(self.fixture));
        if let Some(role) = self.role {
            if !matches!(
                role.as_str(),
                "fleet" | "reader" | "viewer" | "writer" | "owner"
            ) {
                return Err("unknown fixture role".into());
            }
            request = request.extension(Caller { uid: 1, role });
        }
        Ok(request.body(Body::empty())?)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let probes: Vec<Probe> = serde_json::from_reader(io::stdin().lock())?;
    let app = routes();
    let mut replies = Vec::with_capacity(probes.len());
    for probe in probes {
        let (parts, body) = app.clone().oneshot(probe.request()?).await?.into_parts();
        let content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str())
            .transpose()?;
        let bytes = to_bytes(body, 1024 * 1024).await?;
        replies.push(json!([
            parts.status.as_u16(),
            content_type,
            std::str::from_utf8(&bytes)?
        ]));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
