//! Every `Evaluate` and `Decide` call of Go `internal/obligations/obligations_test.go`
//! at `9aeb83bc`, recorded with its inputs and Go's answer, replayed here.
//! The fixture was written by that test suite with a recorder around both calls;
//! a service's nil `Obligations` slice (Go `null`) is written as `[]`. That
//! suite loads no translations, so Go wrote the bare `go.obligations.*` key
//! where the app shows text; [`translated`] renders those keys in English with
//! the same parameters Go passes (`obligations.go:614-615, 713-715`).

use cashpilot_desktop_obligations::{
    Change, Evaluation, Facts, Key, Reading, Service, State, decide, evaluate, parse_day,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VReading {
    day: String,
    balance: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VFacts {
    readings: Option<Vec<VReading>>,
    balance: Option<f64>,
    currency: String,
    balance_usd: Option<f64>,
    minimum: Option<f64>,
    payouts: Option<Vec<String>>,
    collected: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct VState {
    slug: String,
    rule: String,
    anchor_at: String,
    anchor_censored: bool,
    done_for: String,
    done_at: String,
    snoozed_until: String,
    muted: bool,
}

#[derive(Deserialize)]
struct VEval {
    test: Option<String>,
    services: Option<Vec<Service>>,
    facts: Option<BTreeMap<String, VFacts>>,
    state: Option<Vec<VState>>,
    today: Option<String>,
    items: Value,
    muted: Value,
    anchors: Value,
}

#[derive(Deserialize)]
struct VDecide {
    test: String,
    service: Service,
    eval: VEval,
    row: VState,
    rule: String,
    action: String,
    occurrence: String,
    days: i64,
    today: String,
    err: String,
    change: Option<Value>,
}

#[derive(Deserialize)]
struct Vectors {
    evaluate: Vec<VEval>,
    decide: Vec<VDecide>,
}

fn vectors() -> Vectors {
    serde_json::from_str(include_str!("fixtures/go-obligations.json")).unwrap()
}

fn day(s: &str) -> chrono::NaiveDate {
    parse_day(s).unwrap_or_else(|| panic!("bad day {s}"))
}

fn facts(v: &VFacts) -> Facts {
    Facts {
        readings: v
            .readings
            .iter()
            .flatten()
            .map(|r| Reading {
                day: day(&r.day),
                balance: r.balance,
            })
            .collect(),
        balance: v.balance,
        currency: v.currency.clone(),
        balance_usd: v.balance_usd,
        minimum: v.minimum,
        payouts: v.payouts.iter().flatten().map(|p| day(p)).collect(),
        collected: v.collected,
    }
}

fn state(v: &VState) -> State {
    State {
        anchor_at: v.anchor_at.clone(),
        anchor_censored: v.anchor_censored,
        done_for: v.done_for.clone(),
        done_at: v.done_at.clone(),
        snoozed_until: v.snoozed_until.clone(),
        muted: v.muted,
    }
}

/// Go's answer with its untranslated keys rendered in English. Everything
/// else, numbers and `null` included, stays as Go wrote it.
fn translated(rows: &Value) -> Value {
    use cashpilot_desktop_app::i18n::t;
    let Some(rows) = rows.as_array() else {
        return rows.clone();
    };
    let rows = rows
        .iter()
        .cloned()
        .map(|mut row| {
            let name = row["name"].as_str().unwrap_or_default().to_owned();
            for field in ["title", "loss"] {
                if let Some(key) = row[field]
                    .as_str()
                    .filter(|k| k.starts_with("go.obligations."))
                {
                    let key = key.to_owned();
                    let params: &[(&str, &str)] = if key == "go.obligations.cashOut.title" {
                        &[("name", &name)]
                    } else {
                        &[]
                    };
                    row[field] = Value::String(t("en", &key, params));
                }
            }
            row
        })
        .collect();
    Value::Array(rows)
}

/// Anchors as Go encodes them: Go builds them with `append` on a nil slice
/// (`obligations.go`), so no anchors is `null`, never `[]`.
fn anchors_json(ev: &Evaluation) -> Value {
    if ev.anchors.is_empty() {
        return Value::Null;
    }
    ev.anchors
        .iter()
        .map(|a| json!({"Slug": a.slug, "Rule": a.rule, "At": a.at, "Censored": a.censored}))
        .collect()
}

fn eval_of(v: &VEval) -> Evaluation {
    let services = v.services.clone().unwrap_or_default();
    let facts: BTreeMap<String, Facts> = v
        .facts
        .iter()
        .flatten()
        .map(|(k, f)| (k.clone(), facts(f)))
        .collect();
    let st: BTreeMap<Key, State> = v
        .state
        .iter()
        .flatten()
        .map(|s| ((s.slug.clone(), s.rule.clone()), state(s)))
        .collect();
    evaluate(
        &services,
        &facts,
        &st,
        day(v.today.as_deref().unwrap()),
        "en",
    )
}

#[test]
fn evaluate_matches_every_go_vector() {
    let all = vectors().evaluate;
    assert!(all.len() > 40, "only {} vectors", all.len());
    for (i, v) in all.iter().enumerate() {
        let ev = eval_of(v);
        let name = v.test.as_deref().unwrap_or("?");
        assert_eq!(
            serde_json::to_value(&ev.items).unwrap(),
            translated(&v.items),
            "items, vector {i} ({name})"
        );
        assert_eq!(
            serde_json::to_value(&ev.muted).unwrap(),
            translated(&v.muted),
            "muted, vector {i} ({name})"
        );
        assert_eq!(anchors_json(&ev), v.anchors, "anchors, vector {i} ({name})");
    }
}

fn change_json(c: &Change) -> Value {
    json!({"DoneFor": c.done_for, "DoneAt": c.done_at, "SnoozedUntil": c.snoozed_until, "Muted": c.muted})
}

#[test]
fn decide_matches_every_go_vector() {
    let all = vectors().decide;
    assert!(!all.is_empty());
    for (i, v) in all.iter().enumerate() {
        // Decide reads only the items of the evaluation it is given.
        let items = serde_json::from_value(v.eval.items.clone()).unwrap();
        let ev = Evaluation {
            items,
            ..Default::default()
        };
        let got = decide(
            &v.service,
            &ev,
            &state(&v.row),
            &v.rule,
            &v.action,
            &v.occurrence,
            v.days,
            day(&v.today),
        );
        match (&got, &v.change) {
            (Ok(c), Some(want)) => assert_eq!(&change_json(c), want, "vector {i} ({})", v.test),
            (Err(e), None) => assert_eq!(*e, v.err, "vector {i} ({})", v.test),
            _ => panic!(
                "vector {i} ({}): got {got:?}, Go said err {:?}",
                v.test, v.err
            ),
        }
    }
}
