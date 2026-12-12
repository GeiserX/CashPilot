//! Worker status and the cached container inventory. See inventory.md for observations.
use std::{borrow::Cow, collections::HashSet};

use axum::{
    Extension, Json, Router,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};

use crate::Fixture;

pub fn routes() -> Router {
    Router::new()
        .route("/api/status", get(status))
        .route("/api/containers", get(containers))
}

async fn status(Extension(Fixture(fixture)): Extension<Fixture>) -> Json<Value> {
    let input = &fixture["inventory"];
    let rows = get_status_cached(input).unwrap_or_default();
    let running = rows.iter().filter(|row| row["status"] == "running").count();
    // Read the current operator setting independently of the last heartbeat.
    let setting = input["proxied_only_env"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    Json(json!({
        "name": input["name"].as_str().unwrap_or("worker"),
        "client_id": input["client_id"].as_str().unwrap_or("fixture-worker"),
        "docker_available": input["docker_available"] == true,
        "ui_connected": input["ui_connected"] == true,
        "proxied_only": matches!(setting.as_str(), "1" | "true" | "yes" | "on"),
        "container_count": rows.len(),
        "running_count": running,
    }))
}

async fn containers(Extension(Fixture(fixture)): Extension<Fixture>) -> Response {
    match get_status_cached(&fixture["inventory"]) {
        Ok(rows) => Json(rows).into_response(),
        Err(ReadError::Runtime(detail)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": detail})),
        )
            .into_response(),
        Err(ReadError::Unexpected) => {
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
        }
    }
}

enum ReadError<'a> {
    Runtime(&'a str),
    Unexpected,
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn get_status_cached(input: &Value) -> Result<Cow<'_, [Value]>, ReadError<'_>> {
    if let Some(detail) = input["runtime_error"].as_str() {
        return Err(ReadError::Runtime(detail));
    }
    if input["unexpected_error"] == true {
        return Err(ReadError::Unexpected);
    }
    let cache = &input["cache"];
    let rows = items(&cache["entries"]);
    if !rows.is_empty() && cache["age_seconds"].as_f64().unwrap_or_default() < 600.0 {
        // Full-stat cache entries may carry explicit nulls or omit observations entirely.
        return Ok(Cow::Borrowed(rows));
    }
    Ok(Cow::Owned(light_inventory(&input["light"])))
}

fn light_inventory(light: &Value) -> Vec<Value> {
    let images = &light["image_map"];
    let scan_external = images.as_object().is_some_and(|map| !map.is_empty());
    // The orchestrator absorbs listing failures and discards partial inventories.
    if light["listing_failed"] == true || (scan_external && light["external_failed"] == true) {
        return Vec::new();
    }

    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for container in items(&light["managed"]) {
        let Some(id) = container["id"].as_str() else {
            continue;
        };
        // A proxied copy or tunnel must not reappear in the image scan.
        seen.insert(id);
        if container["proxied"] == true || container["unreadable"] == true {
            continue;
        }
        rows.push(managed_row(
            container,
            light["drift_warnings"].as_bool().unwrap_or(true),
        ));
    }
    if !scan_external {
        return rows;
    }
    for candidate in items(&light["candidates"]) {
        let Some(id) = candidate["id"].as_str() else {
            continue;
        };
        if seen.contains(id) || candidate["unreadable"] == true {
            continue;
        }
        let Some(image) = nonempty(&candidate["image"]) else {
            continue;
        };
        let repository = image.split(['@', ':']).next().unwrap_or_default();
        if let Some(slug) = nonempty(&images[image]).or_else(|| nonempty(&images[repository])) {
            seen.insert(id);
            let mut row = light_row(candidate, slug);
            row["deployed_by"] = json!("external");
            row["category"] = json!("");
            rows.push(row);
        }
    }
    rows
}

fn managed_row(container: &Value, drift_warnings: bool) -> Value {
    let slug = container["slug"].as_str().unwrap_or("unknown");
    let mut row = light_row(container, slug);
    let instance = &container["instance"];
    let number = instance
        .as_i64()
        .or_else(|| instance.as_str()?.trim().parse().ok());
    row["instance"] = json!(number.unwrap_or(1).max(1));
    let deployed_by = container["deployed_by"].as_str().unwrap_or("unknown");
    row["deployed_by"] = json!(deployed_by);
    row["category"] = json!(container["category"].as_str().unwrap_or_default());
    if matches!(deployed_by, "direct" | "worker")
        && drift_warnings
        && container["shape"].is_object()
    {
        row["shape"] = container["shape"].clone();
    }
    if matches!(container["status"].as_str(), Some("exited" | "dead")) {
        if let Some(at) = nonempty(&container["finished_at"]).filter(|s| !s.starts_with("0001-")) {
            row["finished_at"] = json!(at);
        }
        if container["exit_code"].is_i64() {
            row["exit_code"] = container["exit_code"].clone();
        }
        if container["restart_policy"].is_string() {
            row["restart_policy"] = json!(nonempty(&container["restart_policy"]).unwrap_or("no"));
        }
    }
    if let Some(held) = nonempty(&container["held"]) {
        row["held"] = json!(held);
        if container["held_reason"].is_object() {
            row["held_reason"] = container["held_reason"].clone();
        }
    }
    row
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

fn light_row(container: &Value, slug: &str) -> Value {
    let mut row = json!({
        "slug": slug,
        "name": container["name"],
        "status": container["status"],
        "image": nonempty(&container["image"]).or_else(|| container["image_id"].as_str()).unwrap_or_default(),
        "cpu_percent": 0.0,
        "memory_mb": 0.0,
        "created": container["created"].as_str().unwrap_or_default(),
        "container_id": container.get("short_id").unwrap_or(&container["id"]),
        "runtime": nonempty(&container["runtime"]),
        "network": nonempty(&container["network"]),
    });
    if let Some(address) = nonempty(&container["advertised_address"]) {
        row["advertised_address"] = json!(address);
    }
    if let Some(fatal) = nonempty(&container["fatal"]) {
        row["fatal"] = json!(fatal);
        row["fatal_at"] = container["fatal_at"].clone();
    }
    row
}
