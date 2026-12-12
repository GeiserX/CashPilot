//! Replay one trusted synthetic notification sequence through Tower, without a listener.
#![forbid(unsafe_code)]

use std::io;

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_notification_api::{Caller, Clock, Fixture, routes};
use cashpilot_notifications::LocalTime;
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use chrono::{DateTime, Datelike, Timelike, Utc};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::json;
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Alert {
    kind: String,
    subject: String,
    message: String,
    category: Option<String>,
    created_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    Owner,
    Viewer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    method: String,
    path: String,
    role: Role,
    body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    now: String,
    age: u64,
    interval: u32,
    succeeded: Option<bool>,
    alerts: Vec<Alert>,
    requests: Vec<Probe>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let case: Scenario = serde_json::from_reader(io::stdin().lock())?;
    let utc: DateTime<Utc> = case.now.parse()?;
    let local = LocalTime::new(
        utc.weekday().num_days_from_monday() as u8,
        utc.hour() as u8,
        utc.minute() as u8,
    )
    .ok_or("invalid UTC fixture time")?;
    let fixture = Fixture::new(Clock {
        utc,
        local: Some((local, "UTC".into())),
        last_run_age_seconds: case.age,
        interval_minutes: case.interval,
    });

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("notifications.db");
    migrate(&path, SkipForCompatibility)?;
    let db = Connection::open(path)?;
    // Historical rows may share a subject. Bypass producer cooldowns on both sides.
    for row in case.alerts {
        db.execute(
            "INSERT INTO alerts (kind, subject, message, category, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                row.kind,
                row.subject,
                row.message,
                row.category,
                row.created_at
            ],
        )?;
    }
    if let Some(succeeded) = case.succeeded {
        db.execute(
            "INSERT INTO collection_status (id, succeeded) VALUES (1, ?1)",
            [succeeded],
        )?;
    }
    let app = routes(db, fixture)?;
    let mut replies = Vec::new();
    for probe in case.requests {
        let mut request = Request::builder()
            .method(probe.method.as_str())
            .uri(probe.path)
            .header(header::ACCEPT_LANGUAGE, "en")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(probe.body))?;
        request.extensions_mut().insert(match probe.role {
            Role::Owner => Caller::Owner {
                uid: 7,
                name: "fixture",
            },
            Role::Viewer => Caller::Viewer,
        });
        let response = app.clone().oneshot(request).await?;
        let status = response.status().as_u16();
        let content_type = response.headers()[header::CONTENT_TYPE]
            .to_str()?
            .to_owned();
        let body = to_bytes(response.into_body(), 1024 * 1024).await?;
        replies.push(json!([status, content_type, std::str::from_utf8(&body)?]));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
