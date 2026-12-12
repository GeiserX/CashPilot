//! Server Universal CSV. Keep cash and accrual exports on separate bases.

use std::collections::BTreeMap;

use super::csv::{Writer, number};
use super::{Day, Record, Service, date};

fn worth<'a>(record: &Record<'_>, currency: &'a str, rate: Option<f64>) -> Option<(&'a str, f64)> {
    let usd = record.usd()?;
    Some(match rate {
        Some(r) => (currency, usd * r),
        None => ("USD", usd),
    })
}

fn row(
    writer: &mut Writer,
    at: &str,
    service: Service<'_>,
    coin: &str,
    amount: f64,
    value: Option<(&str, f64)>,
    text: &str,
) {
    let tag = match service.category {
        "mining" => "mining",
        "depin" => "reward",
        _ => "other income",
    };
    writer.row(
        [
            at,
            "",
            "",
            &number(Some(amount), 12, false),
            coin,
            "",
            "",
            &number(value.map(|(_, v)| v), 8, false),
            value.map_or("", |(currency, _)| currency),
            tag,
            text,
            "",
        ],
        &[4, 8, 10],
    );
}

fn time(record: &Record<'_>) -> String {
    // The date prefix was validated when selecting payouts. As in the server
    // regex, accept either separator, discarding fractions and UTC suffixes.
    let prefix = record.at.get(..19).filter(|prefix| {
        prefix.bytes().enumerate().skip(10).all(|(i, c)| match i {
            10 => matches!(c, b' ' | b'T'),
            13 | 16 => c == b':',
            _ => c.is_ascii_digit(),
        })
    });
    prefix.map_or_else(
        || format!("{} 00:00:00", date::iso(record.day)),
        |s| s.replace('T', " "),
    )
}

pub(super) fn payout(writer: &mut Writer, record: &Record<'_>, currency: &str, rate: Option<f64>) {
    let mut text = format!("CashPilot: {} payout", record.service.slug);
    if !record.method.is_empty() {
        text.push_str(" via ");
        text.push_str(record.method);
    }
    row(
        writer,
        &time(record),
        record.service,
        &record.coin,
        record.amount,
        worth(record, currency, rate),
        &text,
    );
}

#[derive(Default)]
struct Group<'a> {
    amount: f64,
    currency: Option<&'a str>,
    value: f64,
    incomplete: bool,
}

type MonthKey<'a> = (Day, &'a str, &'a str, &'static str);

#[derive(Default)]
pub(super) struct Months<'a> {
    // The catalog supplies a single category for each slug.
    groups: BTreeMap<MonthKey<'a>, (Service<'a>, Group<'a>)>,
}

impl<'a> Months<'a> {
    pub fn add(&mut self, record: &'a Record<'_>, currency: &'a str, rate: Option<f64>) {
        let first = date::month(record.day).0;
        let key = (
            first,
            record.service.slug,
            record.coin.as_ref(),
            record.kind,
        );
        let (_, group) = self
            .groups
            .entry(key)
            .or_insert_with(|| (record.service, Group::default()));
        group.amount += record.amount;
        // Price each step before summing. A partial value or mixed currencies
        // would understate or misstate the month's total.
        match worth(record, currency, rate) {
            Some((unit, value)) => {
                group.incomplete |= group.currency.is_some_and(|c| c != unit);
                group.currency = Some(unit);
                group.value += value;
            }
            None => group.incomplete = true,
        }
    }

    pub fn write(self, writer: &mut Writer) {
        for ((first, slug, coin, kind), (service, group)) in self.groups {
            let last = date::iso(date::month(first).1);
            let what = if kind == "accrued" {
                "accrued pool credit"
            } else {
                "earnings"
            };
            let text = format!("CashPilot: {slug} {what}, {} to {last}", date::iso(first));
            let value = group
                .currency
                .filter(|_| !group.incomplete)
                .map(|unit| (unit, group.value));
            row(
                writer,
                &format!("{last} 00:00:00"),
                service,
                coin,
                group.amount,
                value,
                &text,
            );
        }
    }
}
