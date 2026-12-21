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

/// The `${NAME}` placeholder takes 3.x's `\w`, on every code point: a required key used
/// only in the command is left out of the env check exactly when Python's `\w` matches
/// its last character (`placeholder_word`, the ranges `re.compile(r"\w")` matched).
#[test]
fn placeholder_names_follow_python_word_characters_on_every_code_point() {
    use std::collections::BTreeSet;
    let all = vectors();
    let ranges: Vec<(u32, u32)> = all["placeholder_word"]["ranges"]
        .as_array()
        .expect("placeholder_word ranges")
        .iter()
        .map(|r| (r[0].as_u64().unwrap() as u32, r[1].as_u64().unwrap() as u32))
        .collect();
    assert!(ranges.len() > 700, "{}", ranges.len());
    let word = |c: char| {
        let cp = c as u32;
        let i = ranges.partition_point(|&(lo, _)| lo <= cp);
        i > 0 && cp <= ranges[i - 1].1
    };
    assert!(word('A') && word('_') && word('²') && !word('\u{301}') && !word('-'));
    let chars: Vec<char> = (0..=0x10FFFF).filter_map(char::from_u32).collect();
    let shape = serde_json::json!({"env_keys": []});
    let mut bad = Vec::new();
    for chunk in chars.chunks(2048) {
        let keys: Vec<String> = chunk.iter().map(|c| format!("K{c}")).collect();
        let command = keys
            .iter()
            .map(|k| format!("${{{k}}}"))
            .collect::<Vec<_>>()
            .join(" ");
        let env: Vec<Value> = keys
            .iter()
            .map(|k| serde_json::json!({"key": k, "required": true}))
            .collect();
        let svc = serde_json::json!({"name": "S", "docker": {"command": command, "env": env}});
        let missing: BTreeSet<&str> = chunk
            .iter()
            .zip(&keys)
            .filter(|(c, _)| !word(**c))
            .map(|(_, k)| k.as_str())
            .collect();
        let want: Vec<String> = if missing.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "has no {} setting, which the catalog now sets",
                missing.into_iter().collect::<Vec<_>>().join(", ")
            )]
        };
        if container_drift(&svc, &shape, None, None, None) != want {
            bad.push(format!("U+{:04X}..", chunk[0] as u32));
        }
    }
    assert!(
        bad.is_empty(),
        "chunks that differ from 3.x: {}",
        bad.join(" ")
    );
}
