use cashpilot_collectors::{
    Context, ErrorKind, Input, Output, PROVIDERS, Response, State, number, parse,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    version: u32,
    slug: String,
    source: String,
    currency: String,
    arguments: Value,
    now_unix: Option<i64>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    #[serde(default)]
    context: Context,
    responses: Vec<Step>,
    expected: Expected,
}

#[derive(Deserialize)]
struct Step {
    method: String,
    path_suffix: String,
    status: u16,
    final_path: Option<String>,
    #[serde(flatten)]
    body: BTreeMap<String, Value>,
}

impl Step {
    fn response(mut self, name: &str) -> Response {
        // Keep an explicit JSON null distinct from a missing body.
        assert_eq!(self.body.len(), 1, "{name}: expected one response body");
        let (json, text) = match self.body.remove("json") {
            Some(json) => (json, None),
            None => match self.body.remove("text") {
                Some(Value::String(text)) => (Value::Null, Some(text)),
                _ => panic!("{name}: invalid response body"),
            },
        };
        Response {
            method: self.method,
            path_suffix: self.path_suffix,
            status: self.status,
            final_path: self.final_path,
            json,
            text,
        }
    }
}

// Worker reports use both integer and decimal JSON literals for amounts.
// Compare the numeric values and retain every key, including optional fees.
#[derive(Debug, Deserialize, PartialEq)]
struct Node {
    node: String,
    balance: f64,
    lifetime: f64,
    #[serde(flatten)]
    extra: BTreeMap<String, f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    state: State,
    // Version 1 requires the key, including for null balances.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    balance: Option<f64>,
    error_kind: Option<ErrorKind>,
    error_contains: Option<String>,
    #[serde(default)]
    warning: bool,
    nodes: Option<Vec<Node>>,
    unlinked_devices: Option<Vec<String>>,
    payout_address: Option<String>,
    payout_threshold: Option<f64>,
    hashrate: Option<f64>,
}

impl Expected {
    fn check(self, name: &str, currency: &str, actual: Output) {
        let reading = self.state == State::Reading;
        assert_eq!(
            reading,
            self.balance.is_some(),
            "{name}: invalid expected balance"
        );
        assert_eq!(
            reading,
            actual.error.trim().is_empty(),
            "{name}: {actual:?}"
        );
        if let Some(fragment) = self.error_contains {
            assert!(
                actual.error.contains(&fragment),
                "{name}: missing {fragment:?} in {actual:?}"
            );
        }
        // Compare every field exactly after provider conversion. An absolute
        // epsilon could turn a one-piconero reading into a known zero.
        assert_eq!(actual.state, self.state, "{name}: {actual:?}");
        assert_eq!(actual.balance, self.balance, "{name}: balance");
        assert_eq!(
            actual.currency.as_deref(),
            reading.then_some(currency),
            "{name}: currency"
        );
        assert_eq!(actual.error_kind, self.error_kind, "{name}: error kind");
        assert_eq!(actual.warning, self.warning, "{name}: warning");
        let nodes: Option<Vec<Node>> = actual.nodes.map(|values| {
            values
                .into_iter()
                .map(|node| {
                    serde_json::from_value(node)
                        .unwrap_or_else(|error| panic!("{name}: invalid node: {error}"))
                })
                .collect()
        });
        assert_eq!(nodes, self.nodes, "{name}: nodes");
        assert_eq!(
            actual.unlinked_devices, self.unlinked_devices,
            "{name}: unlinked devices"
        );
        assert_eq!(
            actual.payout_address, self.payout_address,
            "{name}: payout address"
        );
        assert_eq!(
            actual.payout_threshold, self.payout_threshold,
            "{name}: payout threshold"
        );
        assert_eq!(actual.hashrate, self.hashrate, "{name}: hashrate");
    }
}

#[test]
fn replay_all_collectors() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compat/collectors/fixtures");
    let mut paths = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect::<Vec<_>>();
    paths.sort();
    let mut pending = PROVIDERS
        .iter()
        .map(|provider| provider.slug)
        .collect::<BTreeSet<_>>();
    assert!(!pending.is_empty());
    assert_eq!(
        pending.len(),
        PROVIDERS.len(),
        "duplicate collector registration"
    );
    for path in paths {
        let data = fs::read_to_string(&path).unwrap();
        let fixture: Fixture = serde_json::from_str(&data)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let slug = fixture.slug.as_str();
        assert_eq!(fixture.version, 1, "{slug}: unsupported fixture version");
        assert_eq!(path.file_stem().unwrap(), slug, "{}", path.display());
        assert!(
            pending.remove(slug),
            "unknown or duplicate collector {slug}"
        );
        assert_eq!(
            fixture.source,
            if slug == "vast-ai" { "desktop" } else { "web" },
            "{slug}: source"
        );
        assert!(fixture.arguments.is_object(), "{slug}: invalid arguments");
        // Retain the minimum coverage enforced by the reference checker.
        let cases = &fixture.cases;
        assert!(
            cases.iter().any(|case| case.expected.balance == Some(0.0))
                && cases
                    .iter()
                    .any(|case| case.expected.balance.is_some_and(|amount| amount > 0.0))
                && cases.iter().any(|case| case.expected.state == State::Error),
            "{slug}: expected positive, zero and error cases"
        );
        assert_eq!(
            cases
                .iter()
                .any(|case| case.expected.state == State::Unknown),
            matches!(
                slug,
                "2miners-etc"
                    | "herominers-kas"
                    | "herominers-prl"
                    | "herominers-quantus"
                    | "ocean"
                    | "supportxmr"
                    | "unmineable"
            ),
            "{slug}: unseen address coverage"
        );
        let mut ids = BTreeSet::new();
        for case in fixture.cases {
            let name = format!("{slug}/{}", case.id);
            assert!(
                !case.id.is_empty() && ids.insert(case.id),
                "{name}: invalid or duplicate id"
            );
            let responses = case
                .responses
                .into_iter()
                .map(|step| step.response(&name))
                .collect();
            let input = Input::new(
                fixture.arguments.clone(),
                fixture.now_unix,
                case.context,
                responses,
            );
            let actual = parse(slug, input).unwrap_or_else(|error| panic!("{name}: {error}"));
            case.expected.check(&name, &fixture.currency, actual);
        }
    }
    assert!(pending.is_empty(), "missing fixtures for {pending:?}");
}

#[test]
fn reject_invalid_dispatch_and_response_sequences() {
    let input = |responses| Input::new(json!({}), None, Context::default(), responses);
    let step = |method: &str, path: &str| Response {
        method: method.into(),
        path_suffix: path.into(),
        status: 200,
        json: json!({"centsCredited": 0}),
        text: None,
        final_path: None,
    };
    let path = "/reports/current";
    assert!(parse("unrecognized", input(vec![])).is_err());
    assert!(parse("repocket", input(vec![])).is_err());
    assert!(parse("repocket", input(vec![step("POST", path)])).is_err());
    assert!(parse("repocket", input(vec![step("GET", "/other")])).is_err());
    assert!(
        parse(
            "repocket",
            input(vec![step("GET", path), step("GET", path)])
        )
        .is_err()
    );
}

#[test]
fn numbers_preserve_small_values_and_reject_nonfinite_input() {
    assert_eq!(number(&json!("0.000000000001")), Some(1e-12));
    assert_eq!(number(&json!(0)), Some(0.0));
    for invalid in [Value::Null, json!(false), json!("NaN"), json!("1e999")] {
        assert_eq!(number(&invalid), None);
    }
    assert_eq!(
        Output::reading(f64::INFINITY).error_kind,
        Some(ErrorKind::Shape)
    );
}
