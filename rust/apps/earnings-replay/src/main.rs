//! Replay one synthetic provider against the in-memory earnings ledger.
#![forbid(unsafe_code)]

use cashpilot_earnings::{Day, Error, Figures, Ledger, Reading, Scope, Selection, Stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, io};

const PLATFORM: &str = "grass";
const OWNER: u64 = 7;
// Input days are relative to the Python process's UTC date.
const TODAY: Day = 0;
const NOW: i64 = TODAY * 86400;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    source: String,
    account_id: Option<String>,
    day: Day,
    balance: f64,
    currency: String,
    earned: Option<f64>,
    fx_rate_usd: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    #[serde(default)]
    mapping: bool,
    rows: Vec<Row>,
    late: Vec<Row>,
    scope: Option<String>,
    unit: String,
}

#[derive(Default)]
struct Replay {
    ledger: Ledger,
    streams: BTreeSet<Stream>,
}

impl Replay {
    fn insert(&mut self, rows: Vec<Row>) {
        for row in rows {
            let stream = Stream::new(PLATFORM, &row.source, row.account_id.as_deref()).unwrap();
            self.ledger
                .upsert(
                    &stream,
                    Reading {
                        day: row.day,
                        balance: row.balance,
                        currency: row.currency,
                        earned: row.earned,
                        fx_rate_usd: row.fx_rate_usd,
                    },
                )
                .unwrap();
            self.streams.insert(stream);
        }
    }

    fn snapshot(&self, unit: &str) -> Value {
        let report = self.ledger.report(PLATFORM, TODAY);
        let mut raw = Vec::new();
        for stream in &self.streams {
            for row in self.ledger.raw(stream) {
                raw.push(json!([
                    stream.source(),
                    stream.account_id(),
                    row.day,
                    row.balance,
                    row.currency,
                    row.earned,
                    row.fx_rate_usd
                ]));
            }
        }
        let mut history = Vec::new();
        for (day, figures) in &report.days {
            for (currency, balance) in &figures.balances {
                history.push(json!([day, currency, balance]));
            }
        }
        let services: Vec<_> = report
            .total
            .balances
            .iter()
            .map(|(currency, balance)| {
                json!([
                    currency,
                    balance,
                    report.previous[currency],
                    report.largest[currency]
                ])
            })
            .collect();
        let steps: Vec<_> = report
            .steps
            .iter()
            .map(|s| json!([s.day, s.since, s.currency, s.amount, s.closing_rate_usd]))
            .collect();
        let daily_usd = |day: Day| {
            report
                .days
                .get(&day)
                .and_then(|f| f.accrued_usd)
                .unwrap_or_default()
        };
        let chart: Vec<_> = (TODAY - 4..=TODAY).map(daily_usd).collect();
        json!({
            "raw": raw,
            "latest": report.latest(None),
            "latest_usd": report.latest(Some("USD")),
            "dashboard_usd": report.latest(Some("USD")).unwrap_or_default(),
            "today_usd": daily_usd(TODAY),
            "chart_usd": chart,
            "accrued_usd": report.total.accrued_usd,
            "history": history,
            "services": services,
            "daily_rate": report.daily_rate(unit, TODAY - 30),
            "steps": steps,
        })
    }

    fn review(&mut self, scope: &str, unit: &str, output: &mut Value) {
        let selection = Selection {
            streams: self.streams.iter().cloned().collect(),
            scope: match scope {
                "history" => Scope::History,
                "future" => Scope::Future,
                _ => panic!("unknown scope"),
            },
        };
        let preview = self.ledger.preview(OWNER, NOW, &selection).unwrap();
        let review = preview.review();
        let changes: Vec<_> = review.changes.iter().map(|change| {
            json!({"day": change.day, "before": figures(&change.before), "after": figures(&change.after)})
        }).collect();
        output["review"] = json!({
            "effective": review.effective_day,
            "before": figures(&review.before),
            "after": figures(&review.after),
            "changes": changes,
        });
        output["previewed"] = self.snapshot(unit);
        assert_eq!(
            self.ledger.confirm(&preview, OWNER, NOW, &selection, false),
            Err(Error::NotApproved)
        );
        assert_eq!(
            self.ledger
                .confirm(&preview, OWNER + 1, NOW, &selection, true),
            Err(Error::StalePreview)
        );
        assert!(
            self.streams
                .iter()
                .all(|s| self.ledger.group(s, TODAY + 1).is_none())
        );
        output["refused"] = self.snapshot(unit);
        self.ledger
            .confirm(&preview, OWNER, NOW, &selection, true)
            .unwrap();
        assert_eq!(
            self.ledger.confirm(&preview, OWNER, NOW, &selection, true),
            Err(Error::StalePreview)
        );
        let group = self.ledger.group(&selection.streams[0], TODAY + 1).unwrap();
        assert!(
            self.streams
                .iter()
                .all(|s| self.ledger.group(s, TODAY + 1) == Some(group))
        );
        output["approved"] = self.snapshot(unit);
    }
}

fn figures(f: &Figures) -> Value {
    let unpriced = if f.unpriced { vec![PLATFORM] } else { vec![] };
    json!({
        "balances": f.balances,
        "accrued_native": f.accrued_native,
        "accrued_usd": f.accrued_usd.unwrap_or_default(),
        "unpriced": unpriced,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Case {
        mapping,
        rows,
        late,
        scope,
        unit,
    } = serde_json::from_reader(io::stdin().lock())?;
    let mut replay = Replay {
        ledger: if mapping {
            Ledger::account_mapping()
        } else {
            Ledger::default()
        },
        ..Default::default()
    };
    replay.insert(rows);
    let mut output = json!({"initial": replay.snapshot(&unit)});
    if let Some(scope) = scope {
        replay.review(&scope, &unit, &mut output);
    }
    if !late.is_empty() {
        replay.insert(late);
        output["imported"] = replay.snapshot(&unit);
    }
    serde_json::to_writer(io::stdout().lock(), &output)?;
    Ok(())
}
