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
    // Warm up allocator and parser caches before timing.
    let _ = parse_python_json(&format!(r#""\uD800{}""#, "w".repeat(16 * 1024))).unwrap();

    // Compare 256 KiB against 2 MiB (8x size ratio). Linear parsing scales ~8x;
    // quadratic per-character tail checks scale ~64x. Allow up to 3x the size ratio (24x)
    // to absorb CI scheduling jitter while reliably catching O(N^2) regressions.
    let small_len = 256 * 1024;
    let large_len = 2 * 1024 * 1024;
    let size_ratio = (large_len / small_len) as u32;
    let max_factor = size_ratio * 3;
    // Floor absorbs a single OS scheduling quantum (e.g. 15.6 ms on Windows runners)
    // when the 256 KiB baseline finishes in sub-millisecond time, while still catching
    // O(N^2) regressions (~64x scaling).
    let floor = Duration::from_millis(5);

    // 1. Pure UTF-8 path (take best of 3 runs to filter out single-run VM preemption).
    let utf8_small_input = format!("\"{}\"", "a".repeat(small_len));
    let mut utf8_small_elapsed = Duration::MAX;
    for _ in 0..3 {
        let t0 = Instant::now();
        let parsed_small = parse_python_json(&utf8_small_input).unwrap();
        utf8_small_elapsed = utf8_small_elapsed.min(t0.elapsed());
        let PyJson::String(PyString::Utf8(s)) = &parsed_small else {
            panic!("expected utf8 string");
        };
        assert_eq!(s.len(), small_len);
    }

    let utf8_large_input = format!("\"{}\"", "a".repeat(large_len));
    let mut utf8_large_elapsed = Duration::MAX;
    for _ in 0..3 {
        let t1 = Instant::now();
        let parsed_large = parse_python_json(&utf8_large_input).unwrap();
        utf8_large_elapsed = utf8_large_elapsed.min(t1.elapsed());
        let PyJson::String(PyString::Utf8(s)) = &parsed_large else {
            panic!("expected utf8 string");
        };
        assert_eq!(s.len(), large_len);
    }

    let utf8_limit = utf8_small_elapsed.max(floor) * max_factor;
    assert!(
        utf8_large_elapsed <= utf8_limit,
        "UTF-8 string scaling looks super-linear: 256 KiB took {utf8_small_elapsed:?}, \
         2 MiB took {utf8_large_elapsed:?} (limit {utf8_limit:?} = {max_factor}x)"
    );

    // 2. Wtf16 path after a leading lone surrogate (best of 3 runs, like the UTF-8 path).
    let wtf_small_input = format!(r#""\uD800{}""#, "b".repeat(small_len));
    let mut wtf_small_elapsed = Duration::MAX;
    for _ in 0..3 {
        let t2 = Instant::now();
        let parsed_wtf_small = parse_python_json(&wtf_small_input).unwrap();
        wtf_small_elapsed = wtf_small_elapsed.min(t2.elapsed());
        let PyJson::String(PyString::Wtf16(units)) = &parsed_wtf_small else {
            panic!("expected wtf16 string");
        };
        assert_eq!(units.len(), 1 + small_len);
    }

    let wtf_large_input = format!(r#""\uD800{}""#, "b".repeat(large_len));
    let mut wtf_large_elapsed = Duration::MAX;
    for _ in 0..3 {
        let t3 = Instant::now();
        let parsed_wtf_large = parse_python_json(&wtf_large_input).unwrap();
        wtf_large_elapsed = wtf_large_elapsed.min(t3.elapsed());
        let PyJson::String(PyString::Wtf16(units)) = &parsed_wtf_large else {
            panic!("expected wtf16 string");
        };
        assert_eq!(units.len(), 1 + large_len);
    }

    let wtf_limit = wtf_small_elapsed.max(floor) * max_factor;
    assert!(
        wtf_large_elapsed <= wtf_limit,
        "Wtf16 string scaling looks super-linear: 256 KiB took {wtf_small_elapsed:?}, \
         2 MiB took {wtf_large_elapsed:?} (limit {wtf_limit:?} = {max_factor}x)"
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
        let next = match &mut cur {
            PyJson::Array(items) => {
                assert_eq!(items.len(), 1);
                items.pop().unwrap()
            }
            _ => panic!("expected array"),
        };
        cur = next;
    }
    assert_eq!(cur, PyJson::Int("1".into()));
}

#[test]
fn deeply_nested_values_drop_without_recursing() {
    let depth = 100_000;
    let input = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    let value = parse_python_json(&input).unwrap();
    drop(value);
}

#[test]
fn float_canonicalization_uses_cpython_shortest_digits() {
    let cases = [
        ("1.2345678901234567", "1.2345678901234567"),
        ("0.00001", "1e-05"),
        ("0.0001", "0.0001"),
        ("1000000000000000.0", "1000000000000000.0"),
        ("1e16", "1e+16"),
        ("1.23e20", "1.23e+20"),
        ("-0.0", "-0.0"),
        // An exact tie between two 17-digit strings: CPython rounds half to even.
        ("1658206780088562.25", "1658206780088562.2"),
        ("9007199254740992.0", "9007199254740992.0"),
        ("1e22", "1e+22"),
        ("5e-324", "5e-324"),
        ("0.30000000000000004", "0.30000000000000004"),
    ];
    for (input, expected) in cases {
        assert_eq!(
            parse_python_json(input).unwrap().to_canonical_json(),
            expected,
            "{input}"
        );
    }
}

/// CPython 3.13 and later report a trailing comma at the comma itself (offsets from
/// `json.loads` on CPython 3.15).
#[test]
fn trailing_commas_are_reported_at_the_comma() {
    for (input, offset) in [
        ("[1,]", 2),
        (r#"{"a":1 , }"#, 7),
        ("[1,  ]", 2),
        ("[[1],\n]", 4),
    ] {
        let err = parse_python_json(input).expect_err(input);
        assert_eq!(err.offset, offset, "{input}");
    }
}
