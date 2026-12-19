use std::time::{Duration, Instant};

use cashpilot_worker_api::lenient_json::{
    MAX_INT_STR_DIGITS, NonFinite, PyJson, PyString, parse_python_json,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct FixtureRow {
    name: String,
    input: String,
    #[serde(default)]
    canonical: Option<String>,
    #[serde(default)]
    fingerprint: Option<String>,
    #[serde(default)]
    error_class: Option<String>,
}

#[test]
fn cpython_fixtures_match_canonical_json_and_16_char_fingerprint() {
    let raw = include_str!("fixtures/lenient_json_python.json");
    let rows: Vec<FixtureRow> = serde_json::from_str(raw).expect("parse fixture json");
    assert!(rows.len() >= 40, "expected full CPython fixture table");

    let mut error_rows = 0usize;
    for row in rows {
        if let Some(error_class) = row.error_class {
            error_rows += 1;
            let err = parse_python_json(&row.input).unwrap_err();
            assert!(
                !error_class.is_empty(),
                "case {}: missing CPython error class",
                row.name
            );
            assert!(
                !err.message.is_empty(),
                "case {}: empty error message for CPython {error_class}",
                row.name
            );
            continue;
        }
        let expected_canonical = row
            .canonical
            .as_deref()
            .unwrap_or_else(|| panic!("case {} missing canonical", row.name));
        let expected_fp = row
            .fingerprint
            .as_deref()
            .unwrap_or_else(|| panic!("case {} missing fingerprint", row.name));

        let parsed = parse_python_json(&row.input)
            .unwrap_or_else(|e| panic!("case {} failed to parse {:?}: {e}", row.name, row.input));
        let got_canonical = parsed.to_canonical_json();
        assert_eq!(
            got_canonical, expected_canonical,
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
            got_fp, expected_fp,
            "case {}: fingerprint mismatch for input {:?}",
            row.name, row.input
        );
    }
    assert!(
        error_rows >= 3,
        "expected CPython error fixture cases, found {error_rows}"
    );
}

#[test]
fn large_string_parses_in_linear_time() {
    // 256 KB check first so any quadratic regression fails quickly instead of stalling.
    let small_len = 256 * 1024;
    let small_input = format!("\"{}\"", "a".repeat(small_len));
    let t0 = Instant::now();
    let parsed_small = parse_python_json(&small_input).unwrap();
    let small_elapsed = t0.elapsed();
    assert_eq!(
        parsed_small,
        PyJson::String(PyString::Utf8("a".repeat(small_len)))
    );
    assert!(
        small_elapsed < Duration::from_millis(500),
        "256 KB string took {small_elapsed:?} (looks quadratic)"
    );

    // 4 MB string (both pure UTF-8 and Wtf16-promoted after a leading lone surrogate)
    // must parse in well under 1 s.
    let big_len = 4 * 1024 * 1024;
    let big_input = format!("\"{}\"", "a".repeat(big_len));
    let t1 = Instant::now();
    let parsed_big = parse_python_json(&big_input).unwrap();
    let big_elapsed = t1.elapsed();
    let PyJson::String(PyString::Utf8(s)) = parsed_big else {
        panic!("expected utf8 string");
    };
    assert_eq!(s.len(), big_len);
    assert!(
        big_elapsed < Duration::from_secs(1),
        "4 MB UTF-8 string took {big_elapsed:?}"
    );

    // Wtf16 path after a lone surrogate must also stay linear (not quadratic).
    let wtf_len = 256 * 1024;
    let wtf_input = format!(r#""\uD800{}""#, "b".repeat(wtf_len));
    let t2 = Instant::now();
    let parsed_wtf = parse_python_json(&wtf_input).unwrap();
    let wtf_elapsed = t2.elapsed();
    let PyJson::String(PyString::Wtf16(units)) = parsed_wtf else {
        panic!("expected wtf16 string");
    };
    assert_eq!(units.len(), 1 + wtf_len);
    assert!(
        wtf_elapsed < Duration::from_millis(500),
        "256 KB Wtf16 string took {wtf_elapsed:?} (looks quadratic)"
    );
}

#[test]
fn rejects_signed_unicode_escape_and_over_4300_digit_integers() {
    assert!(parse_python_json(r#""\u+041""#).is_err());
    assert!(parse_python_json(r#""\u-041""#).is_err());

    let exact_limit = "9".repeat(MAX_INT_STR_DIGITS);
    assert!(parse_python_json(&exact_limit).is_ok());
    assert!(parse_python_json(&format!("-{exact_limit}")).is_ok());

    let over_limit = "9".repeat(MAX_INT_STR_DIGITS + 1);
    let err = parse_python_json(&over_limit).unwrap_err();
    assert!(err.message.contains("4300"), "{err}");
    assert!(parse_python_json(&format!("-{over_limit}")).is_err());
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
