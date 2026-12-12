//! Replay the public v1 corpus as rounds of independent provider jobs.

use cashpilot_collection_runtime::{
    Context, ErrorKind, Job, Output, Response, Runtime, State, Stream,
};
use cashpilot_collectors::PROVIDERS;
use serde::Deserialize;
use serde_json::Value;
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

impl From<Step> for Response {
    fn from(mut step: Step) -> Self {
        // Explicit JSON null is a body, unlike a missing response body.
        assert_eq!(step.body.len(), 1);
        let (json, text) = match (step.body.remove("json"), step.body.remove("text")) {
            (Some(json), None) => (json, None),
            (None, Some(Value::String(text))) => (Value::Null, Some(text)),
            _ => panic!("invalid recorded body"),
        };
        Self {
            method: step.method,
            path_suffix: step.path_suffix,
            status: step.status,
            final_path: step.final_path,
            json,
            text,
        }
    }
}

// Worker amounts use both integral and floating-point JSON representations.
#[derive(Debug, Deserialize, PartialEq)]
struct Node {
    node: String,
    #[serde(flatten)]
    amounts: BTreeMap<String, f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    state: State,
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
    fn verify(self, name: &str, currency: &str, actual: &Output) {
        let reading = self.state == State::Reading;
        assert_eq!(actual.state, self.state, "{name}");
        assert_eq!(actual.balance.is_some(), reading, "{name}");
        assert_eq!(actual.balance, self.balance, "{name}");
        assert_eq!(
            actual.currency.as_deref(),
            reading.then_some(currency),
            "{name}"
        );
        assert_eq!(actual.error_kind, self.error_kind, "{name}");
        assert_eq!(actual.error.trim().is_empty(), reading, "{name}");
        if let Some(fragment) = self.error_contains {
            assert!(actual.error.contains(&fragment), "{name}: {actual:?}");
        }
        assert_eq!(actual.warning, self.warning, "{name}");
        let nodes = actual.nodes.as_ref().map(|rows| {
            rows.iter()
                .map(|row| serde_json::from_value::<Node>(row.clone()).unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(nodes, self.nodes, "{name}");
        assert_eq!(actual.unlinked_devices, self.unlinked_devices, "{name}");
        assert_eq!(actual.payout_address, self.payout_address, "{name}");
        assert_eq!(actual.payout_threshold, self.payout_threshold, "{name}");
        assert_eq!(actual.hashrate, self.hashrate, "{name}");
    }
}

#[test]
fn collect_every_recorded_case_in_provider_batches() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compat/collectors/fixtures");
    let mut paths: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    let mut pending: BTreeSet<_> = PROVIDERS.iter().map(|p| p.slug).collect();
    let mut rounds: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut names = BTreeSet::new();
    for path in paths {
        let fixture: Fixture = serde_json::from_slice(&fs::read(&path).unwrap())
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(fixture.version, 1);
        assert_eq!(path.file_stem().unwrap(), fixture.slug.as_str());
        assert!(pending.remove(fixture.slug.as_str()));
        assert!(!fixture.cases.is_empty());
        let stream = Stream::new(&fixture.slug, &fixture.source, None).unwrap();
        let now = fixture.now_unix.unwrap_or(1_800_000_000);
        for (index, case) in fixture.cases.into_iter().enumerate() {
            let name = format!("{}/{}", fixture.slug, case.id);
            assert!(names.insert(name.clone()), "{name}");
            let job = Job {
                stream: stream.clone(),
                arguments: fixture.arguments.clone(),
                context: case.context,
                responses: case.responses.into_iter().map(Response::from).collect(),
            };
            let check = (
                name,
                stream.clone(),
                fixture.currency.clone(),
                case.expected,
            );
            rounds.entry((index, now)).or_default().push((job, check));
        }
    }
    assert!(pending.is_empty(), "missing providers {pending:?}");
    assert!(names.len() >= 126);
    for ((_, now), round) in rounds {
        // Fixture cases are independent, including those with explicit history.
        let mut runtime = Runtime::default();
        let (jobs, checks): (Vec<_>, Vec<_>) = round.into_iter().unzip();
        let batch = runtime.run_batch(now, jobs);
        assert_eq!(batch.observed_at, now);
        assert_eq!(batch.configured, checks.len());
        assert_eq!(batch.attempts.len(), checks.len());
        let mut readings = batch.readings();
        for (attempt, (name, stream, currency, expected)) in batch.attempts.iter().zip(checks) {
            assert_eq!(attempt.stream, stream, "{name}");
            let output = attempt
                .result
                .as_ref()
                .unwrap_or_else(|e| panic!("{name}: {e:?}"));
            expected.verify(&name, &currency, output);
            if output.state == State::Reading {
                assert_eq!(readings.next(), Some((&stream, output)), "{name}");
                let saved = runtime.last_good(&stream).unwrap();
                assert_eq!(saved.observed_at, now, "{name}");
                assert_eq!(&saved.output, output, "{name}");
            } else {
                assert_eq!(runtime.last_good(&stream), None, "{name}");
            }
        }
        assert_eq!(readings.next(), None);
    }
}
