pub use chrono::NaiveDate;

use super::{Cashout, Rates};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Desktop,
    Server,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    UnknownService,
    Amount,
    MethodLong,
    InvalidDate,
    FutureDate,
    CurrencyLong,
    CurrencyNeeded,
    BalanceUnavailable,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Manual<'a> {
    pub amount: f64,
    pub currency: &'a str,
    pub method: &'a str,
    pub date: &'a str,
}

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub amount: f64,
    pub currency: String,
    pub method: String,
    /// A calendar day, including for backdated payouts. Only a server
    /// storage adapter may turn it into a detection timestamp.
    pub paid_on: NaiveDate,
    /// The server distinguishes an omitted date (use the insertion time)
    /// from a specified day, even when the chosen day is today.
    pub explicit_date: bool,
    pub fx_rate_usd: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub enum BalanceCurrency<'a> {
    Known(&'a str),
    Missing,
    Unreadable,
}

fn parse_day(day: &str) -> Result<NaiveDate, Error> {
    let parsed = NaiveDate::parse_from_str(day, "%Y-%m-%d").map_err(|_| Error::InvalidDate)?;
    if day.len() != 10 || parsed.to_string() != day {
        return Err(Error::InvalidDate);
    }
    Ok(parsed)
}

impl Manual<'_> {
    /// Pass None only for an unknown service. The balance must come from the
    /// latest successful reading of the current account, address and coin.
    pub fn prepare(
        self,
        origin: Origin,
        service: Option<Cashout<'_>>,
        balance: BalanceCurrency<'_>,
        today: NaiveDate,
        fresh: Rates<'_>,
    ) -> Result<Entry, Error> {
        let policy = service.ok_or(Error::UnknownService)?;
        if !self.amount.is_finite() || self.amount <= 0.0 {
            return Err(Error::Amount);
        }
        let method = self.method.trim();
        let server = origin == Origin::Server;
        let measured = if server { self.method } else { method };
        if measured.chars().count() > 40 {
            return Err(Error::MethodLong);
        }
        let date = self.date.trim();
        let paid_on = if self.date.is_empty() || (!server && date.is_empty()) {
            today
        } else {
            if server && date.starts_with("0000") {
                return Err(Error::InvalidDate);
            }
            parse_day(date)?
        };
        if paid_on > today {
            return Err(Error::FutureDate);
        }

        let mut currency = self.currency.trim().to_uppercase();
        let length = if server {
            self.currency.chars().count()
        } else {
            currency.len()
        };
        if length > 12 {
            return Err(Error::CurrencyLong);
        }
        let declared = policy.currency.trim().to_uppercase();
        if currency.is_empty() && policy.prefer_payout_currency {
            if server && paid_on != today {
                return Err(Error::CurrencyNeeded);
            }
            currency.clone_from(&declared);
        }
        if currency.is_empty() && (server || !policy.prefer_payout_currency) {
            currency = match balance {
                BalanceCurrency::Known(unit) => unit.trim().to_uppercase(),
                BalanceCurrency::Missing => String::new(),
                BalanceCurrency::Unreadable => return Err(Error::BalanceUnavailable),
            };
        }
        if currency.is_empty() {
            currency.clone_from(&declared);
        }
        if currency.is_empty() {
            if !server {
                return Err(Error::CurrencyNeeded);
            }
            currency = "USD".into();
        }
        currency = policy.payout_currency(&currency);
        let fx_rate_usd = if currency == "USD" {
            Some(1.0)
        } else if paid_on != today {
            None
        } else {
            let quote = fresh.to_usd(1.0, &currency);
            if !server && currency == declared && quote.is_none() {
                policy
                    .currency_aliases
                    .iter()
                    .find_map(|unit| fresh.to_usd(1.0, unit))
            } else {
                quote
            }
        };
        Ok(Entry {
            amount: self.amount,
            currency,
            method: method.to_owned(),
            paid_on,
            explicit_date: !date.is_empty(),
            fx_rate_usd,
        })
    }
}
