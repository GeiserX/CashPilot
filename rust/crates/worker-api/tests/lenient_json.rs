use cashpilot_worker_api::lenient_json::{NonFinite, PyJson, PyString, parse_python_json};
use sha2::{Digest, Sha256};

#[test]
fn section_7_item_52_accepts_nan_infinity_overflow_surrogates_deep_nesting_and_bigint() {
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

    // 4. Integer past u64::MAX preserves exact digits and hashes identically to Python's json.dumps.
    let big = "184467440737095516160000000001";
    let doc = parse_python_json(&format!(r#"{{"b":1,"a":{big}}}"#)).unwrap();
    let canonical = doc.to_canonical_json();
    let expected_canonical = format!(r#"{{"a":{big},"b":1}}"#);
    assert_eq!(canonical, expected_canonical);

    let mut hasher = Sha256::new();
    hasher.update(expected_canonical.as_bytes());
    let expected_hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(doc.probe_fingerprint(), expected_hex);
}
