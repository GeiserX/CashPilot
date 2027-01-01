//! What the owner asked for, in `<data>/desktops.json`. The server keeps no copy that counts:
//! this worker must know after a restart what to run, also when the server is away.

use std::collections::BTreeMap;
use std::path::PathBuf;

use cashpilot_desktop_instances::{InstanceId, Route};
use cashpilot_desktop_instances_api::RuntimeError;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::state::{HeldReason, WorkerState};

pub const FILENAME: &str = "desktops.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub name: String,
    /// Every list of this worker has it. Without it the browser stays stopped: the worker's own
    /// connection is a choice, never a guess.
    #[serde(default = "unknown_route")]
    pub route: Route,
    /// Catalog services, not extension ids: the catalog says which id a service has today.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// The owner wants it to run.
    pub running: bool,
}

fn unknown_route() -> Route {
    Route::Unknown
}

type All = BTreeMap<InstanceId, Saved>;

fn path(state: &WorkerState) -> PathBuf {
    state.data_dir.join(FILENAME)
}

pub fn read(state: &WorkerState) -> Result<All, RuntimeError> {
    let unread = |why: String| {
        let params = json!({ "file": FILENAME, "error": why });
        RuntimeError::Internal(HeldReason::coded("reason.browser.list_unread", params).into())
    };
    match std::fs::read(path(state)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|err| unread(err.to_string())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(All::new()),
        Err(err) => Err(unread(err.to_string())),
    }
}

/// Reads, changes and writes the list in one step. An error writes nothing.
pub fn change<T>(
    state: &WorkerState,
    change: impl FnOnce(&mut All) -> Result<T, RuntimeError>,
) -> Result<T, RuntimeError> {
    let _file = state
        .desktops
        .file
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut all = read(state)?;
    let done = change(&mut all)?;
    let failed = |err: String| {
        let params = json!({ "error": err });
        RuntimeError::Internal(HeldReason::coded("reason.browser.list_unsaved", params).into())
    };
    let text = serde_json::to_string_pretty(&all).map_err(|err| failed(err.to_string()))?;
    crate::heartbeat::write_secret_file_atomic(&path(state), &text)
        .map_err(|err| failed(err.to_string()))?;
    Ok(done)
}
