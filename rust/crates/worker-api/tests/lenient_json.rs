use cashpilot_worker_api::lenient_json::{NonFinite, PyJson, PyString, parse_python_json};
use serde::Deserialize;

#[derive(Deserialize)]
struct FixtureRow {
    name: String,
    input: String,
    canonical: String,
    fingerprint: String,
}

#[test]
fn cpython_fixtures_match_canonical_json_and_16_char_fingerprint() {
    let raw = include_str!("fixtures/lenient_json_python.json");
    let rows: Vec<FixtureRow> = serde_json::from_str(raw).expect("parse fixture json");
    assert!(rows.len() >= 40, "expected full CPython fixture table");

    for row in rows {
        let parsed = parse_python_json(&row.input)
            .unwrap_or_else(|e| panic!("case {} failed to parse {:?}: {e}", row.name, row.input));
        let got_canonical = parsed.to_canonical_json();
        assert_eq!(
            got_canonical, row.canonical,
            "case {}: canonical JSON mismatch for input {:?}",
            row.name, row.input
        );
        let got_fp = parsed.probe_fingerprint();
        assert_eq!(
            got_fp.len(),
            16,
            "case {}: fingerprint must be 16 hex chars",
            row.name
        );
        assert_eq!(
            got_fp, row.fingerprint,
            "case {}: fingerprint mismatch for input {:?}",
            row.name, row.input
        );
    }
}

#[test]
fn section_7_item_52_accepts_nan_infinity_overflow_surrogates_and_deep_nesting() {
    // 1. NaN, Infinity, -Infinity and float overflow (1e400, -1e400) parse as NonFinite data, not syntax error.
    assert_eq!(
        parse_python_json("NaN").unwrap(),
        PyJson::NonFinite(NonFinite::NaN)
    );
    assert_eq!(
        parse_python_json("Infinity").unwrap(),
        PyJson::NonFinite(NonFinite::PosInfinity)
    );
    assert_eq!(
        parse_python_json("-Infinity").unwrap(),
        PyJson::NonFinite(NonFinite::NegInfinity)
    );
    assert_eq!(
        parse_python_json("1e400").unwrap(),
        PyJson::NonFinite(NonFinite::PosInfinity)
    );
    assert_eq!(
        parse_python_json("-1e400").unwrap(),
        PyJson::NonFinite(NonFinite::NegInfinity)
    );

    // 2. Lone UTF-16 surrogate `\uD800` parses as a valid string with lone surrogate preserved.
    let surr = parse_python_json(r#"{"note":"\uD800"}"#).unwrap();
    let PyJson::String(s) = surr.get("note").unwrap() else {
        panic!("expected string");
    };
    assert!(s.has_lone_surrogate());
    assert_eq!(*s, PyString::Wtf16(vec![0xD800]));

    // 3. Nesting deeper than serde_json's 128 limit parses cleanly (depth 200).
    let deep_input = format!("{}1{}", "[".repeat(200), "]".repeat(200));
    let mut cur = parse_python_json(&deep_input).unwrap();
    for _ in 0..200 {
        let PyJson::Array(mut items) = cur else {
            panic!("expected array");
        };
        assert_eq!(items.len(), 1);
        cur = items.pop().unwrap();
    }
    assert_eq!(cur, PyJson::Int("1".into()));
}
