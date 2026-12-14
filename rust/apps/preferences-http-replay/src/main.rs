//! Replay one synthetic sequence through the preferences router without a listener.
#![forbid(unsafe_code)]

use std::{
    io,
    sync::{Arc, Mutex},
};

use axum::{
    Extension,
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_preferences_api::{Caller, CollectionIntent, routes};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::{Connection, functions::FunctionFlags};
use serde::Deserialize;
use serde_json::json;
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    caller: Option<(i64, String)>,
    method: String,
    path: String,
    body: String,
    now: String,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let probes: Vec<Probe> = serde_json::from_reader(io::stdin().lock())?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("preferences.db");
    migrate(&path, SkipForCompatibility)?;
    let db = Connection::open(path)?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(include_str!("../../../compat/preferences-http/seed.sql"))?;

    // The schema default and upsert both use datetime('now'). Keep time fixed
    // within a request and advance it between requests, including failed saves.
    let now = Arc::new(Mutex::new(String::new()));
    let clock = Arc::clone(&now);
    db.create_scalar_function(
        "datetime",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS,
        move |ctx| {
            if ctx.get::<String>(0)? != "now" {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Ok(clock.lock().expect("fixture clock poisoned").clone())
        },
    )?;

    let app = routes(db);
    let mut replies = Vec::with_capacity(probes.len());
    for probe in probes {
        *now.lock().expect("fixture clock poisoned") = probe.now;
        let mut router = app.clone();
        if let Some((uid, role)) = probe.caller {
            router = router.layer(Extension(Caller { uid, role }));
        }
        let request = Request::builder()
            .method(probe.method.as_str())
            .uri(probe.path)
            .header(header::ACCEPT_LANGUAGE, "en")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(probe.body))?;
        let response = router.oneshot(request).await?;
        let status = response.status().as_u16();
        let content_type = response.headers()[header::CONTENT_TYPE]
            .to_str()?
            .to_owned();
        let intent = response
            .extensions()
            .get::<CollectionIntent>()
            .map(|intent| intent.uid);
        let body = to_bytes(response.into_body(), 1024 * 1024).await?;
        replies.push(json!([
            status,
            content_type,
            std::str::from_utf8(&body)?,
            intent
        ]));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
