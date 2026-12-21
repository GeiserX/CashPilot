//! In-memory income CSV for CashPilot c3c833f4 and CashPilot-Desktop 26eaf87a.
//!
//! Parse a request first. Supply reports through its effective end, **including**
//! opening history before the effective start. Only the ledger decides which
//! accounts overlap, which closes won, and what was earned. Older history may
//! already be incomplete. This crate neither fills gaps nor prorates steps.

use std::borrow::Cow;
use std::collections::BTreeMap;

use cashpilot_earnings::{Day, Report};

mod csv;
mod date;
mod koinly;
pub use csv::{HEADER, KOINLY_HEADER};
pub use date::{parse_day, tax_reminder};

pub const TAX_REMINDER_KEY: &str = "tax_export_reminder_done";
pub type Rates = BTreeMap<Day, f64>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidDate,
    FutureEnd,
    ReversedRange,
    InvalidCurrency,
    UnknownFormat,
    NoFinishedMonth,
    UnknownFiat,
    RatesUnavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Format {
    CashPilot,
    Desktop,
    KoinlyCash,
    KoinlyAccrual,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Request {
    format: Format,
    start: Option<Day>,
    end: Day,
    currency: String,
}

impl Request {
    /// Server query after applying the HTTP defaults ("USD" and "cashpilot").
    pub fn server(
        start: &str,
        end: &str,
        currency: &str,
        format: &str,
        today: Day,
    ) -> Result<Self, Error> {
        let format = match format {
            "cashpilot" => Format::CashPilot,
            "koinly-cash" => Format::KoinlyCash,
            "koinly-accrual" => Format::KoinlyAccrual,
            _ => return Err(Error::UnknownFormat),
        };
        Self::new(start, end, currency.to_owned(), format, today)
    }

    /// Desktop trims its dates and accepts a blank or lowercase currency.
    pub fn desktop(start: &str, end: &str, currency: &str, today: Day) -> Result<Self, Error> {
        Self::new(
            start.trim(),
            end.trim(),
            desktop_coin(currency),
            Format::Desktop,
            today,
        )
    }

    fn new(
        start: &str,
        end: &str,
        currency: String,
        format: Format,
        today: Day,
    ) -> Result<Self, Error> {
        date::check_day(today)?;
        let parse = |s: &str| {
            if format != Format::Desktop && s.starts_with("0000-") {
                return Err(Error::InvalidDate);
            }
            parse_day(s)
        };
        let mut start = (!start.is_empty()).then(|| parse(start)).transpose()?;
        let mut end = if end.is_empty() { today } else { parse(end)? };
        if end > today {
            return Err(Error::FutureEnd);
        }
        if start.is_some_and(|first| first > end) {
            return Err(Error::ReversedRange);
        }
        if currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_uppercase()) {
            return Err(Error::InvalidCurrency);
        }
        if format == Format::KoinlyAccrual {
            let (first, last) = date::finished_months(start, end, today)?;
            start = Some(first);
            end = last;
        }
        Ok(Self {
            format,
            start,
            end,
            currency,
        })
    }

    /// Inclusive UTC bounds, after any Koinly expansion and retention limits.
    pub fn window(&self) -> (Option<Day>, Day) {
        (self.start, self.end)
    }

    fn includes(&self, day: Day) -> bool {
        self.start.is_none_or(|first| day >= first) && day <= self.end
    }

    /// The callback supplies one USD-to-local series, starting at the earliest
    /// surviving record (before splitting Koinly bases). Include a prior quote
    /// for weekends if available. Empty histories and USD need no callback.
    pub fn build(
        &self,
        providers: &[Provider<'_>],
        payouts: &[Payout<'_>],
        rates_from: impl FnOnce(&str, Day, Day) -> Result<Rates, Error>,
    ) -> Result<Csv, Error> {
        let records = self.records(providers, payouts)?;
        let first_day = records.first().map(|r| r.day);
        let rates = match first_day {
            None => Rates::new(),
            Some(day) if self.currency == "USD" => Rates::from([(day, 1.0)]),
            Some(day) => rates_from(&self.currency, day, self.end)?,
        };
        self.render(&records, rates)
    }

    /// Like build, with an asynchronous daily provider. The ledger selects the
    /// opening day before any HTTP request, even for an unbounded query.
    pub async fn build_async<F: Future<Output = Result<Rates, Error>>>(
        &self,
        providers: &[Provider<'_>],
        payouts: &[Payout<'_>],
        rates_from: impl FnOnce(Day, Day) -> F,
    ) -> Result<Csv, Error> {
        let records = self.records(providers, payouts)?;
        let rates = match records.first() {
            None => Rates::new(),
            Some(row) if self.currency == "USD" => Rates::from([(row.day, 1.0)]),
            Some(row) => rates_from(row.day, self.end).await?,
        };
        self.render(&records, rates)
    }

    fn render(&self, records: &[Record<'_>], rates: Rates) -> Result<Csv, Error> {
        let first_day = records.first().map(|r| r.day);
        let name = match self.format {
            Format::CashPilot | Format::Desktop => "income",
            Format::KoinlyCash => "koinly-cash",
            Format::KoinlyAccrual => "koinly-accrual",
        };
        let start = self.start.or(first_day).unwrap_or(self.end);
        let filename = format!(
            "cashpilot-{name}-{}_{}-{}.csv",
            date::iso(start),
            date::iso(self.end),
            self.currency
        );
        let mut writer = csv::Writer::new(self.format);
        let priced = records.iter().map(|record| {
            let rate = rates.range(..=record.day).next_back().map(|(_, &v)| v);
            (record, rate)
        });
        match self.format {
            Format::CashPilot | Format::Desktop => {
                for (record, rate) in priced {
                    writer.income(record, &self.currency, rate);
                }
            }
            Format::KoinlyCash => {
                for (record, rate) in priced {
                    if record.kind == "payout" {
                        koinly::payout(&mut writer, record, &self.currency, rate);
                    }
                }
            }
            Format::KoinlyAccrual => {
                let mut months = koinly::Months::default();
                for (record, rate) in priced {
                    if record.kind != "payout" {
                        months.add(record, &self.currency, rate);
                    }
                }
                months.write(&mut writer);
            }
        }
        Ok(Csv {
            filename,
            first_day,
            chunks: writer.finish(),
        })
    }

    fn records<'a>(
        &self,
        providers: &[Provider<'a>],
        payouts: &[Payout<'a>],
    ) -> Result<Vec<Record<'a>>, Error> {
        let mut rows = Vec::new();
        for provider in providers {
            for step in &provider.report.steps {
                if !self.includes(step.day) {
                    continue;
                }
                date::check_day(step.since)?;
                date::check_day(step.day)?;
                let service = provider.service;
                rows.push(Record {
                    day: step.day,
                    since: Some(step.since),
                    kind: if service.pool { "accrued" } else { "earned" },
                    service,
                    coin: Cow::Borrowed(&step.currency),
                    amount: step.amount,
                    usd_rate: step.closing_rate_usd,
                    method: "",
                    at: "",
                    id: 0,
                });
            }
        }
        for p in payouts.iter().filter(|p| p.confirmed) {
            let day = parse_day(p.at.get(..10).ok_or(Error::InvalidDate)?)?;
            if !self.includes(day) {
                continue;
            }
            let coin = if self.format == Format::Desktop {
                let coin = desktop_coin(p.currency);
                if coin == "GRASS" {
                    continue;
                }
                Cow::Owned(coin)
            } else {
                Cow::Borrowed(p.currency)
            };
            rows.push(Record {
                day,
                since: None,
                kind: "payout",
                service: p.service,
                usd_rate: usd_rate(&coin, p.fx_rate_usd),
                coin,
                // Python max(0.0, NaN) picks zero, Go max propagates NaN.
                amount: if p.amount > 0.0 || (self.format == Format::Desktop && p.amount.is_nan()) {
                    p.amount
                } else {
                    0.0
                },
                method: p.method,
                at: p.at,
                id: p.id,
            });
        }
        // Stable within a provider's steps. On ties, all earnings precede payouts.
        rows.sort_by_key(|r| {
            let payout = r.since.is_none();
            let order = if !payout {
                r.service.slug
            } else if self.format == Format::Desktop {
                ""
            } else {
                r.at
            };
            (r.day, payout, order, r.id)
        });
        Ok(rows)
    }
}

fn desktop_coin(value: &str) -> String {
    match value.trim() {
        "" => "USD".into(),
        coin => coin.to_uppercase(),
    }
}

fn usd_rate(coin: &str, rate: Option<f64>) -> Option<f64> {
    if coin == "USD" {
        Some(1.0)
    } else {
        rate.filter(|r| r.is_finite() && *r > 0.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Service<'a> {
    pub slug: &'a str,
    pub category: &'a str,
    pub pool: bool,
}

pub struct Provider<'a> {
    pub service: Service<'a>,
    pub report: &'a Report,
}

#[derive(Clone, Copy, Debug)]
pub struct Payout<'a> {
    pub service: Service<'a>,
    pub id: i64,
    pub confirmed: bool,
    /// UTC detection timestamp on the server, paid-on day on Desktop.
    pub at: &'a str,
    pub currency: &'a str,
    pub amount: f64,
    pub fx_rate_usd: Option<f64>,
    pub method: &'a str,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Csv {
    pub filename: String,
    pub first_day: Option<Day>,
    /// UTF-8, no BOM. The first chunk includes the header, even if no data exists.
    pub chunks: Vec<String>,
}

struct Record<'a> {
    day: Day,
    since: Option<Day>,
    kind: &'static str,
    service: Service<'a>,
    coin: Cow<'a, str>,
    amount: f64,
    usd_rate: Option<f64>,
    method: &'a str,
    at: &'a str,
    id: i64,
}

impl Record<'_> {
    fn usd(&self) -> Option<f64> {
        self.usd_rate.map(|r| self.amount * r)
    }
}
