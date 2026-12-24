//! E02 `GetEarningsSummary` (Go `app.go:1029-1392` at `9aeb83bc`), with E15
//! (periods and charts, `desktop-periods`) and E16 (pool holdings across
//! address changes, `desktop-pools`) wired in.

use crate::{EarningsApp, fields, store};
use cashpilot_earnings::{Day, Reading, Stream};
use cashpilot_readings::PoolRow;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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
fn window_start(today: Day) -> Option<Day> {
    use chrono::Datelike;
    let date = chrono::DateTime::from_timestamp(today.checked_mul(86_400)?, 0)?.date_naive();
    let before_month = today - Day::from(date.day());
    let bm = chrono::DateTime::from_timestamp(before_month.checked_mul(86_400)?, 0)?.date_naive();
    let before_previous = before_month - Day::from(bm.day());
    Some(before_previous - 7)
}

impl EarningsApp {
    /// Return each platform's latest reading and update obsolete missing-key messages.
    /// For services without a reader, show the last successful balance if one exists.
    pub fn latest_earnings(&self) -> Result<Vec<store::StoredEarnings>, String> {
        let locale = self.locale();
        self.app.with_store(|s| {
            let conn = s.connection();
            let all = store::list_latest_earnings(conn);
            let mut out = Vec::with_capacity(all.len());
            for mut record in all {
                if !record.error.is_empty() && !crate::legacy_messages::has_reader(&record.platform)
                {
                    if let Some(earlier) =
                        store::latest_successful_earning(conn, &record.platform, None)
                            .map_err(|e| e.to_string())?
                    {
                        out.push(earlier);
                    }
                    continue;
                }
                if !record.error.is_empty() {
                    record.error = crate::legacy_messages::current_message(
                        &record.platform,
                        &record.error,
                        &locale,
                    );
                }
                out.push(record);
            }
            Ok(out)
        })?
    }

    /// E02: Go `GetEarningsSummary`.
    pub fn get_earnings_summary(&self) -> Result<EarningsSummary, String> {
        self.app.ready()?;
        let latest = self.latest_earnings()?;
        Ok(self.compute_earnings_summary_at(&latest, self.clock.now_ms()))
    }

    fn display_currency(&self) -> String {
        let disp = self
            .app
            .get_settings_state()
            .map(|s| s.config.display_currency)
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

        // The daily closes and pool histories inside the window, read once.
        let (closes, accounts, pool_rows) = self
            .app
            .with_store(|s| {
                let closes = cashpilot_readings::load_desktop(s).unwrap_or_default();
                let accounts = store::list_latest_account_balances(s.connection());
                let mut pools: BTreeMap<String, Vec<PoolRow>> = BTreeMap::new();
                for (stream, reading) in &closes {
                    let slug = stream.platform();
                    if reading.day < cutoff
                        || pools.contains_key(slug)
                        || !fields::pool_address_hash(slug, None).1
                    {
                        continue;
                    }
                    let rows = cashpilot_readings::load_pool(s, slug, i64::MAX / 86_400)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|r| r.reading.day >= cutoff)
                        .collect();
                    pools.insert(slug.to_owned(), rows);
                }
                (closes, accounts, pools)
            })
            .unwrap_or_default();

        // Per-series day -> close, and the platforms with an account in window.
        type Series = (String, String);
        let mut per_plat: BTreeMap<Series, Vec<&Reading>> = BTreeMap::new();
        let mut window_accounts: BTreeSet<String> = BTreeSet::new();
        for (stream, reading) in &closes {
            if reading.day < cutoff {
                continue;
            }
            let account = stream.account_id().unwrap_or_default().to_owned();
            if !account.is_empty() {
                window_accounts.insert(stream.platform().to_owned());
            }
            per_plat
                .entry((stream.platform().to_owned(), account))
                .or_default()
                .push(reading);
        }

        for b in accounts {
            summary.accounts.push(AccountBalance {
                pool: !b.pool_address_hash.is_empty(),
                platform: b.platform,
                account_id: b.account_id,
                day: b.day,
                balance: b.balance,
                currency: b.currency,
            });
        }
        summary.accounts.sort_by(|x, y| {
            (x.platform.as_str(), x.account_id.as_str())
                .cmp(&(y.platform.as_str(), y.account_id.as_str()))
        });

        // E16: the configured payout address's current balance per pool.
        let mut active_pool: BTreeMap<String, Option<PoolRow>> = BTreeMap::new();
        for (slug, rows) in &pool_rows {
            let active = match self.app.get_credentials(slug) {
                Ok(creds) => {
                    let hash = fields::pool_address_hash(slug, Some(&creds)).0;
                    cashpilot_desktop_pools::active(rows, &hash).cloned()
                }
                Err(_) => None,
            };
            active_pool.insert(slug.clone(), active);
        }

        let mut total = 0.0;
        let (mut priced, mut unpriced) = (0, 0);
        for ((platform, account), days) in &per_plat {
            let Some(last) = days.last() else { continue };
            let (mut cur, mut bal) = (last.currency.clone(), last.balance);
            if let Some(active) = active_pool.get(platform) {
                let Some(active) = active else { continue };
                if active.stream.account_id().unwrap_or_default() != account {
                    continue;
                }
                cur = active.reading.currency.clone();
                bal = active.reading.balance;
            } else if account.is_empty() && window_accounts.contains(platform) {
                // An unassigned close is not evidence of another current account.
                continue;
            }
            if self.exchange.is_points(&cur) {
                summary.points.push(PointsBalance {
                    platform: platform.clone(),
                    name: self.service_name(platform),
                    balance: bal,
                    currency: cur,
                });
                continue;
            }
            if let Some(conv) = self.exchange.to_display(bal, &cur, &disp) {
                total += conv;
                priced += 1;
                continue;
            }
            unpriced += 1;
            summary.rates_stale = true;
        }
        summary.total = total;
        summary.total_known = priced > 0 || unpriced == 0;
        self.add_lifetime(&mut summary);

        // E15: today, month and the 30-day chart from desktop-periods.
        let rows: Vec<(Stream, Reading)> = closes
            .into_iter()
            .filter(|(s, _)| !pool_rows.contains_key(s.platform()))
            .collect();
        let pools: Vec<PoolRow> = pool_rows.into_values().flatten().collect();
        let rates = self.exchange.pricing_rates();
        if let Ok(p) = cashpilot_desktop_periods::project(&rows, &pools, today, &rates, &disp) {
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
                comparable: rec.currency == cash.currency,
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
