//! Replay trusted page observations through Tower without opening a listener.
#![forbid(unsafe_code)]

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_pages_api::{Caller, Fixture, navigation::Page, routes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{error::Error, io};
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    method: String,
    path: String,
    role: String,
    accept_language: String,
    #[serde(default)]
    fixture: Facts,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Facts {
    #[serde(skip_serializing_if = "Option::is_none")]
    base_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_any_users: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preferences: Option<Preferences>,
    #[serde(skip_serializing_if = "Option::is_none")]
    screen: Option<serde_json::Map<String, Value>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Preferences {
    language: Option<String>,
    theme: Option<String>,
}

async fn replay(case: Case) -> Result<Value, Box<dyn Error>> {
    if case.method != "GET" || !Page::ALL.iter().any(|page| page.path() == case.path) {
        return Err("expected a local pages-api GET".into());
    }
    let request = Request::get(case.path)
        .header(header::ACCEPT_LANGUAGE, case.accept_language)
        .header(header::ACCEPT_ENCODING, "identity")
        .extension(Caller {
            uid: 1,
            role: case.role,
        })
        .extension(Fixture(serde_json::to_value(case.fixture)?))
        .body(Body::empty())?;
    let (parts, body) = routes().oneshot(request).await?.into_parts();
    let field = |name: header::HeaderName| {
        let mut values = parts.headers.get_all(name).into_iter();
        let first = values.next().map(|value| value.to_str()).transpose()?;
        if values.next().is_some() {
            return Err("ambiguous response header".into());
        }
        Ok::<_, Box<dyn Error>>(first)
    };
    let bytes = to_bytes(body, 8 * 1024 * 1024).await?;
    Ok(json!([
        parts.status.as_u16(),
        field(header::CONTENT_TYPE)?,
        field(header::LOCATION)?,
        field(header::CACHE_CONTROL)?,
        std::str::from_utf8(&bytes)?
    ]))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    // `--resources <app folder>` renders from the compared server's own files.
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (None, None, None) => {}
        (Some(flag), Some(app), None) if flag == "--resources" => {
            cashpilot_pages_api::use_page_resources(app.into());
        }
        _ => return Err("usage: cashpilot-pages-replay [--resources <app folder>]".into()),
    }
    let cases: Vec<Case> = serde_json::from_reader(io::stdin().lock())?;
    let mut replies = Vec::with_capacity(cases.len());
    for case in cases {
        replies.push(replay(case).await?);
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
