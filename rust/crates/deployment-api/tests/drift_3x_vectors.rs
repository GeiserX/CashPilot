//! `shlex.split` and `container_drift`/`move_advice` against outputs of the 3.x code itself.
//!
//! `fixtures/drift_3x_vectors.json` holds inputs with the outputs CPython 3.12 gave for them:
//! `shlex.split(s)` (or its ValueError text), and `app/drift.py` `container_drift` and
//! `move_advice` on generated catalog entries, shapes and records (`raised` where 3.x raised,
//! which `_instance_drift` reports as no drift).

use cashpilot_deployment_api::drift::{
    Raised, ShlexError, container_drift, move_advice, shlex_split,
};
use cashpilot_i18n::Catalog as Messages;
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("fixtures/drift_3x_vectors.json")).expect("vectors parse")
}

#[test]
fn shlex_split_matches_cpython_on_every_vector() {
    let all = vectors();
    let cases = all["shlex"].as_array().expect("shlex vectors");
    assert!(cases.len() > 1000, "{}", cases.len());
    let mut bad = Vec::new();
    for case in cases {
        let input = case["in"].as_str().unwrap();
        let got = shlex_split(input);
        let want: Result<Vec<String>, ShlexError> = match case.get("out") {
            Some(out) => Ok(serde_json::from_value(out.clone()).unwrap()),
            None => Err(match case["err"].as_str().unwrap() {
                "No closing quotation" => ShlexError::NoClosingQuotation,
                "No escaped character" => ShlexError::NoEscapedCharacter,
                other => panic!("unknown shlex error {other}"),
            }),
        };
        if got != want {
            bad.push(format!("{input:?}: got {got:?}, 3.x {want:?}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {}:\n{}",
        bad.len(),
        cases.len(),
        bad.join("\n")
    );
}

#[test]
fn container_drift_and_move_advice_match_3x_on_every_vector() {
    let all = vectors();
    let cases = all["drift"].as_array().expect("drift vectors");
    let en = Value::Null;
    let messages = Messages::web("en", &en, &en);
    let mut bad = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let recorded = case["recorded"].as_object().map(|_| &case["recorded"]);
        let got = container_drift(
            &case["svc"],
            &case["shape"],
            recorded,
            case["custom_image"].as_str(),
            case["worker_arch"].as_str(),
        );
        let want: Vec<String> = serde_json::from_value(case["drift"].clone()).unwrap();
        if got != want {
            bad.push(format!("#{i} drift: got {got:?}\n   3.x {want:?}"));
        }
        let advice = move_advice(
            &case["svc"],
            &case["shape"],
            recorded,
            case["isolation_mode"].as_str(),
            &messages,
        );
        let got_move = match &advice {
            Err(Raised) => "raised".to_owned(),
            Ok(None) => "none".to_owned(),
            Ok(Some(v)) => format!("{} {}", v["redeploy"], v["warning"]),
        };
        let want_move = if case["move_raised"] == true {
            "raised".to_owned()
        } else if case["move"].is_null() {
            "none".to_owned()
        } else {
            format!("{} {}", case["move"]["redeploy"], case["move"]["warning"])
        };
        if got_move != want_move {
            bad.push(format!("#{i} move: got {got_move}\n   3.x {want_move}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} mismatches of {}:\n{}",
        bad.len(),
        cases.len(),
        bad.iter().take(25).cloned().collect::<Vec<_>>().join("\n")
    );
}
