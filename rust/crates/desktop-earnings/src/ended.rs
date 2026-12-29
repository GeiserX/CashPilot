//! What is left of the balance of a service that its provider ended. Nobody reads it again, so
//! the cash-outs after the last reading are taken off here. The rule is the server's.

use crate::collect::signed_in_to;
use crate::summary::window_start;
use crate::{EarningsApp, store};
use cashpilot_earnings::Reading;
use cashpilot_payouts::{CashoutEntry, Holding, discontinued_balances};
use std::collections::BTreeMap;

impl EarningsApp {
    /// `balance` of `account` without the cash-outs of a later day than the last reading. The
    /// balance as it is for a service that is still read.
    pub(crate) fn rest_of(
        &self,
        slug: &str,
        account: &str,
        currency: &str,
        balance: f64,
        rate: Option<f64>,
    ) -> f64 {
        // A payout of a Mysterium node is a settlement, which its balance already leaves out.
        if slug == "mysterium" || !self.discontinued(slug) {
            return balance;
        }
        let read = self.app.with_store(|s| {
            let mut paid = store::list_payouts(s.connection(), slug).unwrap_or_default();
            // The list has the newest first, and the server takes the oldest off first.
            paid.reverse();
            if paid.is_empty() {
                return (paid, Vec::new());
            }
            let mut closes = cashpilot_readings::load_desktop(s).unwrap_or_default();
            closes.retain(|(stream, _)| stream.platform() == slug);
            (paid, closes)
        });
        let Ok((paid, closes)) = read else {
            return balance;
        };
        // The closes are in the order of their days.
        let Some(last_day) = closes.last().map(|(_, r)| r.day) else {
            return balance;
        };
        let service = self.catalog.get(slug).unwrap_or_default();
        let unit = |currency: &str| service.cashout.canonical_currency(currency);

        // The accounts that the total counts: those with a reading near the last one.
        let since = window_start(last_day).unwrap_or(last_day);
        let mut held: BTreeMap<&str, &Reading> = BTreeMap::new();
        for (stream, reading) in closes.iter().filter(|(_, r)| r.day >= since) {
            held.insert(stream.account_id().unwrap_or_default(), reading);
        }
        if held.len() > 1 {
            held.remove("");
        }
        // Each cash-out comes off once, so an account that does not count keeps its balance.
        if !held.contains_key(account) {
            return balance;
        }
        // The caller says which balance of `account` it means: rows from before accounts were
        // kept can be of several payout addresses of a pool.
        let mut rows: Vec<(&str, String, f64, Option<f64>)> = held
            .iter()
            .map(|(a, r)| {
                if *a == account {
                    (*a, unit(currency), balance, rate)
                } else {
                    (*a, unit(&r.currency), r.balance, r.fx_rate_usd)
                }
            })
            .collect();
        // A cash-out does not name its account. It is most likely of the one that is signed in.
        let own = signed_in_to(&self.app, slug).id;
        rows.sort_by_key(|(a, ..)| *a != own);

        let holdings: Vec<Holding<'_>> = rows
            .iter()
            .map(|(_, currency, balance, rate)| Holding {
                currency,
                balance: *balance,
                recorded_fx_rate_usd: *rate,
                live_fx_rate_usd: self.exchange.to_usd(1.0, currency),
            })
            .collect();
        let units: Vec<String> = paid.iter().map(|p| unit(&p.currency)).collect();
        let entries: Vec<CashoutEntry<'_>> = paid
            .iter()
            .zip(&units)
            .map(|(p, currency)| CashoutEntry {
                amount: p.amount,
                currency,
                fx_rate_usd: p.fx_rate_usd,
                confirmed: true,
                paid_at: &p.paid_on,
            })
            .collect();
        let rests = discontinued_balances(&holdings, last_day, true, &entries);
        rows.iter()
            .zip(rests)
            .find(|((a, ..), _)| *a == account)
            .map_or(balance, |(_, rest)| rest)
    }
}
