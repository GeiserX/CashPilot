//! Read the same raw balance responses as the offline Desktop Go harness.
#![forbid(unsafe_code)]

use cashpilot_collectors::{Context, Input, Response, State, parse};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    slug: String,
    method: String,
    path_suffix: String,
    status: u16,
    body: String,
}

fn replay(case: Case) -> Result<Value, String> {
    let name = case.name;
    let response = Response {
        method: case.method,
        path_suffix: case.path_suffix,
        status: case.status,
        json: Value::Null,
        text: Some(case.body),
        final_path: None,
    };
    let input = Input::new(json!({}), None, Context::default(), vec![response]);
    let output = parse(&case.slug, input).map_err(|error| format!("{name}: {error}"))?;
    let state = match output.state {
        State::Reading if output.error.is_empty() && output.error_kind.is_none() => "reading",
        State::Error if !output.error.trim().is_empty() => "error",
        _ => return Err(format!("{name}: unexpected result {output:?}")),
    };
    Ok(json!({
        "name": name,
        "state": state,
        "balance": output.balance,
        "currency": output.currency,
    }))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cases: Vec<Case> = serde_json::from_reader(io::stdin().lock())?;
    let results = cases
        .into_iter()
        .map(replay)
        .collect::<Result<Vec<_>, _>>()?;
    serde_json::to_writer(io::stdout().lock(), &results)?;
    Ok(())
}
