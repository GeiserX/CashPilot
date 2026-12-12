//! Worker routes expose only the location, type and message of a schema error.
//! Never attach the rejected input or validator context to a response.
use axum::http::StatusCode;
use serde_json::{Value, json};

use super::Error;

pub(super) struct Problem(pub &'static str, pub &'static str);

pub(super) const MISSING: Problem = Problem("missing", "Field required");
pub(super) const STRING: Problem = Problem("string_type", "Input should be a valid string");
pub(super) const MODEL: Problem = Problem(
    "model_attributes_type",
    "Input should be a valid dictionary or object to extract fields from",
);

impl Problem {
    pub(super) fn at(self, loc: Value) -> Value {
        let message = if self.0 == "value_error" {
            format!("Value error, {}", self.1)
        } else {
            self.1.to_owned()
        };
        json!({"loc":loc, "type":self.0, "msg":message})
    }
}

pub(super) fn invalid(errors: Vec<Value>) -> Error {
    Error(StatusCode::UNPROCESSABLE_ENTITY, Value::Array(errors))
}

pub(super) fn worker_id(raw: &str) -> Result<i64, Value> {
    raw.trim().parse().map_err(|_| {
        Problem(
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        )
        .at(json!(["path", "worker_id"]))
    })
}

pub(super) fn required_string(value: Option<&Value>) -> Result<&str, Problem> {
    value.ok_or(MISSING)?.as_str().ok_or(STRING)
}

pub(super) fn client_id(body: &Value) -> Result<&str, Value> {
    required_string(body.get("client_id")).map_err(|e| e.at(json!(["body", "client_id"])))
}

// Only the updater-controlled keys matter to the gate. Discard every spec value
// and the step-up password before constructing an inert intent.
pub(super) struct Command {
    pub command: String,
    pub slug: String,
    pub updater_options: bool,
}

fn boolean_error(value: &Value) -> Option<Problem> {
    match value {
        Value::Bool(_) => return None,
        Value::String(s)
            if matches!(
                s.to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "on" | "t" | "y" | "false" | "0" | "no" | "off" | "f" | "n"
            ) =>
        {
            return None;
        }
        Value::Number(n) if matches!(n.as_f64(), Some(0.0 | 1.0)) => return None,
        Value::String(_) => (),
        Value::Number(n) if n.as_f64().is_some_and(|v| v.fract() == 0.0) => (),
        _ => return Some(Problem("bool_type", "Input should be a valid boolean")),
    }
    Some(Problem(
        "bool_parsing",
        "Input should be a valid boolean, unable to interpret input",
    ))
}

pub(super) fn object(body: &Value) -> Result<(), Value> {
    if body.is_object() {
        return Ok(());
    }
    let problem = if body.is_null() { MISSING } else { MODEL };
    Err(problem.at(json!(["body"])))
}

pub(super) fn command(id: Result<i64, Value>, body: &Value) -> Result<(i64, Command), Error> {
    // Path errors precede body errors, even when both parts are invalid.
    if let Err(problem) = object(body) {
        return Err(invalid(id.err().into_iter().chain([problem]).collect()));
    }
    let mut errors = Vec::new();
    let id = id.map_err(|problem| errors.push(problem));
    let command = required_string(body.get("command"))
        .map_err(|problem| errors.push(problem.at(json!(["body", "command"]))));
    if body.get("slug").is_some_and(|v| !v.is_string()) {
        errors.push(STRING.at(json!(["body", "slug"])));
    }
    if body.get("spec").is_some_and(|v| !v.is_object()) {
        errors.push(
            Problem("dict_type", "Input should be a valid dictionary").at(json!(["body", "spec"])),
        );
    }
    if let Some(problem) = body.get("allow_shared_identity").and_then(boolean_error) {
        errors.push(problem.at(json!(["body", "allow_shared_identity"])));
    }
    if !body["step_up_password"].is_null() && !body["step_up_password"].is_string() {
        errors.push(STRING.at(json!(["body", "step_up_password"])));
    }
    let (id, command) = match (id, command) {
        (Ok(id), Ok(command)) if errors.is_empty() => (id, command),
        _ => return Err(invalid(errors)),
    };
    Ok((
        id,
        Command {
            command: command.to_owned(),
            slug: super::text(&body["slug"]).to_owned(),
            updater_options: body["spec"].get("settle_seconds").is_some()
                || body["spec"].get("expect_image").is_some(),
        },
    ))
}
