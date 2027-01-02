//! E04 `ListPayouts`, E05 `RecordPayout`, E06 `RemovePayout` and the lifetime
//! figures of the summary (Go `payouts.go` at `9aeb83bc`).

use crate::summary::EarningsSummary;
use crate::{EarningsApp, fields, store};
use serde_json::json;

/// Go `strconv.Quote` for the error text.
pub fn go_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{07}' => out.push_str("\\a"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\u{0b}' => out.push_str("\\v"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Go `time.Parse("2006-01-02", s)`: exactly four year digits and two month and
/// day digits, in range.
pub fn parse_go_date(s: &str) -> Option<chrono::NaiveDate> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| -> Option<u32> {
        let part = &s[r];
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    chrono::NaiveDate::from_ymd_opt(digits(0..4)? as i32, digits(5..7)?, digits(8..10)?)
}

/// Go `time.Time.Format(time.RFC3339Nano)` in UTC for a Unix-ms instant.
pub fn rfc3339_nano(ms: i64) -> String {
    let Some(t) = chrono::DateTime::from_timestamp_millis(ms) else {
        return String::new();
    };
    let base = t.format("%Y-%m-%dT%H:%M:%S").to_string();
    let frac = ms.rem_euclid(1000);
    if frac == 0 {
        return format!("{base}Z");
    }
    let mut digits = format!("{frac:03}");
    while digits.ends_with('0') {
        digits.pop();
    }
    format!("{base}.{digits}Z")
}

/// UTC `2006-01-02` of a Unix-ms instant.
pub fn utc_day(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

impl EarningsApp {
    /// E04: Go `ListPayouts` (`payouts.go:25-36`). Currencies resolve retired
    /// tickers; the store's error is returned with the list read so far.
    pub fn list_payouts(&self, slug: &str) -> Result<Vec<store::Payout>, String> {
        self.app.ready()?;
        let mut paid = self
            .app
            .with_store(|s| store::list_payouts(s.connection(), slug))?
            .map_err(|e| e.to_string())?;
        for p in &mut paid {
            if let Some(svc) = self.catalog.get(&p.platform) {
                p.currency = svc.cashout.canonical_currency(&p.currency);
            }
        }
        Ok(paid)
    }

    /// E05: Go `RecordPayout` (`payouts.go:41-46`).
    pub fn record_payout(
        &self,
        slug: &str,
        amount: f64,
        currency: &str,
        method: &str,
        date: &str,
    ) -> Result<store::Payout, String> {
        self.app.ready()?;
        self.record_payout_at(slug, amount, currency, method, date, self.clock.now_ms())
    }

    /// E06: Go `RemovePayout` (`payouts.go:49-65`).
    pub fn remove_payout(&self, id: i64) -> Result<(), String> {
        self.app.ready()?;
        let removed = self
            .app
            .with_store_mut(|s| s.write(|tx| Ok(store::delete_payout(tx, id)?)))?
            .map_err(|e| e.to_string())?;
        if !removed {
            return Err(self.t("go.app.payout.notFound", &[]));
        }
        Ok(())
    }

    /// Go `recordPayout` (`payouts.go:67-148`).
    pub fn record_payout_at(
        &self,
        slug: &str,
        amount: f64,
        currency: &str,
        method: &str,
        date: &str,
        now_ms: i64,
    ) -> Result<store::Payout, String> {
        let locale = self.locale();
        let svc = if crate::catalog::is_custom_slug(slug) {
            let active = self
                .app
                .with_store(|s| store::is_active_custom_service(s.connection(), slug))?
                .map_err(|e| e.to_string())?;
            if !active {
                return Err(self.t("go.app.payout.unknownService", &[("slug", &go_quote(slug))]));
            }
            self.catalog
                .get(slug)
                .unwrap_or_else(|| crate::ServiceMeta {
                    slug: slug.to_owned(),
                    custom: true,
                    ..Default::default()
                })
        } else {
            let Some(svc) = self.catalog.get(slug) else {
                return Err(self.t("go.app.payout.unknownService", &[("slug", &go_quote(slug))]));
            };
            svc
        };
        if !amount.is_finite() || amount <= 0.0 {
            return Err(self.t("go.app.payout.amount", &[]));
        }
        let method = method.trim();
        if method.chars().count() > 40 {
            return Err(cashpilot_desktop_app::i18n::t_params(
                &locale,
                "go.app.payout.methodLong",
                &json!({"n": 40}),
            ));
        }
        let today = utc_day(now_ms);
        let date = date.trim();
        if !date.is_empty() {
            let Some(day) = parse_go_date(date) else {
                return Err(self.t("go.app.payout.dateInvalid", &[("format", "YYYY-MM-DD")]));
            };
            if day.format("%Y-%m-%d").to_string() > today {
                return Err(self.t("go.app.payout.dateFuture", &[]));
            }
        }
        let mut currency = currency.trim().to_uppercase();
        if currency.len() > 12 {
            return Err(cashpilot_desktop_app::i18n::t_params(
                &locale,
                "go.app.payout.currencyLong",
                &json!({"n": 12}),
            ));
        }
        if currency.is_empty() && !svc.cashout.prefer_payout_currency {
            currency = self.balance_currency(slug)?.trim().to_uppercase();
        }
        if currency.is_empty() {
            currency = svc.cashout.currency.trim().to_uppercase();
        }
        if currency.is_empty() {
            return Err(self.t("go.app.payout.currencyNeeded", &[]));
        }
        let currency = svc.cashout.canonical_currency(&currency);
        // Only today's quote exists; a past cash-out stays unpriced.
        let mut rate = None;
        if currency == "USD" {
            rate = Some(1.0);
        } else if date.is_empty() || date == today {
            if let Some(r) = self.exchange.fresh_usd_rate(&currency) {
                rate = Some(r);
            } else if currency == svc.cashout.currency {
                for alias in &svc.cashout.currency_aliases {
                    if let Some(r) = self.exchange.fresh_usd_rate(alias) {
                        rate = Some(r);
                        break;
                    }
                }
            }
        }
        let payout = store::Payout {
            platform: slug.to_owned(),
            amount,
            currency,
            fx_rate_usd: rate,
            method: method.to_owned(),
            paid_on: date.to_owned(),
            ..Default::default()
        };
        let created = rfc3339_nano(now_ms);
        self.app
            .with_store_mut(|s| {
                s.write(|tx| Ok(store::add_payout(tx, payout.clone(), &today, &created)?))
            })?
            .map_err(|e| e.to_string())
    }

    /// Go `balanceCurrency` (`payouts.go:150-166`).
    pub fn balance_currency(&self, slug: &str) -> Result<String, String> {
        let (_, pool) = fields::pool_address_hash(slug, None);
        let mut hash = String::new();
        if pool {
            let creds = self.app.get_credentials(slug).map_err(|e| e.to_string())?;
            hash = fields::pool_address_hash(slug, Some(&creds)).0;
            if hash.is_empty() {
                return Ok(String::new());
            }
        }
        self.app
            .with_store(|s| store::latest_balance_currency(s.connection(), slug, pool, &hash))?
            .map_err(|e| e.to_string())
    }

    /// Go `addLifetime` (`payouts.go:168-193`). `not_in_total` is money that was earned and
    /// that the total leaves out.
    pub(crate) fn add_lifetime(&self, summary: &mut EarningsSummary, not_in_total: f64) {
        let Ok(Ok(payouts)) = self
            .app
            .with_store(|s| store::list_payouts(s.connection(), ""))
        else {
            return;
        };
        let mut paid = 0.0;
        let mut unpriced = 0;
        for p in &payouts {
            let Some(rate) = p.fx_rate_usd else {
                unpriced += 1;
                continue;
            };
            let Some(conv) = self
                .exchange
                .from_usd(p.amount * rate, &summary.display_currency)
            else {
                return;
            };
            paid += conv;
            if !paid.is_finite() {
                return;
            }
        }
        summary.unpriced_payouts = unpriced;
        summary.paid_out = Some(paid);
        if summary.total_known {
            let all = summary.total + not_in_total + paid;
            if all.is_finite() {
                summary.earned_all_time = Some(all);
            }
        }
    }
}
