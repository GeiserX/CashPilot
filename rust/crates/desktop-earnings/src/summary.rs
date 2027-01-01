//! E02 `GetEarningsSummary` (Go `app.go:1029-1392` at `9aeb83bc`), with E15
//! (periods and charts, `desktop-periods`) and E16 (pool holdings across
//! address changes, `desktop-pools`) wired in.

use crate::collect::{KIND_EARLIER_VERSION, Owner, signed_in_to};
use crate::{EarningsApp, fields, store};
use cashpilot_desktop_app::DesktopApp;
use cashpilot_earnings::{Day, Reading, Stream};
use cashpilot_readings::PoolRow;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The last good balance of a service that its provider ended keeps counting in the total and
/// in the points, as it does on the server. A cash-out after it is taken off. "Earned all time"
/// has that balance either way.
pub const DISCONTINUED_COUNTS_IN_TOTAL: bool = true;

/// Go `EarningsSummary` (`app.go:633-661`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EarningsSummary {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<AccountBalance>,
    pub display_currency: String,
    pub total: f64,
    pub total_known: bool,
    pub today: f64,
    pub month: f64,
    pub today_change: f64,
    pub month_change: f64,
    pub breakdown: Vec<ServiceEarning>,
    pub points: Vec<PointsBalance>,
    pub daily: Vec<DailyPoint>,
    pub rates_stale: bool,
    pub rates_updated: String,
    pub paid_out: Option<f64>,
    pub earned_all_time: Option<f64>,
    pub unpriced_payouts: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fiat_currencies: Vec<String>,
}

/// Go `AccountBalance`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountBalance {
    pub platform: String,
    pub account_id: String,
    pub day: String,
    pub balance: f64,
    pub currency: String,
    pub pool: bool,
}

/// Go `ServiceEarning`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEarning {
    pub platform: String,
    pub name: String,
    pub balance: f64,
    pub currency: String,
    pub balance_display: f64,
    pub convertible: bool,
    pub error: String,
    /// When `balance` was read, if it may be old: the service has no reader, or the login
    /// does not show that the balance is of its account.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub as_of: String,
    pub cashout: CashoutProgress,
}

/// Go `CashoutProgress`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CashoutProgress {
    pub min_amount: f64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub min_exclusive: bool,
    pub currency: String,
    pub percent: f64,
    pub eligible: bool,
    pub comparable: bool,
    pub method: String,
    pub dashboard_url: String,
    pub notes: String,
}

/// Go `PointsBalance`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PointsBalance {
    pub platform: String,
    pub name: String,
    pub balance: f64,
    pub currency: String,
}

/// Go `DailyPoint`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DailyPoint {
    pub day: String,
    pub amount: f64,
}

/// Go `meetsCashoutMinimum` (`app.go:1394-1396`).
pub fn meets_cashout_minimum(balance: f64, minimum: f64, exclusive: bool) -> bool {
    balance > minimum || (!exclusive && balance == minimum)
}

fn epoch_day(ms: i64) -> Day {
    ms.div_euclid(86_400_000)
}

fn day_string(day: Day) -> String {
    chrono::DateTime::from_timestamp(day.saturating_mul(86_400), 0)
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// The first reporting day Go reads: seven days before the day before last
/// month started (`app.go:1072-1084`).
pub(crate) fn window_start(today: Day) -> Option<Day> {
    use chrono::Datelike;
    let date = chrono::DateTime::from_timestamp(today.checked_mul(86_400)?, 0)?.date_naive();
    let before_month = today - Day::from(date.day());
    let bm = chrono::DateTime::from_timestamp(before_month.checked_mul(86_400)?, 0)?.date_naive();
    let before_previous = before_month - Day::from(bm.day());
    Some(before_previous - 7)
}

/// The balance to show for a service that is not read any more. `newest` is its newest row.
/// The last balance of the account that is signed in, else the newest one if it does not
/// belong to another account. Rows from before accounts were kept name none.
fn last_balance(
    app: &DesktopApp,
    newest: store::StoredEarnings,
) -> Result<Option<store::StoredEarnings>, String> {
    let signed_in = signed_in_to(app, &newest.platform);
    if newest.error.is_empty() && signed_in.owner(&newest.account_id) != Owner::Other {
        return Ok(Some(newest));
    }
    app.with_store(|s| {
        let last = |account: Option<&str>| {
            store::latest_successful_earning(s.connection(), &newest.platform, account)
        };
        if signed_in.named && !signed_in.id.is_empty() {
            let own = last(Some(&signed_in.id))?;
            if own.is_some() {
                return Ok(own);
            }
        }
        Ok(last(None)?.filter(|r| signed_in.owner(&r.account_id) != Owner::Other))
    })?
    .map_err(|e: rusqlite::Error| e.to_string())
}

impl EarningsApp {
    /// Return each platform's latest reading and update obsolete missing-key messages.
    /// For services without a reader and for those that ended, show the last successful balance if one exists.
    /// The same holds for a missing-key message of an earlier version if no check here will replace it.
    /// A balance of another account than the one that is signed in is left out.
    pub fn latest_earnings(&self) -> Result<Vec<store::StoredEarnings>, String> {
        let locale = self.locale();
        let all = self
            .app
            .with_store(|s| store::list_latest_earnings(s.connection()))?;
        let mut out = Vec::with_capacity(all.len());
        for mut record in all {
            // A service that ended is never read again, so a failed read is not its last word.
            let reader = crate::legacy_messages::has_reader(&record.platform)
                && !self.discontinued(&record.platform);
            if !record.error.is_empty() && reader {
                let text = crate::legacy_messages::current_message(
                    &record.platform,
                    &record.error,
                    &locale,
                );
                if text == record.error {
                    out.push(record);
                    continue;
                }
                if self.will_read(&record.platform) {
                    record.error = text;
                    record.error_kind = KIND_EARLIER_VERSION.into();
                    out.push(record);
                    continue;
                }
            } else if reader {
                // After a change of the account, the next read brings the balance of the new one.
                let signed_in = signed_in_to(&self.app, &record.platform);
                if signed_in.owner(&record.account_id) != Owner::Other {
                    out.push(record);
                }
                continue;
            }
            let Some(mut last) = last_balance(&self.app, record)? else {
                continue;
            };
            let (slug, account) = (&last.platform, &last.account_id);
            last.balance = self.rest_of(
                slug,
                account,
                &last.currency,
                last.balance,
                last.fx_rate_usd,
            );
            out.push(last);
        }
        Ok(out)
    }

    /// E02: Go `GetEarningsSummary`.
    pub fn get_earnings_summary(&self) -> Result<EarningsSummary, String> {
        self.app.ready()?;
        Ok(self.earnings_and_summary()?.1)
    }

    /// The rows and the summary of the same readings. A balance or a login that is saved while
    /// they are read is in both or in none, so they are read again then.
    pub(crate) fn earnings_and_summary(
        &self,
    ) -> Result<(Vec<store::StoredEarnings>, EarningsSummary), String> {
        let mut state = self.stored_state()?;
        let mut tries = 0;
        loop {
            let latest = self.latest_earnings()?;
            let summary = self.compute_earnings_summary_at(&latest, self.clock.now_ms());
            let now = self.stored_state()?;
            tries += 1;
            // Saves that never stop must not keep the window waiting. After each new balance
            // it reads again anyway.
            if now == state || tries == 5 {
                return Ok((latest, summary));
            }
            state = now;
        }
    }

    /// Changes with each reading, cash-out and login that this or another process saves.
    fn stored_state(&self) -> Result<(i64, i64), String> {
        self.app
            .with_store(|s| {
                let sql = "SELECT total_changes(), data_version FROM pragma_data_version";
                s.connection()
                    .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
            })?
            .map_err(|e: rusqlite::Error| e.to_string())
    }

    fn display_currency(&self) -> String {
        // From memory: the settings screen's read waits for the config lock, which another
        // process can hold.
        let disp = self
            .app
            .live_config()
            .map(|config| config.display_currency)
            .unwrap_or_default();
        if disp.is_empty() {
            "USD".to_owned()
        } else {
            disp
        }
    }

    /// Go `computeEarningsSummaryAt`.
    pub fn compute_earnings_summary_at(
        &self,
        earnings: &[store::StoredEarnings],
        now_ms: i64,
    ) -> EarningsSummary {
        let disp = self.display_currency();
        let mut summary = EarningsSummary {
            display_currency: disp.clone(),
            ..Default::default()
        };
        self.exchange.ensure_fresh();

        let today = epoch_day(now_ms);
        let Some(cutoff) = window_start(today) else {
            return summary;
        };

        // The daily closes and pool histories inside the window, read once. No new reading
        // comes for a service that ended, so its window stands still at its last one: the
        // balance does not drop out when it gets old.
        let mut ended_since: BTreeMap<String, Day> = BTreeMap::new();
        let (mut closes, mut accounts, pool_rows, raw_payouts) = self
            .app
            .with_store(|s| {
                let closes = cashpilot_readings::load_desktop(s).unwrap_or_default();
                for (stream, reading) in &closes {
                    let slug = stream.platform();
                    if self.discontinued(slug) {
                        // The closes are in the order of their days, so the last one stays.
                        let since = window_start(reading.day).unwrap_or(cutoff).min(cutoff);
                        ended_since.insert(slug.to_owned(), since);
                    }
                }
                let accounts = store::list_latest_account_balances(s.connection());
                let raw_payouts = store::list_payouts(s.connection(), "").unwrap_or_default();
                let mut pools: BTreeMap<String, Vec<PoolRow>> = BTreeMap::new();
                for (stream, reading) in &closes {
                    let slug = stream.platform();
                    let since = ended_since.get(slug).copied().unwrap_or(cutoff);
                    if reading.day < since
                        || pools.contains_key(slug)
                        || !fields::pool_address_hash(slug, None).1
                    {
                        continue;
                    }
                    let rows = cashpilot_readings::load_pool(s, slug, i64::MAX / 86_400)
                        .unwrap_or_default();
                    pools.insert(slug.to_owned(), rows);
                }
                (closes, accounts, pools, raw_payouts)
            })
            .unwrap_or_default();

        let in_window = |s: &Stream, r: &Reading| {
            r.day >= ended_since.get(s.platform()).copied().unwrap_or(cutoff)
        };

        // Per-series day -> close, and the platforms with an account in window.
        type Series = (String, String);
        let mut per_plat: BTreeMap<Series, Vec<&Reading>> = BTreeMap::new();
        let window_accounts: BTreeSet<String> = closes
            .iter()
            .filter(|(s, r)| in_window(s, r) && s.account_id().is_some_and(|a| !a.is_empty()))
            .map(|(s, _)| s.platform().to_owned())
            .collect();

        // The nodes here hold the Mysterium balance, and each cloud account that reads them
        // reads the same balance. So one account counts: the one that is signed in, or the
        // one read on the last day when the login does not name it.
        let myst = "mysterium";
        let signed_in = signed_in_to(&self.app, myst);
        let counted = if signed_in.named {
            signed_in.id
        } else {
            closes
                .iter()
                .rev()
                .filter(|(s, _)| s.platform() == myst)
                .find_map(|(s, _)| s.account_id().filter(|a| !a.is_empty()))
                .unwrap_or_default()
                .to_owned()
        };
        // A reading without an account is from before accounts were kept.
        closes.retain(|(s, _)| {
            s.platform() != myst
                || matches!(s.account_id(), None | Some(""))
                || s.account_id() == Some(&counted)
        });
        accounts.retain(|b| b.platform != myst || b.account_id == counted);

        for (stream, reading) in &closes {
            if !in_window(stream, reading) {
                continue;
            }
            let account = stream.account_id().unwrap_or_default().to_owned();
            per_plat
                .entry((stream.platform().to_owned(), account))
                .or_default()
                .push(reading);
        }

        for b in accounts {
            let (slug, account) = (&b.platform, &b.account_id);
            let balance = self.rest_of(slug, account, &b.currency, b.balance, b.fx_rate_usd);
            summary.accounts.push(AccountBalance {
                pool: !b.pool_address_hash.is_empty(),
                platform: b.platform,
                account_id: b.account_id,
                day: b.day,
                balance,
                currency: b.currency,
            });
        }
        summary.accounts.sort_by(|x, y| {
            (x.platform.as_str(), x.account_id.as_str())
                .cmp(&(y.platform.as_str(), y.account_id.as_str()))
        });

        // E16: the configured payout address's current balance per pool, selected ONLY
        // from rows inside the reporting window (full pool history stays for step sums).
        let mut active_pool: BTreeMap<String, Option<PoolRow>> = BTreeMap::new();
        for (slug, rows) in &pool_rows {
            let since = ended_since.get(slug).copied().unwrap_or(cutoff);
            let window_rows: Vec<PoolRow> = rows
                .iter()
                .filter(|r| r.reading.day >= since)
                .cloned()
                .collect();
            let active = match self.app.get_credentials(slug) {
                Ok(creds) => {
                    let hash = fields::pool_address_hash(slug, Some(&creds)).0;
                    cashpilot_desktop_pools::active(&window_rows, &hash).cloned()
                }
                Err(_) => None,
            };
            active_pool.insert(slug.clone(), active);
        }

        let mut total = 0.0;
        // What only "Earned all time" has.
        let mut not_in_total = 0.0;
        let (mut priced, mut unpriced) = (0, 0);
        for ((platform, account), days) in &per_plat {
            let Some(last) = days.last() else { continue };
            let (mut cur, mut bal, mut rate) =
                (last.currency.clone(), last.balance, last.fx_rate_usd);
            if let Some(active) = active_pool.get(platform) {
                let Some(active) = active else { continue };
                if active.stream.account_id().unwrap_or_default() != account {
                    continue;
                }
                cur = active.reading.currency.clone();
                bal = active.reading.balance;
                rate = active.reading.fx_rate_usd;
            } else if account.is_empty() && window_accounts.contains(platform) {
                // An unassigned close is not evidence of another current account.
                continue;
            }
            bal = self.rest_of(platform, account, &cur, bal, rate);
            let counts = DISCONTINUED_COUNTS_IN_TOTAL || !ended_since.contains_key(platform);
            if self.exchange.is_points(&cur) {
                if !counts {
                    continue;
                }
                summary.points.push(PointsBalance {
                    platform: platform.clone(),
                    name: self.service_name(platform),
                    balance: bal,
                    currency: cur,
                });
                continue;
            }
            if let Some(conv) = self.exchange.to_display(bal, &cur, &disp) {
                *(if counts {
                    &mut total
                } else {
                    &mut not_in_total
                }) += conv;
                priced += 1;
                continue;
            }
            unpriced += 1;
            summary.rates_stale = true;
        }
        summary.total = total;
        summary.total_known = priced > 0 || unpriced == 0;
        self.add_lifetime(&mut summary, not_in_total);

        // E15: today, month and the 30-day chart from desktop-periods.
        // Normalize both readings and payouts through one canonical currency rule so
        // renamed tickers (such as DVPN -> P2P) match consistently across both sides.
        let canonical_unit = |slug: &str, unit: &str| -> String {
            self.catalog.get(slug).map_or_else(
                || unit.to_owned(),
                |svc| svc.cashout.canonical_currency(unit),
            )
        };
        let rows: Vec<(Stream, Reading)> = closes
            .into_iter()
            .filter(|(s, _)| !pool_rows.contains_key(s.platform()))
            .map(|(s, mut r)| {
                r.currency = canonical_unit(s.platform(), &r.currency);
                (s, r)
            })
            .collect();
        let pools: Vec<PoolRow> = pool_rows
            .into_values()
            .flatten()
            .map(|mut row| {
                row.reading.currency = canonical_unit(row.stream.platform(), &row.reading.currency);
                row
            })
            .collect();
        let payout_entries: Vec<(String, Day, f64, String)> = raw_payouts
            .iter()
            .filter_map(|p| {
                let day = cashpilot_earnings::parse_utc_day(&p.paid_on)?;
                let unit = canonical_unit(&p.platform, &p.currency);
                Some((p.platform.clone(), day, p.amount, unit))
            })
            .collect();
        let period_payouts: Vec<cashpilot_desktop_periods::DesktopPayout<'_>> = payout_entries
            .iter()
            .map(
                |(platform, day, amount, currency)| cashpilot_desktop_periods::DesktopPayout {
                    platform,
                    day: *day,
                    amount: *amount,
                    currency,
                },
            )
            .collect();
        let mut rates = self.exchange.pricing_rates();
        let period_slugs: BTreeSet<&str> = rows
            .iter()
            .map(|(s, _)| s.platform())
            .chain(pools.iter().map(|r| r.stream.platform()))
            .chain(payout_entries.iter().map(|(p, _, _, _)| p.as_str()))
            .collect();
        for slug in period_slugs {
            let Some(svc) = self.catalog.get(slug) else {
                continue;
            };
            let canon = svc.cashout.currency.trim().to_ascii_uppercase();
            if canon.is_empty()
                || svc.cashout.currency_aliases.is_empty()
                || rates.to_usd(1.0, &canon).is_some()
            {
                continue;
            }
            for alias in &svc.cashout.currency_aliases {
                let alias_upper = alias.trim().to_ascii_uppercase();
                if let Some(&usd) = rates.crypto_usd.get(&alias_upper) {
                    rates.crypto_usd.insert(canon, usd);
                    break;
                }
                if let Some(&fiat) = rates.fiat.get(&alias_upper) {
                    rates.fiat.insert(canon, fiat);
                    break;
                }
            }
        }
        if let Ok(p) = cashpilot_desktop_periods::project_with_payouts(
            &rows,
            &pools,
            &period_payouts,
            today,
            &rates,
            &disp,
        ) {
            summary.today = p.today;
            summary.today_change = p.today_change;
            summary.month = p.month;
            summary.month_change = p.month_change;
            summary.daily = p
                .daily
                .into_iter()
                .map(|pt| DailyPoint {
                    day: pt.day,
                    amount: pt.amount,
                })
                .collect();
        }

        // Breakdown: every service's latest record, error rows included.
        for rec in earnings {
            let mut se = ServiceEarning {
                platform: rec.platform.clone(),
                name: rec.platform.clone(),
                balance: rec.balance,
                currency: rec.currency.clone(),
                error: rec.error.clone(),
                ..Default::default()
            };
            // A balance that no reader can refresh, or that may be of an earlier login.
            let current = crate::legacy_messages::has_reader(&rec.platform)
                && !self.discontinued(&rec.platform)
                && signed_in_to(&self.app, &rec.platform).owner(&rec.account_id) == Owner::Current;
            if !current && rec.error.is_empty() {
                se.as_of = rec.created_at.clone();
            }
            let mut cash = crate::Cashout::default();
            if let Some(svc) = self.catalog.get(&rec.platform) {
                se.name = svc.name;
                cash = svc.cashout;
            }
            if self.exchange.convertible(&rec.currency) {
                se.convertible = true;
                if let Some(conv) = self.exchange.to_display(rec.balance, &rec.currency, &disp) {
                    se.balance_display = conv;
                }
            }
            let mut cp = CashoutProgress {
                min_amount: cash.min_amount,
                min_exclusive: cash.min_exclusive,
                currency: cash.currency.clone(),
                method: cash.method.clone(),
                dashboard_url: cash.dashboard_url.clone(),
                notes: cash.notes.clone(),
                // An old balance does not say that a payout is ready today.
                comparable: current && rec.currency == cash.currency,
                ..Default::default()
            };
            if cp.comparable
                && cash.min_after_first > 0.0
                && meets_cashout_minimum(rec.balance, cash.min_after_first, cash.min_exclusive)
                && !meets_cashout_minimum(rec.balance, cash.min_amount, cash.min_exclusive)
            {
                // Repocket's lower minimum needs proof from the current account.
                cp.comparable = false;
            }
            if cp.comparable && cp.min_amount > 0.0 {
                cp.percent = (rec.balance / cp.min_amount * 100.0).clamp(0.0, 100.0);
                cp.eligible = meets_cashout_minimum(rec.balance, cp.min_amount, cp.min_exclusive);
            }
            se.cashout = cp;
            summary.breakdown.push(se);
        }

        summary.rates_stale = summary.rates_stale || self.exchange.stale();
        let snap = self.exchange.snapshot();
        let mut fiat: BTreeSet<String> = BTreeSet::from(["USD".to_owned()]);
        fiat.extend(snap.fiat.keys().filter(|c| !c.is_empty()).cloned());
        summary.fiat_currencies = fiat.into_iter().collect();
        summary.rates_updated = snap.last_updated;
        summary
    }

    /// Go `serviceName` (`app.go:1400-1407`).
    pub fn service_name(&self, slug: &str) -> String {
        self.catalog
            .get(slug)
            .map(|s| s.name)
            .unwrap_or_else(|| slug.to_owned())
    }
}

/// UTC `YYYY-MM-DD` of an epoch day (exposed for tests).
pub fn epoch_day_string(day: Day) -> String {
    day_string(day)
}
