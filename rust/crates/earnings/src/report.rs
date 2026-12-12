use std::cmp::Reverse;
use std::collections::BTreeMap;

use super::{Close, Day, Group, Provider, Reading, Rules, Stream};

pub type Amounts = BTreeMap<String, f64>;

#[derive(Clone, Copy)]
pub(super) enum PricingGaps {
    All,
    Monetary,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Figures {
    pub balances: Amounts,
    pub accrued_native: Amounts,
    /// None when there was no pair of comparable, priced readings.
    pub accrued_usd: Option<f64>,
    pub unpriced: bool,
}

impl Figures {
    fn accrue(&mut self, step: &Step) {
        *self
            .accrued_native
            .entry(step.currency.clone())
            .or_default() += step.amount;
        if let Some(usd) = step.usd {
            *self.accrued_usd.get_or_insert(0.0) += usd;
        }
    }
}

/// Native gain between two comparable closes. A price gap affects USD only.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub since: Day,
    pub day: Day,
    pub currency: String,
    pub amount: f64,
    /// USD per native unit at the close, even if the opening quote was absent.
    pub closing_rate_usd: Option<f64>,
    pub usd: Option<f64>,
}

/// Recorded value of the selected current accounts for one native unit.
/// A missing quote on a sibling account does not erase the known subtotal.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RecordedValue {
    pub priced_usd: Option<f64>,
    pub missing_quote: bool,
    /// Used for a fully priced zero balance, where a weighted mean is undefined.
    pub maximum_rate: Option<f64>,
}

impl RecordedValue {
    fn add(&mut self, row: &Reading) {
        let value = row.rate().map(|price| {
            self.maximum_rate = Some(self.maximum_rate.map_or(price, |rate| rate.max(price)));
            row.balance * price
        });
        if let Some(usd) = value.filter(|v| v.is_finite()) {
            *self.priced_usd.get_or_insert(0.0) += usd;
        } else {
            self.missing_quote = true;
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    /// Current holdings and all accruals up to the requested day.
    pub total: Figures,
    /// Each day's observed balances and gains, with no forward filling.
    pub days: BTreeMap<Day, Figures>,
    /// Number of current logical holdings, including zeros in every currency.
    pub account_count: usize,
    /// Prior balances of current holdings with a comparable predecessor.
    pub previous: Amounts,
    /// Signed balance changes. Opening holdings and currency switches add zero.
    pub delta: Amounts,
    /// A threshold must be reachable by an individual account.
    pub largest: Amounts,
    /// Positive native steps for income export, excluding non-monetary points.
    pub steps: Vec<Step>,
    projection: Vec<Step>,
    recorded: BTreeMap<String, RecordedValue>,
    latest_days: BTreeMap<String, Day>,
}

impl Report {
    /// Only current winning closes contribute. No historical prices are carried forward.
    pub fn recorded_value(&self, currency: &str) -> Option<RecordedValue> {
        self.recorded.get(&currency.to_ascii_uppercase()).copied()
    }

    /// Latest date contributing to a current holding in the requested unit.
    /// Newer historical entries can belong to retired or switched accounts.
    pub fn latest_day(&self, currency: &str) -> Option<Day> {
        self.latest_days
            .get(&currency.to_ascii_uppercase())
            .copied()
    }

    /// Filter only after selecting each account's latest reading.
    pub fn latest(&self, currency: Option<&str>) -> Option<f64> {
        let balances = &self.total.balances;
        match currency {
            Some(unit) => balances.get(&unit.to_ascii_uppercase()).copied(),
            None if balances.len() == 1 => balances.values().next().copied(),
            None => None,
        }
    }

    /// Use elapsed calendar days and exclude gains crossing the start of the window.
    pub fn daily_rate(&self, unit: &str, since: Day) -> Option<f64> {
        let unit = unit.to_ascii_uppercase();
        let mut days = self
            .days
            .range(since..)
            .filter(|(_, day)| day.balances.contains_key(&unit))
            .map(|(&day, _)| day);
        let first = days.next()?;
        days.next()?;
        let last = days.next_back()?;
        let gains: f64 = self
            .projection
            .iter()
            .filter(|s| s.currency == unit && s.since >= first)
            .map(|s| s.amount)
            .sum();
        Some(gains / last.abs_diff(first) as f64)
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum Series<'a> {
    // The legacy dashboard showed one platform balance. Untagged accruals
    // still have independent source baselines until an explicit decision.
    LegacyBalance,
    Local(&'a Stream),
    Linked(Group),
}

fn series<'a>(rules: &Rules, stream: &'a Stream, day: Day, balances: bool) -> Series<'a> {
    match rules.group(stream, day) {
        Some(group) => Series::Linked(group),
        None if balances && stream.account_id.is_none() => Series::LegacyBalance,
        None => Series::Local(stream),
    }
}

#[derive(Clone, Copy)]
struct Pick<'a> {
    stream: &'a Stream,
    close: &'a Close,
}

type Winners<'a> = BTreeMap<Series<'a>, Pick<'a>>;
type Days<'a> = BTreeMap<Day, Winners<'a>>;

fn choose<'a>(winners: &mut Winners<'a>, key: Series<'a>, pick: Pick<'a>, account_mapping: bool) {
    // On the server, the last inserted legacy row wins even over a counter.
    // Explicit groups always prefer the server, then a cumulative counter.
    let last_id_wins = account_mapping && key == Series::LegacyBalance;
    let rank = |p: Pick<'a>| {
        (
            p.close.reading.day,
            !last_id_wins && p.stream.source == "server",
            !last_id_wins && p.close.reading.earned.is_some(),
            if key == Series::LegacyBalance {
                p.close.ordinal
            } else {
                0
            },
            Reverse(p.stream),
        )
    };
    let winner = winners.entry(key).or_insert(pick);
    if rank(pick) > rank(*winner) {
        *winner = pick;
    }
}

impl Provider {
    fn daily<'a>(
        &'a self,
        rules: &Rules,
        through: Day,
        balances: bool,
        account_mapping: bool,
    ) -> Days<'a> {
        let mut days = Days::new();
        for (stream, history) in &self.streams {
            for (&day, close) in history.closes.range(..=through) {
                let key = series(rules, stream, day, balances);
                choose(
                    days.entry(day).or_default(),
                    key,
                    Pick { stream, close },
                    account_mapping,
                );
            }
        }
        days
    }

    fn current<'a>(&'a self, rules: &Rules, through: Day, account_mapping: bool) -> Winners<'a> {
        let mut tagged = BTreeMap::new();
        let mut latest = Vec::new();
        for (stream, history) in &self.streams {
            let Some((&day, close)) = history.closes.range(..=through).next_back() else {
                continue;
            };
            if stream.account_id.is_some() {
                let newest = tagged.entry(&stream.source).or_insert(day);
                *newest = (*newest).max(day);
            }
            if !history.retired {
                latest.push(Pick { stream, close });
            }
        }
        let mut winners = Winners::new();
        for pick in latest {
            // A source that began sending IDs has not gained a second
            // holding just because its earlier unassigned history survived.
            if pick.stream.account_id.is_none()
                && tagged
                    .get(&pick.stream.source)
                    .is_some_and(|&day| day >= pick.close.reading.day)
            {
                continue;
            }
            let key = series(rules, pick.stream, through, true);
            choose(&mut winners, key, pick, account_mapping);
        }
        winners
    }

    pub(super) fn report(
        &self,
        rules: &Rules,
        through: Day,
        account_mapping: bool,
        gaps: PricingGaps,
    ) -> Report {
        let mut report = Report::default();
        let balances = self.daily(rules, through, true, account_mapping);
        let history = walk(&balances, rules, true, |pick, step| {
            let row = &pick.close.reading;
            let day = report.days.entry(row.day).or_default();
            *day.balances.entry(row.currency.clone()).or_default() += row.balance;
            if let Some(step) = step {
                report.projection.push(step);
            }
        });
        let current = self.current(rules, through, account_mapping);
        report.account_count = current.len();
        for (key, pick) in current {
            let row = &pick.close.reading;
            *report
                .total
                .balances
                .entry(row.currency.clone())
                .or_default() += row.balance;
            report
                .recorded
                .entry(row.currency.clone())
                .or_default()
                .add(row);
            // A retired observer may have won this day in history. Look up
            // the logical series, independent of the current observer's ID.
            let previous = report.previous.entry(row.currency.clone()).or_default();
            let delta = report.delta.entry(row.currency.clone()).or_default();
            let same = history.before(key, row.day);
            let prior = same.or_else(|| history.opening(rules, pick, through, true));
            if let Some(old) = prior.filter(|old| old.row.currency == row.currency) {
                if account_mapping || same.is_some() {
                    *previous += old.row.balance;
                }
                *delta += row.balance - old.row.balance;
            }
            report
                .latest_days
                .entry(row.currency.clone())
                .and_modify(|day| *day = (*day).max(row.day))
                .or_insert(row.day);
            let largest = report
                .largest
                .entry(row.currency.clone())
                .or_insert(row.balance);
            *largest = largest.max(row.balance);
        }

        drop(history);
        drop(balances);
        let accruals = self.daily(rules, through, false, account_mapping);
        walk(&accruals, rules, false, |pick, step| {
            let row = &pick.close.reading;
            let day = report.days.entry(row.day).or_default();
            if row.rate().is_none() && (matches!(gaps, PricingGaps::All) || row.currency != "GRASS")
            {
                day.unpriced = true;
                report.total.unpriced = true;
            }
            if let Some(step) = step {
                day.accrue(&step);
                report.total.accrue(&step);
                if step.amount > 0.0 && step.currency != "GRASS" {
                    report.steps.push(step);
                }
            }
        });
        report
    }
}

#[derive(Clone, Copy)]
struct Baseline<'a> {
    row: &'a Reading,
    native_counter: Option<f64>,
    priced_counter: Option<f64>,
}

fn gain(before: &Reading, counter: Option<f64>, row: &Reading) -> f64 {
    match (counter, row.earned) {
        (Some(old), Some(new)) => (new - old).max(0.0),
        _ => (row.balance - before.balance).max(0.0),
    }
}

// Winners are appended in day order. A boundary lookup must use the rule
// timeline, even when the stream supplied no rows under the preceding rule.
#[derive(Default)]
struct Baselines<'a>(BTreeMap<Series<'a>, Vec<Baseline<'a>>>);

impl<'a> Baselines<'a> {
    fn before(&self, key: Series<'a>, day: Day) -> Option<Baseline<'a>> {
        let rows = self.0.get(&key)?;
        let end = rows.partition_point(|old| old.row.day < day);
        rows[..end].last().copied()
    }

    fn opening(
        &self,
        rules: &Rules,
        pick: Pick<'a>,
        as_of: Day,
        balances: bool,
    ) -> Option<Baseline<'a>> {
        let timeline = rules.by_stream.get(pick.stream)?;
        let (&boundary, _) = timeline.range(..=as_of).next_back()?;
        if pick.close.reading.day < boundary {
            return None;
        }
        let prior = series(rules, pick.stream, boundary.checked_sub(1)?, balances);
        self.before(prior, boundary)
    }
}

fn walk<'a>(
    days: &Days<'a>,
    rules: &Rules,
    balances: bool,
    mut visit: impl FnMut(Pick<'a>, Option<Step>),
) -> Baselines<'a> {
    let mut history = Baselines::default();
    for winners in days.values() {
        for (&key, &pick) in winners {
            let row = &pick.close.reading;
            let before = history
                .0
                .get(&key)
                .and_then(|rows| rows.last())
                .copied()
                .or_else(|| history.opening(rules, pick, row.day, balances))
                .filter(|old| old.row.currency == row.currency);
            let mut next = Baseline {
                row,
                native_counter: row.earned,
                priced_counter: row.earned,
            };
            let step = before.map(|old| {
                let amount = gain(old.row, old.native_counter, row);
                let rate = row.rate().filter(|_| old.row.rate().is_some());
                let usd = rate.map(|price| gain(old.row, old.priced_counter, row) * price);
                // A fallback balance can cover a missing server day. Advance
                // the anchor by the gain already counted before settlement.
                if row.earned.is_none() && matches!(key, Series::Linked(_)) {
                    next.native_counter = old.native_counter.map(|value| value + amount);
                    if rate.is_some() {
                        next.priced_counter = old.priced_counter.map(|value| value + amount);
                    }
                }
                Step {
                    since: old.row.day,
                    day: row.day,
                    currency: row.currency.clone(),
                    amount,
                    closing_rate_usd: row.rate(),
                    usd,
                }
            });
            visit(pick, step);
            history.0.entry(key).or_default().push(next);
        }
    }
    history
}
