//! Pin the intended readings independently of the legacy Go decoder.
use cashpilot_collectors::{Context, ErrorKind, Input, Output, Response, State, parse};
use serde_json::{Value, json};

fn collect(slug: &str, path: &str, body: Value) -> Output {
    let response = Response {
        method: "GET".into(),
        path_suffix: path.into(),
        status: 200,
        json: Value::Null,
        text: Some(body.to_string()),
        final_path: None,
    };
    parse(
        slug,
        Input::new(json!({}), None, Context::default(), vec![response]),
    )
    .unwrap()
}

fn assert_unusable(output: Output) {
    assert_eq!(output.state, State::Error);
    assert_eq!(output.error_kind, Some(ErrorKind::Shape));
    assert_eq!(output.balance, None);
    assert_eq!(output.currency, None);
}

fn assert_zero(output: Output) {
    assert_eq!(output.state, State::Reading);
    assert_eq!(output.balance, Some(0.0));
    assert_eq!(output.currency.as_deref(), Some("USD"));
    assert_eq!(output.error_kind, None);
}

#[test]
fn earnfm_requires_total_balance() {
    let read = |data| collect("earnfm", "/view_balance", json!({"data": data}));
    assert_unusable(read(json!({"balance": 5})));
    assert_zero(read(json!({"totalBalance": 0})));
}

#[test]
fn honeygain_requires_usd_cents() {
    let read = |payout| {
        collect(
            "honeygain",
            "/users/balances",
            json!({"data": {"payout": payout}}),
        )
    };
    assert_unusable(read(json!({"cents": 360})));
    assert_zero(read(json!({"usd_cents": 0})));
}

#[test]
fn repocket_rejects_null_credits() {
    let read = |cents| {
        collect(
            "repocket",
            "/reports/current",
            json!({"centsCredited": cents}),
        )
    };
    assert_unusable(read(Value::Null));
    assert_zero(read(json!(0)));
}

#[test]
fn traffmonetizer_accepts_decimal_zero() {
    let read = |balance| {
        collect(
            "traffmonetizer",
            "/get_balance",
            json!({"data": {"balance": balance}}),
        )
    };
    for zero in [json!("0.0"), json!("0"), json!(0)] {
        assert_zero(read(zero));
    }
    assert_unusable(read(json!("unavailable")));
}
