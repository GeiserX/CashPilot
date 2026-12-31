//! In-memory daily closes, account decisions and earnings projections.
//!
//! Adapters supply the trusted source, owner identity and UTC clock. A preview
//! is an in-process value, valid only against the ledger that produced it.
//! Storage, authorization, ID generation and wire tokens belong to adapters.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::Arc;

mod report;
use report::PricingGaps;
pub use report::{
    Amounts, Figures, PayoutStep, RecordedValue, Report, Step, allocate_payouts, balance_gain,
};

/// UTC days since 1970-01-01. All timestamps passed to preview/confirm are Unix seconds.
pub type Day = i64;

/// One confirmed payout for a provider, used to recover earnings around a cash-out.
#[derive(Clone, Debug, PartialEq)]
pub struct Payout {
    pub day: Day,
    pub amount: f64,
    pub currency: String,
}

/// Parse a calendar date or timestamp into UTC days since 1970-01-01.
///
/// Accepts `YYYY-MM-DD`, `YYYY-MM-DD HH:MM:SS[.frac]`, and RFC 3339 timestamps
/// with `Z` or `[+-]HH:MM` offsets (converting offset timestamps into UTC).
pub fn parse_utc_day(value: &str) -> Option<Day> {
    let trimmed = value.trim();
    if trimmed.len() < 10 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = parse_u32(&trimmed[0..4])? as i64;
    let month = parse_u32(&trimmed[5..7])?;
    let day = parse_u32(&trimmed[8..10])?;
    if !(1..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
    {
        return None;
    }
    let base_day = days_from_civil(year, month, day);
    if trimmed.len() == 10 {
        return Some(base_day);
    }
    if !matches!(bytes[10], b'T' | b't' | b' ') || trimmed.len() < 19 {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hour = parse_u32(&trimmed[11..13])?;
    let minute = parse_u32(&trimmed[14..16])?;
    let second = parse_u32(&trimmed[17..19])?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &trimmed[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }
    let offset_secs: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else {
        let (sign, digits) = if let Some(r) = rest.strip_prefix('+') {
            (1_i64, r)
        } else if let Some(r) = rest.strip_prefix('-') {
            (-1_i64, r)
        } else {
            return None;
        };
        let (oh, om) = if digits.len() == 5 && digits.as_bytes()[2] == b':' {
            (parse_u32(&digits[0..2])?, parse_u32(&digits[3..5])?)
        } else if digits.len() == 4 {
            (parse_u32(&digits[0..2])?, parse_u32(&digits[2..4])?)
        } else {
            return None;
        };
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (i64::from(oh) * 3600 + i64::from(om) * 60)
    };
    let sec_in_day = i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second.min(59));
    let unix_secs = base_day.checked_mul(86_400)? + sec_in_day - offset_secs;
    Some(unix_secs.div_euclid(86_400))
}

fn parse_u32(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Day {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidStream,
    InvalidReading,
    Retired,
    InvalidSelection,
    NotApproved,
    StalePreview,
}

/// The UUID is local to an installation. Only an omitted ID denotes legacy data.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Stream {
    platform: String,
    source: String,
    account_id: Option<String>,
}

impl Stream {
    /// Reserve "server" for local collection. Use the transport's source for imports.
    pub fn new(platform: &str, source: &str, account_id: Option<&str>) -> Result<Self, Error> {
        if platform.trim().is_empty()
            || source.trim().is_empty()
            || account_id.is_some_and(|id| !uuid_v4(id))
        {
            return Err(Error::InvalidStream);
        }
        Ok(Self {
            platform: platform.into(),
            source: source.into(),
            account_id: account_id.map(str::to_owned),
        })
    }

    pub fn platform(&self) -> &str {
        &self.platform
    }
    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn account_id(&self) -> Option<&str> {
        self.account_id.as_deref()
    }
}

fn uuid_v4(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, byte)| match i {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte == b'4',
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub day: Day,
    pub balance: f64,
    pub currency: String,
    /// Cumulative native earnings across settlements, when available.
    pub earned: Option<f64>,
    pub fx_rate_usd: Option<f64>,
}

impl Reading {
    fn rate(&self) -> Option<f64> {
        if self.currency == "USD" {
            Some(1.0)
        } else {
            self.fx_rate_usd.filter(|v| v.is_finite() && *v > 0.0)
        }
    }
}

struct Close {
    ordinal: usize,
    reading: Reading,
}

#[derive(Default)]
struct History {
    closes: BTreeMap<Day, Close>,
    retired: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Scope {
    /// Start tomorrow UTC and retain prior decisions.
    #[default]
    Future,
    /// Replace decisions for all dates, including any pending change.
    History,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Selection {
    /// A single stream separates it from its previous group.
    pub streams: Vec<Stream>,
    pub scope: Scope,
}

impl Selection {
    fn normalized(&self) -> Result<Self, Error> {
        if !(1..=256).contains(&self.streams.len()) {
            return Err(Error::InvalidSelection);
        }
        let mut selected = self.clone();
        selected.streams.sort();
        if selected
            .streams
            .windows(2)
            .any(|w| w[0] == w[1] || w[0].platform != w[1].platform)
        {
            return Err(Error::InvalidSelection);
        }
        Ok(selected)
    }
}

/// Local to a provider's ledger. Never accepted from a reading.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Group(usize);

#[derive(Clone, Default)]
struct Rules {
    next_group: usize,
    by_stream: BTreeMap<Stream, BTreeMap<Day, Group>>,
}

impl Rules {
    fn group(&self, stream: &Stream, day: Day) -> Option<Group> {
        self.by_stream
            .get(stream)?
            .range(..=day)
            .next_back()
            .map(|(_, g)| *g)
    }

    fn propose(&self, selection: &Selection, today: Day) -> Self {
        let mut rules = self.clone();
        let effective = match selection.scope {
            Scope::History => Day::MIN,
            Scope::Future => today + 1,
        };
        let group = Group(rules.next_group);
        rules.next_group += 1;
        for stream in &selection.streams {
            let timeline = rules.by_stream.entry(stream.clone()).or_default();
            timeline.retain(|&day, _| day < effective);
            timeline.insert(effective, group);
        }
        rules
    }
}

#[derive(Debug, PartialEq)]
pub struct Change {
    pub day: Day,
    pub before: Figures,
    pub after: Figures,
}

#[derive(Debug, PartialEq)]
pub struct Review {
    pub effective_day: Day,
    pub before: Figures,
    pub after: Figures,
    pub changes: Vec<Change>,
}

/// Only the ledger constructs a preview. Dropping it cancels the proposal.
pub struct Preview {
    owner: u64,
    issued_at: i64,
    revision: Arc<()>,
    selection: Selection,
    proposed: Rules,
    review: Review,
}

impl Preview {
    pub fn review(&self) -> &Review {
        &self.review
    }
    pub fn selection(&self) -> &Selection {
        &self.selection
    }
}

#[derive(Default)]
struct Provider {
    streams: BTreeMap<Stream, History>,
    payouts: Vec<Payout>,
    rules: Rules,
    next_ordinal: usize,
    // A preview keeps the old allocation alive. Even reverting a change or
    // populating another ledger identically cannot revive a stale approval.
    revision: Arc<()>,
}

#[derive(Default)]
pub struct Ledger {
    providers: BTreeMap<String, Provider>,
    account_mapping: bool,
}

impl Ledger {
    /// Use the server account mapping rules for previous balances and price
    /// warnings. Both modes keep the highest row ID on a legacy tie.
    pub fn account_mapping() -> Self {
        Self {
            account_mapping: true,
            ..Self::default()
        }
    }

    /// Retries update only the same platform, source, local ID and UTC day.
    pub fn upsert(&mut self, stream: &Stream, mut reading: Reading) -> Result<(), Error> {
        if !reading.balance.is_finite()
            || reading.earned.is_some_and(|v| !v.is_finite())
            || reading.currency.trim().is_empty()
        {
            return Err(Error::InvalidReading);
        }
        reading.currency.make_ascii_uppercase();
        let provider = self.providers.entry(stream.platform.clone()).or_default();
        let history = provider.streams.entry(stream.clone()).or_default();
        if history.retired {
            return Err(Error::Retired);
        }
        match history.closes.entry(reading.day) {
            Entry::Occupied(mut entry) => {
                let close = entry.get_mut();
                if close.reading == reading {
                    return Ok(());
                }
                close.reading = reading;
            }
            Entry::Vacant(entry) => {
                entry.insert(Close {
                    ordinal: provider.next_ordinal,
                    reading,
                });
                provider.next_ordinal += 1;
            }
        }
        provider.revision = Arc::new(());
        Ok(())
    }

    /// Record one confirmed payout for `platform`. Unconfirmed rows must be excluded
    /// by the caller. Rejects blank platforms/currencies and non-positive amounts.
    pub fn add_payout(&mut self, platform: &str, mut payout: Payout) -> Result<(), Error> {
        if platform.trim().is_empty()
            || !payout.amount.is_finite()
            || payout.amount <= 0.0
            || payout.currency.trim().is_empty()
        {
            return Err(Error::InvalidReading);
        }
        payout.currency = payout.currency.trim().to_ascii_uppercase();
        let provider = self.providers.entry(platform.to_owned()).or_default();
        provider.payouts.push(payout);
        provider.revision = Arc::new(());
        Ok(())
    }

    /// Rehydrate previously approved timelines from a trusted storage snapshot.
    /// Even an empty rules snapshot selects the account mapping read model.
    /// Call once after loading raw closes, before marking retired sources. Never
    /// feed client input here. New decisions require preview and confirmation.
    pub fn restore_rules(
        &mut self,
        rules: impl IntoIterator<Item = (Stream, Day, String)>,
    ) -> Result<(), Error> {
        // Build the entire snapshot separately. A duplicate or missing source
        // must not leave even one provider with partially installed decisions.
        let mut staged = BTreeMap::<String, Rules>::new();
        let mut groups = BTreeMap::new();
        for (stream, day, canonical) in rules {
            let provider = self
                .providers
                .get(&stream.platform)
                .ok_or(Error::InvalidStream)?;
            let history = provider.streams.get(&stream).ok_or(Error::InvalidStream)?;
            if history.retired {
                return Err(Error::Retired);
            }
            if !provider.rules.by_stream.is_empty() || canonical.trim().is_empty() {
                return Err(Error::InvalidSelection);
            }
            let timeline = staged.entry(stream.platform.clone()).or_default();
            let group = *groups
                .entry((stream.platform.clone(), canonical))
                .or_insert_with(|| {
                    let id = Group(timeline.next_group);
                    timeline.next_group += 1;
                    id
                });
            if timeline
                .by_stream
                .entry(stream)
                .or_default()
                .insert(day, group)
                .is_some()
            {
                return Err(Error::InvalidSelection);
            }
        }
        if !self.account_mapping {
            self.account_mapping = true;
            // A review of the old read model cannot approve a new projection.
            for provider in self.providers.values_mut() {
                provider.revision = Arc::new(());
            }
        }
        for (platform, rules) in staged {
            let provider = self
                .providers
                .get_mut(&platform)
                .expect("validated provider");
            provider.rules = rules;
            provider.revision = Arc::new(());
        }
        Ok(())
    }

    /// Retire a rotated collector without deleting its history or accepting late results.
    pub fn retire(&mut self, stream: &Stream) -> Result<(), Error> {
        let provider = self
            .providers
            .get_mut(&stream.platform)
            .ok_or(Error::InvalidStream)?;
        let history = provider
            .streams
            .get_mut(stream)
            .ok_or(Error::InvalidStream)?;
        if !history.retired {
            history.retired = true;
            provider.revision = Arc::new(());
        }
        Ok(())
    }

    pub fn raw(&self, stream: &Stream) -> impl Iterator<Item = &Reading> {
        self.providers
            .get(&stream.platform)
            .and_then(|p| p.streams.get(stream))
            .into_iter()
            .flat_map(|h| h.closes.values().map(|c| &c.reading))
    }

    pub fn group(&self, stream: &Stream, day: Day) -> Option<Group> {
        self.providers
            .get(&stream.platform)?
            .rules
            .group(stream, day)
    }

    pub fn report(&self, platform: &str, through: Day) -> Report {
        self.providers
            .get(platform)
            .map(|p| {
                let gaps = if self.account_mapping {
                    PricingGaps::Monetary
                } else {
                    PricingGaps::All
                };
                p.report(&p.rules, through, self.account_mapping, gaps)
            })
            .unwrap_or_default()
    }

    /// Preview only the affected provider. A history decision also applies to later backfills.
    pub fn preview(&self, owner: u64, now: i64, selection: &Selection) -> Result<Preview, Error> {
        let selection = selection.normalized()?;
        let provider = self
            .providers
            .get(&selection.streams[0].platform)
            .ok_or(Error::InvalidSelection)?;
        let today = now.div_euclid(86400);
        if selection.streams.iter().any(|s| {
            provider
                .streams
                .get(s)
                .is_none_or(|h| h.closes.range(..=today).next().is_none())
        }) {
            return Err(Error::InvalidSelection);
        }
        let proposed = provider.rules.propose(&selection, today);
        let before = provider.report(
            &provider.rules,
            today,
            self.account_mapping,
            PricingGaps::Monetary,
        );
        let after = provider.report(
            &proposed,
            today,
            self.account_mapping,
            PricingGaps::Monetary,
        );
        let effective_day = match selection.scope {
            Scope::History => *before.days.keys().next().ok_or(Error::InvalidSelection)?,
            Scope::Future => today + 1,
        };
        let changes = before
            .days
            .into_iter()
            .filter(|(day, old)| old != &after.days[day])
            .map(|(day, old)| Change {
                day,
                before: old,
                after: after.days[&day].clone(),
            })
            .collect();
        Ok(Preview {
            owner,
            issued_at: now,
            revision: provider.revision.clone(),
            selection,
            proposed,
            review: Review {
                effective_day,
                before: before.total,
                after: after.total,
                changes,
            },
        })
    }

    /// Require the same owner, selection, UTC day and full provider revision.
    /// A successful commit invalidates this and all competing previews in one step.
    pub fn confirm(
        &mut self,
        preview: &Preview,
        owner: u64,
        now: i64,
        selection: &Selection,
        approve: bool,
    ) -> Result<(), Error> {
        if !approve {
            return Err(Error::NotApproved);
        }
        if owner != preview.owner
            || selection.normalized()? != preview.selection
            || now.div_euclid(86400) != preview.issued_at.div_euclid(86400)
            || !(0..=900).contains(&now.saturating_sub(preview.issued_at))
        {
            return Err(Error::StalePreview);
        }
        let provider = self
            .providers
            .get_mut(&preview.selection.streams[0].platform)
            .ok_or(Error::StalePreview)?;
        if !Arc::ptr_eq(&provider.revision, &preview.revision) {
            return Err(Error::StalePreview);
        }
        provider.rules = preview.proposed.clone();
        provider.revision = Arc::new(());
        Ok(())
    }
}
