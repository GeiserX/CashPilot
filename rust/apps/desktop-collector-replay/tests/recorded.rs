//! The 4.0.7 driver specifies both outcomes for the four known Go differences.
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn cases() -> (Vec<Value>, Vec<Value>) {
    let pairs: Vec<(Value, Value, Option<Value>)> =
        serde_json::from_str(include_str!("../../../compat/desktop/collectors.json")).unwrap();
    assert_eq!(pairs.len(), 28);
    let mut differences = 0;
    let mut names = std::collections::BTreeSet::new();
    let mut requests = Vec::new();
    let mut expected = Vec::new();
    for (request, answer, go) in pairs {
        let name = request["name"].as_str().unwrap();
        assert!(names.insert(name.to_owned()));
        assert_eq!(answer["name"], name);
        let zero = json!({"name":name,"state":"reading","balance":0.0,"currency":"USD"});
        let error = json!({"name":name,"state":"error","balance":null,"currency":null});
        match name {
            "earnfm/missing-or-invalid"
            | "honeygain/missing-or-invalid"
            | "repocket/missing-or-invalid" => {
                assert_eq!(go, Some(zero));
                assert_eq!(answer, error);
                differences += 1;
            }
            "traffmonetizer/zero" => {
                assert_eq!(go, Some(error));
                assert_eq!(answer, zero);
                differences += 1;
            }
            _ => assert!(go.is_none()),
        }
        requests.push(request);
        expected.push(answer);
    }
    assert_eq!(differences, 4);
    (requests, expected)
}

fn compare(actual: &[Value], expected: &[Value]) {
    assert_eq!(actual.len(), expected.len());
    for (row, want) in actual.iter().zip(expected) {
        assert!(
            row == want,
            "collector response changed for {}",
            want["name"]
        );
    }
}

#[test]
fn desktop_collector_responses() {
    let (requests, expected) = cases();
    let mut child = Command::new(env!("CARGO_BIN_EXE_cashpilot-desktop-collector-replay"))
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&requests).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let actual: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    compare(&actual, &expected);
}

#[test]
#[should_panic(expected = "collector response changed")]
fn rejects_changed_balance() {
    let (_, expected) = cases();
    let mut changed = expected.clone();
    changed[0]["balance"] = json!(-1.0);
    compare(&changed, &expected);
}
