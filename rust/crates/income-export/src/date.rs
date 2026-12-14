//! Calendar boundaries for the ledger's UTC day numbers. No system clock or timezone.

use super::{Day, Error};

const RETENTION_DAYS: Day = 400;

fn january(year: Day) -> Day {
    // Gregorian leap days through the preceding December.
    let y = year - 1;
    365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) - 719_162
}

fn months(year: Day) -> [Day; 12] {
    let february = if january(year + 1) - january(year) == 366 {
        29
    } else {
        28
    };
    [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
}

/// Parse a strict YYYY-MM-DD date to a UTC day since 1970-01-01.
pub fn parse_day(text: &str) -> Result<Day, Error> {
    if text.len() != 10
        || !text.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            _ => c.is_ascii_digit(),
        })
    {
        return Err(Error::InvalidDate);
    }
    let year: Day = text[..4].parse().unwrap();
    let month: usize = text[5..7].parse().unwrap();
    let day: Day = text[8..].parse().unwrap();
    let lengths = months(year);
    if !(1..=12).contains(&month) || !(1..=lengths[month - 1]).contains(&day) {
        return Err(Error::InvalidDate);
    }
    Ok(january(year) + lengths[..month - 1].iter().sum::<Day>() + day - 1)
}

pub(super) fn check_day(day: Day) -> Result<(), Error> {
    if (january(0)..january(10_000)).contains(&day) {
        Ok(())
    } else {
        Err(Error::InvalidDate)
    }
}

// Only called on validated days. The year zero is accepted by Desktop's Go parser.
fn parts(day: Day) -> (Day, usize, Day) {
    let (mut year, mut high) = (0, 10_000);
    while high - year > 1 {
        let mid = (high + year) / 2;
        if january(mid) > day {
            high = mid;
        } else {
            year = mid;
        }
    }
    let mut d = day - january(year) + 1;
    for (index, length) in months(year).into_iter().enumerate() {
        if d <= length {
            return (year, index + 1, d);
        }
        d -= length;
    }
    unreachable!("day outside validated year")
}

pub(super) fn iso(day: Day) -> String {
    let (y, m, d) = parts(day);
    format!("{y:04}-{m:02}-{d:02}")
}

pub(super) fn month(day: Day) -> (Day, Day) {
    let (y, m, d) = parts(day);
    let first = day - d + 1;
    (first, first + months(y)[m - 1] - 1)
}

pub(super) fn finished_months(
    start: Option<Day>,
    end: Day,
    today: Day,
) -> Result<(Day, Day), Error> {
    // Keep the first month strictly after the purge boundary. The last older
    // close can still serve as its opening baseline.
    let cutoff = today - (RETENTION_DAYS - 1);
    let oldest = if cutoff < january(1) {
        january(1)
    } else {
        month(cutoff).1 + 1
    };
    let first = start.map_or(oldest, |d| month(d).0.max(oldest));
    let last = month(end).1.min(month(today).0 - 1);
    if first > last {
        return Err(Error::NoFinishedMonth);
    }
    Ok((first, last))
}

/// The previous year during January, unless dismissed since January 1.
pub fn tax_reminder(today: Day, done_on: Option<Day>) -> Option<Day> {
    check_day(today).ok()?;
    let (year, m, _) = parts(today);
    (m == 1 && done_on.is_none_or(|done| done < january(year))).then_some(year - 1)
}
