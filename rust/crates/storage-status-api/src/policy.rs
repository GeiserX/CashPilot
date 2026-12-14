use serde::Deserialize;
use serde_json::{Value, json};

/// The caller as the host has already authenticated it.
///
/// This API never authenticates anyone: it trusts the uid and role it is given.
#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

/// Trusted observations from the host: storage state, the recheck, workers and
/// the confirmation result. This API never reads storage or checks a password
/// itself; it decides only from these facts.
#[derive(Clone, Debug)]
pub struct Fixture(pub Value);

/// Host-supplied display labels only. These are never opened or used in placement decisions.
#[derive(Clone, Debug)]
pub struct DisplayPaths {
    pub data_file: String,
    pub external_file: Option<String>,
}

/// The storage operation a request asks for.
#[derive(Clone, Copy, Debug)]
pub enum Operation {
    Status,
    Earners,
    Remove,
}

/// A refusal: the HTTP status and the JSON `detail` to send back.
#[derive(Debug)]
pub struct Failure {
    pub status: u16,
    pub detail: Value,
}

impl Failure {
    pub(crate) fn new(status: u16, detail: impl Into<Value>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }

    fn invalid() -> Self {
        Self::new(422, "Unsupported synthetic metadata")
    }

    fn conflict() -> Self {
        Self::new(
            409,
            "The key file in the data folder is the only copy of a key CashPilotClub needs, so it was not deleted.",
        )
    }

    fn confirmation(error: &str, message: &str) -> Self {
        Self::new(403, json!({"error":error, "message":message}))
    }
}

fn owner(caller: Option<&Caller>) -> Result<&Caller, Failure> {
    let caller = caller.ok_or_else(|| Failure::new(401, "Not authenticated"))?;
    let detail = match caller.role.as_str() {
        "owner" => return Ok(caller),
        "reader" => "Read-only token",
        "fleet" => "The fleet key only enrolls workers",
        _ => "Owner access required",
    };
    Err(Failure::new(403, detail))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observations {
    storage: Option<Storage>,
    recheck: Option<Storage>,
    confirmed: Option<bool>,
    #[serde(default)]
    rate_limited: bool,
    #[serde(default)]
    transition_failed: bool,
    #[serde(default)]
    workers: Vec<Worker>,
}

impl Observations {
    fn parse(fixture: Option<&Fixture>) -> Result<Self, Failure> {
        let Fixture(value) = fixture.ok_or_else(Failure::invalid)?;
        // Reject positional structs and null or non-boolean signals.
        fn valid_shape(value: &Value, depth: u8) -> bool {
            value.as_object().is_some_and(|map| {
                map.iter().all(|(key, field)| match key.as_str() {
                    "storage" | "recheck" if depth == 0 => valid_shape(field, 1),
                    "workers" | "containers" if depth < 2 => field
                        .as_array()
                        .is_some_and(|rows| rows.iter().all(|row| valid_shape(row, depth + 1))),
                    _ => field.is_boolean(),
                })
            })
        }
        if !valid_shape(value, 0) {
            return Err(Failure::invalid());
        }
        Self::deserialize(value).map_err(|_| Failure::invalid())
    }

    fn confirm(&self, caller: &Caller) -> Result<(), Failure> {
        let confirmed = self.confirmed.ok_or_else(|| {
            Failure::confirmation(
                "step_up_required",
                "After this, the data folder alone can no longer decrypt your credentials. Enter your password to delete the copy.",
            )
        })?;
        if caller.uid <= 0 {
            return Err(Failure::confirmation(
                "step_up_api_key",
                "This needs the owner's password, so it cannot be done with an API key. Sign in to the dashboard and do it there.",
            ));
        }
        if self.rate_limited {
            return Err(Failure::new(
                429,
                "Too many login attempts. Try again in a few minutes.",
            ));
        }
        if !confirmed {
            return Err(Failure::confirmation(
                "step_up_failed",
                "The password is not correct.",
            ));
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Storage {
    source_data: bool,
    source_env: bool,
    source_file: bool,
    generated: bool,
    data_present: Option<bool>,
    data_readable: bool,
    data_matches: bool,
    env_matches: bool,
    file_inside: Option<bool>,
    file_matches: bool,
}

struct Status {
    source: &'static str,
    copy: &'static str,
    inside: bool,
    env_same: bool,
    file_outside: bool,
}

impl Storage {
    fn status(&self, removed: bool) -> Result<Status, Failure> {
        let source = match (
            self.source_data,
            self.source_env,
            self.source_file,
            self.generated,
        ) {
            (true, false, false, false) | (false, false, false, true) => "data",
            (false, true, false, false) => "env",
            (false, false, true, false) => "file",
            _ => return Err(Failure::invalid()),
        };
        let present = self.data_present.ok_or_else(Failure::invalid)?;
        let copy = if removed || !present {
            "none"
        } else if !self.data_readable {
            "unreadable"
        } else if self.data_matches {
            "same"
        } else {
            "different"
        };
        // Unknown placement must never be evidence of an outside source.
        let inside = self.source_file && self.file_inside.unwrap_or(true);
        Ok(Status {
            source,
            copy,
            inside,
            env_same: source == "data" && self.env_matches,
            file_outside: self.source_file && !inside && self.file_matches,
        })
    }
}

impl Status {
    fn removable(&self) -> bool {
        self.copy == "same" && (self.file_outside || self.env_same)
    }

    fn public(&self, paths: Option<&DisplayPaths>) -> Value {
        let file = if self.source == "file" {
            paths.and_then(|p| p.external_file.as_deref())
        } else {
            None
        };
        json!({
            "source":self.source, "file":file, "file_inside":self.inside,
            "data_file":paths.map(|p| &p.data_file),
            "data_copy":self.copy, "env_same":self.env_same,
            "outside":(self.file_outside || self.source == "env") && self.copy == "none",
            "removable":self.removable()
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Worker {
    online: Option<bool>,
    android: bool,
    os_android: bool,
    desktop: bool,
    mode_file: bool,
    mode_env: bool,
    mode_unavailable: bool,
    containers: Vec<Container>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Container {
    shaped: bool,
    catalogued: bool,
    custom: bool,
    opted_out: bool,
    has_secret: bool,
    secrets_file: bool,
}

impl Worker {
    fn row(&self, index: usize) -> Value {
        let kind = if self.android || self.os_android {
            "android"
        } else if self.desktop {
            "desktop"
        } else {
            "docker"
        };
        let mode = match (self.mode_file, self.mode_env, self.mode_unavailable) {
            (true, false, false) => Some("file"),
            (false, true, false) => Some("env"),
            (false, false, true) => Some("unavailable"),
            _ => None,
        };
        let status = match self.online {
            Some(true) => "online",
            Some(false) => "offline",
            None => "",
        };
        let mut known = self.containers.is_empty();
        let (mut in_file, mut in_config) = (0usize, 0usize);
        for item in &self.containers {
            if !item.shaped {
                continue;
            }
            known = true;
            if item.catalogued && !item.custom && !item.opted_out && item.has_secret {
                if item.secrets_file {
                    in_file += 1;
                } else {
                    in_config += 1;
                }
            }
        }
        json!({
            "worker_id":index + 1, "worker":"", "status":status, "kind":kind, "mode":mode,
            "in_file":known.then_some(in_file), "in_config":known.then_some(in_config)
        })
    }
}

/// The only mutable fact is whether this installation completed its transition.
#[derive(Default)]
pub struct StorageStatus {
    removed: bool,
}

impl StorageStatus {
    /// Decide one request from the caller and the observations in `fixture`.
    ///
    /// `Status` and `Earners` only read. `Remove` deletes the key file once and
    /// then remembers it: every later `Status` reports the copy as removed.
    ///
    /// # Errors
    ///
    /// 401 without a caller and 403 for any role but owner; 422 for malformed or
    /// missing observations; 409 when the key file is not removable or changed
    /// between the check and the recheck; a confirmation failure when the
    /// supplied confirmation does not pass; 500 when the observed deletion failed.
    pub fn decide(
        &mut self,
        op: Operation,
        caller: Option<&Caller>,
        fixture: Option<&Fixture>,
    ) -> Result<Value, Failure> {
        self.decide_with_paths(op, caller, fixture, None)
    }

    pub fn decide_with_paths(
        &mut self,
        op: Operation,
        caller: Option<&Caller>,
        fixture: Option<&Fixture>,
        paths: Option<&DisplayPaths>,
    ) -> Result<Value, Failure> {
        let caller = owner(caller)?;
        let input = Observations::parse(fixture)?;
        if matches!(op, Operation::Earners) {
            return Ok(Value::Array(
                input
                    .workers
                    .iter()
                    .enumerate()
                    .map(|(i, w)| w.row(i))
                    .collect(),
            ));
        }
        let current = input
            .storage
            .as_ref()
            .ok_or_else(Failure::invalid)?
            .status(self.removed)?;
        if matches!(op, Operation::Status) {
            return Ok(current.public(paths));
        }
        if !current.removable() {
            return Err(Failure::conflict());
        }
        input.confirm(caller)?;
        let recheck = input
            .recheck
            .as_ref()
            .ok_or_else(Failure::conflict)?
            .status(self.removed)
            .map_err(|_| Failure::conflict())?;
        if recheck.source != current.source || !recheck.removable() {
            return Err(Failure::conflict());
        }
        if input.transition_failed {
            return Err(Failure::new(
                500,
                "Could not delete the key file: synthetic failure",
            ));
        }
        self.removed = true;
        Ok(Status {
            copy: "none",
            ..recheck
        }
        .public(paths))
    }
}
