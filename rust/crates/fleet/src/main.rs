//! Offline adapter for compat/fleet. Read one JSON object and write one observation.
#![forbid(unsafe_code)]

use std::io::{self, Write};

mod replay;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = serde_json::from_reader(io::stdin().lock())?;
    let result = replay::replay(input)?;
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &result)?;
    writeln!(output)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::replay;
    use serde_json::{Value, json};

    // The fleet model compares JSON numbers by value (0 and 0.0 match).
    // Keep booleans distinct and preserve array order, nulls and missing fields.
    fn matches_trace(actual: &Value, expected: &Value) -> bool {
        match (actual, expected) {
            (Value::Number(a), Value::Number(b)) if a.is_f64() || b.is_f64() => {
                a.as_f64() == b.as_f64()
            }
            (Value::Array(a), Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| matches_trace(x, y))
            }
            (Value::Object(a), Value::Object(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(k, v)| b.get(k).is_some_and(|other| matches_trace(v, other)))
            }
            _ => actual == expected,
        }
    }

    #[test]
    fn all_recorded_fleet_traces() {
        compare_traces(false);
    }

    #[test]
    #[should_panic(expected = "fleet messages changed")]
    fn rejects_a_changed_heartbeat() {
        compare_traces(true);
    }

    fn compare_traces(change_first_heartbeat: bool) {
        let input =
            serde_json::from_str(include_str!("../../../compat/fleet/traces.json")).unwrap();
        let expected: Value =
            serde_json::from_str(include_str!("../../../compat/fleet/expected.json")).unwrap();
        let mut actual = replay::replay(input).unwrap();
        assert_eq!(expected.as_object().unwrap().len(), 12);
        if change_first_heartbeat {
            actual["heartbeat"][0]["complete"] = json!(0);
        }
        assert!(matches_trace(&actual, &expected), "fleet messages changed");
    }
}
