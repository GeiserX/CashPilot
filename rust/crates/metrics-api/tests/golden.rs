//! Golden check against 3.x: the `.prom` files are what app/metrics.py at
//! 1e104ddb (prometheus-client 0.26.0) renders for `golden_inputs.json`,
//! produced by `tests/server_reference.py`. Regenerate them with:
//! `python -IB tests/server_reference.py <checkout> < tests/golden_inputs.json`.
use cashpilot_metrics_api::exposition;
use serde_json::Value;

#[test]
fn exposition_matches_the_3x_output_byte_for_byte() {
    let inputs: Vec<Value> =
        serde_json::from_str(include_str!("golden_inputs.json")).expect("inputs");
    let expected = [
        include_str!("golden_empty.prom"),
        include_str!("golden_populated.prom"),
    ];
    assert_eq!(inputs.len(), expected.len());
    for (input, golden) in inputs.iter().zip(expected) {
        let ours = exposition(input);
        assert_eq!(ours, golden, "rust exposition differs from 3.x for {input}");
    }
    // Every 3.x family is present, even with an empty store.
    let families = expected[0]
        .lines()
        .filter(|l| l.starts_with("# TYPE ") && !l.contains("_created "))
        .count();
    assert_eq!(families, 36);
}
