use std::cmp::Reverse;
use std::collections::BTreeMap;

use super::{Close, Day, Group, Payout, Provider, Reading, Rules, Stream};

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
    /// Opening day, closing day and USD of every priced step, zero gains and
    /// points included (3.x `get_earned_by_platform` measures on any of them).
    pub priced_spans: Vec<(Day, Day, f64)>,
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

    /// Convert a full-history [`Report`] into a memory-compact [`CompactReport`]
    /// without per-day `BTreeMap` or per-step `String` heap allocations.
    pub fn into_compact(self) -> CompactReport {
        let mut currencies: Vec<String> = Vec::new();
        let mut intern = |unit: &str| -> u16 {
            if let Some(pos) = currencies.iter().position(|c| c == unit) {
                pos as u16
            } else {
                let idx = currencies.len() as u16;
                currencies.push(unit.to_owned());
                idx
            }
        };

        let mut daily_usd = Vec::with_capacity(self.days.len());
        let mut daily_balances = Vec::with_capacity(self.days.len());
        for (day, fig) in self.days {
            if let Some(usd) = fig.accrued_usd {
                daily_usd.push((day, usd));
            }
            for (unit, balance) in fig.balances {
                let idx = intern(&unit);
                daily_balances.push((day, idx, balance));
            }
        }

        let mut projection = Vec::with_capacity(self.projection.len());
        for step in self.projection {
            let idx = intern(&step.currency);
            projection.push((step.since, step.day, idx, step.amount));
        }

        let mut steps = Vec::with_capacity(self.steps.len());
        for step in self.steps {
            let idx = intern(&step.currency);
            steps.push(CompactStep {
                since: step.since,
                day: step.day,
                currency_idx: idx,
                amount: step.amount,
                closing_rate_usd: step.closing_rate_usd.unwrap_or(f64::NAN),
                usd: step.usd.unwrap_or(f64::NAN),
            });
        }

        let mut priced_spans = self.priced_spans;
        currencies.shrink_to_fit();
        daily_usd.shrink_to_fit();
        daily_balances.shrink_to_fit();
        priced_spans.shrink_to_fit();
        projection.shrink_to_fit();
        steps.shrink_to_fit();

        CompactReport {
            currencies,
            total: self.total,
            account_count: self.account_count,
            previous: self.previous,
            delta: self.delta,
            largest: self.largest,
            recorded: self.recorded,
            latest_days: self.latest_days,
            daily_usd,
            daily_balances,
            priced_spans,
            projection,
            steps,
        }
    }
}

/// Compact native step stored inside [`CompactReport`] (no per-step heap `String`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompactStep {
    pub since: Day,
    pub day: Day,
    pub currency_idx: u16,
    pub amount: f64,
    /// `f64::NAN` represents `None`.
    closing_rate_usd: f64,
    /// `f64::NAN` represents `None`.
    usd: f64,
}

impl CompactStep {
    pub fn closing_rate_usd(&self) -> Option<f64> {
        (!self.closing_rate_usd.is_nan()).then_some(self.closing_rate_usd)
    }

    pub fn usd(&self) -> Option<f64> {
        (!self.usd.is_nan()).then_some(self.usd)
    }
}

/// Memory-compact full-history report for one service.
///
/// Built once over the whole history (`through = Day::MAX`); every window, chart,
/// heartbeat, economics view, and export filters this single report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompactReport {
    pub currencies: Vec<String>,
    pub total: Figures,
    pub account_count: usize,
    pub previous: Amounts,
    pub delta: Amounts,
    pub largest: Amounts,
    pub recorded: BTreeMap<String, RecordedValue>,
    pub latest_days: BTreeMap<String, Day>,
    /// Sorted by day: `(day, accrued_usd)` for days with priced accrual.
    pub daily_usd: Vec<(Day, f64)>,
    /// Sorted by `(day, currency)`: `(day, currency_idx, balance)`.
    pub daily_balances: Vec<(Day, u16, f64)>,
    /// Opening day, closing day, and USD of every priced step.
    pub priced_spans: Vec<(Day, Day, f64)>,
    /// Balance-projection steps `(since, day, currency_idx, amount)` for `daily_rate`.
    pub projection: Vec<(Day, Day, u16, f64)>,
    /// Positive non-GRASS native steps for income CSV export.
    pub steps: Vec<CompactStep>,
}

impl CompactReport {
    pub fn currency(&self, idx: u16) -> &str {
        self.currencies
            .get(usize::from(idx))
            .map(String::as_str)
            .unwrap_or("")
    }

    pub fn recorded_value(&self, currency: &str) -> Option<RecordedValue> {
        self.recorded.get(&currency.to_ascii_uppercase()).copied()
    }

    pub fn latest_day(&self, currency: &str) -> Option<Day> {
        self.latest_days
            .get(&currency.to_ascii_uppercase())
            .copied()
    }

    pub fn latest(&self, currency: Option<&str>) -> Option<f64> {
        let balances = &self.total.balances;
        match currency {
            Some(unit) => balances.get(&unit.to_ascii_uppercase()).copied(),
            None if balances.len() == 1 => balances.values().next().copied(),
            None => None,
        }
    }

    /// Last observed reading day in `daily_balances` or `daily_usd`.
    pub fn max_day(&self) -> Option<Day> {
        match (
            self.daily_balances.last().map(|&(d, _, _)| d),
            self.daily_usd.last().map(|&(d, _)| d),
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// True if any observed day falls in `start..=end`.
    pub fn has_day_in(&self, start: Day, end: Day) -> bool {
        let idx = self.daily_balances.partition_point(|&(d, _, _)| d < start);
        if self
            .daily_balances
            .get(idx)
            .is_some_and(|&(d, _, _)| d <= end)
        {
            return true;
        }
        let idx = self.daily_usd.partition_point(|&(d, _)| d < start);
        self.daily_usd.get(idx).is_some_and(|&(d, _)| d <= end)
    }

    /// True if any observed day is `>= start`.
    pub fn has_day_from(&self, start: Day) -> bool {
        self.max_day().is_some_and(|d| d >= start)
    }

    /// Most recent currency observed on or after `since` (lexicographically highest
    /// currency on the newest day, matching `BTreeMap::keys().next_back()`).
    pub fn recent_currency(&self, since: Day) -> Option<&str> {
        let start = self.daily_balances.partition_point(|&(d, _, _)| d < since);
        let slice = &self.daily_balances[start..];
        let &(last_day, _, _) = slice.last()?;
        slice
            .iter()
            .rev()
            .take_while(|&&(d, _, _)| d == last_day)
            .map(|&(_, idx, _)| self.currency(idx))
            .max()
    }

    /// Exact mirror of [`Report::daily_rate`] over the compact slices.
    pub fn daily_rate(&self, unit: &str, since: Day) -> Option<f64> {
        let unit_upper = unit.to_ascii_uppercase();
        let target_idx = self.currencies.iter().position(|c| c == &unit_upper)? as u16;
        let start = self.daily_balances.partition_point(|&(d, _, _)| d < since);
        let mut days = self.daily_balances[start..]
            .iter()
            .filter(|&&(_, idx, _)| idx == target_idx)
            .map(|&(day, _, _)| day);
        let first = days.next()?;
        days.next()?;
        let last = days.next_back()?;
        let gains: f64 = self
            .projection
            .iter()
            .filter(|&&(s_since, _, idx, _)| idx == target_idx && s_since >= first)
            .map(|&(_, _, _, amount)| amount)
            .sum();
        Some(gains / last.abs_diff(first) as f64)
    }

    /// Materialize export [`Step`]s inside `start..=end` on the fly without caching.
    pub fn export_steps(&self, start: Option<Day>, end: Day) -> Vec<Step> {
        self.steps
            .iter()
            .filter(|s| start.is_none_or(|first| s.day >= first) && s.day <= end)
            .map(|s| Step {
                since: s.since,
                day: s.day,
                currency: self.currency(s.currency_idx).to_owned(),
                amount: s.amount,
                closing_rate_usd: s.closing_rate_usd(),
                usd: s.usd(),
            })
            .collect()
    }

    /// Approximate heap footprint in bytes for memory budgeting.
    pub fn approx_heap_bytes(&self) -> usize {
        use std::mem::size_of;
        let ccy_bytes: usize = self.currencies.capacity() * size_of::<String>()
            + self.currencies.iter().map(String::capacity).sum::<usize>();
        let map_overhead = (self.total.balances.len()
            + self.total.accrued_native.len()
            + self.previous.len()
            + self.delta.len()
            + self.largest.len()
            + self.recorded.len()
            + self.latest_days.len())
            * 64;
        ccy_bytes
            + map_overhead
            + self.daily_usd.capacity() * size_of::<(Day, f64)>()
            + self.daily_balances.capacity() * size_of::<(Day, u16, f64)>()
            + self.priced_spans.capacity() * size_of::<(Day, Day, f64)>()
            + self.projection.capacity() * size_of::<(Day, Day, u16, f64)>()
            + self.steps.capacity() * size_of::<CompactStep>()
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

fn choose<'a>(winners: &mut Winners<'a>, key: Series<'a>, pick: Pick<'a>) {
    // Newest day first. A legacy balance tie keeps the last imported row,
    // even over a server counter, in both server modes. Mapped accounts
    // prefer the server, then a counter over a plain reading.
    let legacy = key == Series::LegacyBalance;
    let rank = |p: Pick<'a>| {
        (
            p.close.reading.day,
            if legacy { p.close.ordinal } else { 0 },
            p.stream.source == "server",
            p.close.reading.earned.is_some(),
            Reverse(p.stream),
        )
    };
    let winner = winners.entry(key).or_insert(pick);
    if rank(pick) > rank(*winner) {
        *winner = pick;
    }
}

impl Provider {
    fn daily<'a>(&'a self, rules: &Rules, through: Day, balances: bool) -> Days<'a> {
        let mut days = Days::new();
        for (stream, history) in &self.streams {
            for (&day, close) in history.closes.range(..=through) {
                let key = series(rules, stream, day, balances);
                choose(days.entry(day).or_default(), key, Pick { stream, close });
            }
        }
        days
    }

    fn current<'a>(&'a self, rules: &Rules, through: Day) -> Winners<'a> {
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
            choose(&mut winners, key, pick);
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
        // Rule 2: when confirmed payouts exist, allocate them ONCE over the full
        // history (Day::MAX) and emit only steps/days up to `through` so different
        // export end dates can never count the same payout twice.
        let alloc_through = if self.payouts.is_empty() {
            through
        } else {
            Day::MAX
        };
        // Pass 1: daily balances, baselines for current deltas, and non-payout projection
        // steps for merged legacy balances. Payouts are never allocated here; Pass 2 performs
        // the single payout allocation shared by both accrual and projection.
        let balances = self.daily(rules, through, true);
        let history = walk(&balances, rules, &[], true, |key, pick, step, _| {
            let row = &pick.close.reading;
            let day = report.days.entry(row.day).or_default();
            *day.balances.entry(row.currency.clone()).or_default() += row.balance;
            if key == Series::LegacyBalance
                && let Some(step) = step
                && step.amount > 0.0
            {
                report.projection.push(step);
            }
        });
        let current = self.current(rules, through);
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
        // Pass 2: single payout allocation across all streams over the full history,
        // driving both accrual and payout-aware projection so they can never disagree.
        let accruals = self.daily(rules, alloc_through, false);
        walk(
            &accruals,
            rules,
            &self.payouts,
            false,
            |key, pick, step, payout_gain| {
                let row = &pick.close.reading;
                if row.day > through {
                    return;
                }
                let day = report.days.entry(row.day).or_default();
                if row.rate().is_none()
                    && (matches!(gaps, PricingGaps::All) || row.currency != "GRASS")
                {
                    day.unpriced = true;
                    report.total.unpriced = true;
                }
                if let Some(step) = step {
                    day.accrue(&step);
                    report.total.accrue(&step);
                    if let Some(usd) = step.usd {
                        report.priced_spans.push((step.since, step.day, usd));
                    }
                    if pick.stream.account_id.is_some() || matches!(key, Series::Linked(_)) {
                        if step.amount > 0.0 {
                            report.projection.push(step.clone());
                        }
                    } else if payout_gain > 0.0 {
                        report.projection.push(Step {
                            amount: payout_gain,
                            usd: None,
                            ..step.clone()
                        });
                    }
                    if step.amount > 0.0 && step.currency != "GRASS" {
                        report.steps.push(step);
                    }
                }
            },
        );
        report
    }
}

#[derive(Clone, Copy)]
struct Baseline<'a> {
    row: &'a Reading,
    native_counter: Option<f64>,
    priced_counter: Option<f64>,
}

/// One candidate balance-difference step that may absorb confirmed payouts.
#[derive(Clone, Debug)]
pub struct PayoutStep<'a> {
    pub since: Day,
    pub day: Day,
    pub currency: &'a str,
    pub raw_delta: f64,
    pub prefer_server: bool,
    pub tie_key: &'a str,
}

fn normalized_unit(unit: &str) -> &str {
    let trimmed = unit.trim();
    if trimmed.is_empty() { "USD" } else { trimmed }
}

/// Balance-difference gain with an allocated payout, snapping IEEE-754
/// cancellation noise at zero while keeping real small native amounts.
pub fn balance_gain(before: f64, after: f64, payout: f64) -> f64 {
    if payout > 0.0 {
        let raw = after + payout - before;
        let tol = 8.0 * f64::EPSILON * (after.abs() + payout.abs() + before.abs());
        if raw <= tol { 0.0 } else { raw }
    } else {
        (after - before).max(0.0)
    }
}

/// Minimum share of a payout that a step's remaining balance drop must reach
/// before the payout can be allocated to that step.
const MIN_DROP_SHARE: f64 = 0.75;

/// True when a step's remaining balance drop (`-(raw_delta + assigned)`) is at
/// least 75% of `payout_amount`, tolerating IEEE-754 rounding noise.
fn has_remaining_drop(raw_delta: f64, assigned: f64, payout_amount: f64) -> bool {
    let remaining_drop = -(raw_delta + assigned);
    let min_drop = MIN_DROP_SHARE * payout_amount;
    let tol = 8.0 * f64::EPSILON * (raw_delta.abs() + assigned.abs() + payout_amount.abs());
    remaining_drop + tol >= min_drop
}

/// Allocate each confirmed payout at most once to a covering balance-diff step
/// in the same currency whose remaining balance drop is at least 75% of the
/// payout (`-(raw_delta + assigned) >= 0.75 * payout.amount`). If no covering
/// step qualifies, the payout is not used.
pub fn allocate_payouts(steps: &[PayoutStep<'_>], payouts: &[Payout]) -> Vec<f64> {
    let mut assigned = vec![0.0_f64; steps.len()];
    if steps.is_empty() || payouts.is_empty() {
        return assigned;
    }

    struct Eligible {
        payout_idx: usize,
        amount: f64,
        day: Day,
        candidates: Vec<usize>,
    }

    let mut pending = Vec::new();
    for (payout_idx, payout) in payouts.iter().enumerate() {
        if !payout.amount.is_finite() || payout.amount <= 0.0 {
            continue;
        }
        let unit = normalized_unit(&payout.currency);
        let candidates: Vec<usize> = steps
            .iter()
            .enumerate()
            .filter(|(_, step)| {
                step.since < payout.day
                    && payout.day <= step.day
                    && has_remaining_drop(step.raw_delta, 0.0, payout.amount)
                    && normalized_unit(step.currency).eq_ignore_ascii_case(unit)
            })
            .map(|(idx, _)| idx)
            .collect();
        if candidates.is_empty() {
            continue;
        }
        pending.push(Eligible {
            payout_idx,
            amount: payout.amount,
            day: payout.day,
            candidates,
        });
    }

    pending.sort_by(|a, b| {
        a.candidates
            .len()
            .cmp(&b.candidates.len())
            .then_with(|| b.amount.total_cmp(&a.amount))
            .then_with(|| a.day.cmp(&b.day))
            .then_with(|| a.payout_idx.cmp(&b.payout_idx))
    });

    for item in pending {
        let best = item
            .candidates
            .into_iter()
            .filter(|&idx| has_remaining_drop(steps[idx].raw_delta, assigned[idx], item.amount))
            .min_by(|&a, &b| {
                let eff_a = steps[a].raw_delta + assigned[a];
                let eff_b = steps[b].raw_delta + assigned[b];
                eff_a
                    .total_cmp(&eff_b)
                    .then_with(|| {
                        (steps[a].day - steps[a].since).cmp(&(steps[b].day - steps[b].since))
                    })
                    .then_with(|| (!steps[a].prefer_server).cmp(&(!steps[b].prefer_server)))
                    .then_with(|| steps[a].tie_key.cmp(steps[b].tie_key))
                    .then_with(|| steps[a].day.cmp(&steps[b].day))
                    .then_with(|| a.cmp(&b))
            });
        if let Some(idx) = best {
            assigned[idx] += item.amount;
        }
    }

    assigned
}

fn gain(before: &Reading, counter: Option<f64>, row: &Reading, payout: f64) -> f64 {
    match (counter, row.earned) {
        (Some(old), Some(new)) => (new - old).max(0.0),
        _ => balance_gain(before.balance, row.balance, payout),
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
    payouts: &[Payout],
    balances: bool,
    mut visit: impl FnMut(Series<'a>, Pick<'a>, Option<Step>, f64),
) -> Baselines<'a> {
    if payouts.is_empty() {
        return walk_with_allocations(days, rules, balances, &[], &mut visit);
    }

    // Pass 1: discover every balance-difference step across all streams in this
    // report so a provider-level payout can be allocated once to the best-matching
    // step (including multi-day gaps) before computing final gains.
    struct CandidateInfo<'a> {
        visit_idx: usize,
        since: Day,
        day: Day,
        currency: &'a str,
        raw_delta: f64,
        prefer_server: bool,
        tie_key: String,
    }

    #[derive(Default)]
    struct Discovery<'a>(BTreeMap<Series<'a>, Vec<(&'a Reading, bool, bool)>>);

    impl<'a> Discovery<'a> {
        fn before(&self, key: Series<'a>, day: Day) -> Option<(&'a Reading, bool, bool)> {
            let rows = self.0.get(&key)?;
            let end = rows.partition_point(|(old, _, _)| old.day < day);
            rows[..end].last().copied()
        }

        fn opening(
            &self,
            rules: &Rules,
            pick: Pick<'a>,
            as_of: Day,
            balances: bool,
        ) -> Option<(&'a Reading, bool, bool)> {
            let timeline = rules.by_stream.get(pick.stream)?;
            let (&boundary, _) = timeline.range(..=as_of).next_back()?;
            if pick.close.reading.day < boundary {
                return None;
            }
            let prior = series(rules, pick.stream, boundary.checked_sub(1)?, balances);
            self.before(prior, boundary)
        }
    }

    let mut discovery = Discovery::default();
    let mut candidates = Vec::new();
    let mut visit_idx = 0usize;
    for winners in days.values() {
        for (&key, &pick) in winners {
            let row = &pick.close.reading;
            let before = discovery
                .0
                .get(&key)
                .and_then(|rows| rows.last())
                .copied()
                .or_else(|| discovery.opening(rules, pick, row.day, balances))
                .filter(|(old, _, _)| old.currency == row.currency);
            let mut native_has_counter = row.earned.is_some();
            let mut priced_has_counter = row.earned.is_some();
            if let Some((old_row, old_native, old_priced)) = before {
                let rate_ok = row.rate().is_some() && old_row.rate().is_some();
                if row.earned.is_none() && matches!(key, Series::Linked(_)) {
                    native_has_counter = old_native;
                    priced_has_counter = if rate_ok { old_priced } else { false };
                }
                let native_uses_balance = !(old_native && row.earned.is_some());
                let priced_uses_balance = rate_ok && !(old_priced && row.earned.is_some());
                if native_uses_balance || priced_uses_balance {
                    let tie_key = match pick.stream.account_id() {
                        Some(id) => format!("{}\0{id}", pick.stream.source()),
                        None => pick.stream.source().to_owned(),
                    };
                    candidates.push(CandidateInfo {
                        visit_idx,
                        since: old_row.day,
                        day: row.day,
                        currency: &row.currency,
                        raw_delta: row.balance - old_row.balance,
                        prefer_server: pick.stream.source() == "server",
                        tie_key,
                    });
                }
            }
            discovery
                .0
                .entry(key)
                .or_default()
                .push((row, native_has_counter, priced_has_counter));
            visit_idx += 1;
        }
    }

    let payout_steps: Vec<PayoutStep<'_>> = candidates
        .iter()
        .map(|c| PayoutStep {
            since: c.since,
            day: c.day,
            currency: c.currency,
            raw_delta: c.raw_delta,
            prefer_server: c.prefer_server,
            tie_key: &c.tie_key,
        })
        .collect();
    let allocated = allocate_payouts(&payout_steps, payouts);
    let mut per_visit = vec![0.0_f64; visit_idx];
    for (c, amount) in candidates.iter().zip(allocated) {
        per_visit[c.visit_idx] = amount;
    }

    walk_with_allocations(days, rules, balances, &per_visit, &mut visit)
}

fn walk_with_allocations<'a>(
    days: &Days<'a>,
    rules: &Rules,
    balances: bool,
    allocated_payouts: &[f64],
    visit: &mut impl FnMut(Series<'a>, Pick<'a>, Option<Step>, f64),
) -> Baselines<'a> {
    let mut history = Baselines::default();
    let mut visit_idx = 0usize;
    for winners in days.values() {
        for (&key, &pick) in winners {
            let payout = allocated_payouts.get(visit_idx).copied().unwrap_or(0.0);
            visit_idx += 1;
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
            let mut payout_gain = 0.0_f64;
            let step = before.map(|old| {
                let amount = gain(old.row, old.native_counter, row, payout);
                if payout > 0.0 {
                    let base = gain(old.row, old.native_counter, row, 0.0);
                    payout_gain = (amount - base).max(0.0);
                }
                let rate = row.rate().filter(|_| old.row.rate().is_some());
                let usd = rate.map(|price| gain(old.row, old.priced_counter, row, payout) * price);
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
            visit(key, pick, step, payout_gain);
            history.0.entry(key).or_default().push(next);
        }
    }
    history
}
