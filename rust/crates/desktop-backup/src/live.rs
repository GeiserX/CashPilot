//! What the import and the income export read and write in the running app: its catalog, its
//! database and its exchange rates.

use std::collections::BTreeMap;
use std::sync::Arc;

use cashpilot_desktop_app::i18n::t;
use cashpilot_desktop_earnings::exchange::DailyRatesError;
use cashpilot_desktop_earnings::live_catalog::WrongField;
use cashpilot_desktop_earnings::store::{income_daily_readings, list_payouts};
use cashpilot_desktop_earnings::{EarningsApp, LiveEarningsCatalog};
use cashpilot_desktop_services::deploy_rules::{expand_udp_range, is_retired_status, ui_bindings};
use cashpilot_earnings::{Day, Ledger, Reading, Stream};
use cashpilot_income_export::{Rates, parse_day};

use crate::host::AppContext;
use crate::importers::{ImportCatalogService, ImportHost, catalog_service_from_catalog};
use crate::income::{IncomeHistory, PayoutRow, RatesError, ServiceReport};
use crate::store::is_deployed;

/// The running app, for [`crate::importers`] and [`crate::income`].
pub struct Live {
    earnings: Arc<EarningsApp>,
    catalog: Arc<LiveEarningsCatalog>,
}

impl Live {
    /// `catalog` is the one that `earnings` was made with.
    pub fn new(earnings: Arc<EarningsApp>, catalog: Arc<LiveEarningsCatalog>) -> Self {
        Self { earnings, catalog }
    }

    fn text(&self, key: &str, args: &[(&str, &str)]) -> String {
        t(&AppContext::locale(&**self.earnings.app()), key, args)
    }

    /// The category, and whether the service pays from a pool.
    fn kind(&self, slug: &str) -> (String, bool) {
        let service = self.catalog.shared_catalog().get(slug);
        service.map_or_else(Default::default, |s| {
            let pool = s.data().pointer("/collector/accrual");
            (
                s.category().to_owned(),
                pool.is_some_and(|accrual| accrual == "pool"),
            )
        })
    }

    /// Go `checkPublished`: the values that open ports must be ones that can be opened.
    fn check_published(&self, slug: &str, values: &BTreeMap<String, String>) -> Result<(), String> {
        let service = self.catalog.shared_catalog().get(slug);
        let Some(docker) = service.and_then(|s| s.data().get("docker")) else {
            return Ok(());
        };
        let value = |name: &str| {
            let typed = values.get(name).filter(|v| !v.is_empty());
            typed.cloned().unwrap_or_else(|| {
                let mut fields = docker["env"].as_array().into_iter().flatten();
                let field = fields.find(|f| f["key"] == name);
                let default = field.and_then(|f| f["default"].as_str());
                default.unwrap_or_default().to_owned()
            })
        };
        let wrong = |name: &str, why: String| format!("invalid value for field: {name}: {why}");
        if let Some(name) = docker["ui_port"]["env"].as_str() {
            ui_bindings(&value(name)).map_err(|why| wrong(name, why))?;
        }
        let range = &docker["udp_port_range"];
        if let Some(name) = range["env"].as_str() {
            let most = range["max_ports"].as_i64().unwrap_or(0);
            let most = i32::try_from(most).unwrap_or(0);
            expand_udp_range(&value(name), most).map_err(|why| wrong(name, why))?;
        }
        Ok(())
    }
}

impl ImportHost for Live {
    fn get_service(&self, slug: &str) -> Option<ImportCatalogService> {
        catalog_service_from_catalog(self.catalog.shared_catalog(), slug)
    }

    fn is_deployed(&self, slug: &str) -> bool {
        let app = self.earnings.app();
        matches!(app.with_conn(|c| is_deployed(c, slug)), Ok(Ok(true)))
    }

    /// Go `Manager.ValidateCredentials`.
    fn validate_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        let Some(service) = self.get_service(slug) else {
            return Err(self.text("go.services.unknownService", &[("slug", slug)]));
        };
        let name = ("name", service.name.as_str());
        if service.manual_only {
            return Err(self.text("go.services.manual", &[name]));
        }
        if is_retired_status(&service.status) {
            let status = format!("{:?}", service.status);
            return Err(self.text("go.services.retired", &[name, ("status", &status)]));
        }
        match self.catalog.wrong_field(slug, values) {
            Some(WrongField::Missing(field)) => {
                Err(self.text("go.services.missingField", &[("field", field)]))
            }
            Some(WrongField::Invalid(field)) => {
                Err(self.text("go.services.invalidField", &[("field", field)]))
            }
            None => self.check_published(slug, values),
        }
    }

    fn save_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.earnings.save_credentials_locked(slug, values)
    }

    fn clear_removed_mark(&self, slug: &str) {
        self.earnings.clear_removed_mark(slug);
    }
}

fn iso(day: Day) -> String {
    crate::status::rfc3339(day * 86_400)[..10].to_owned()
}

impl IncomeHistory for Live {
    /// Go `ListIncomeDailyReadings` and `ListPayoutsInRange`. Each account and each payout
    /// address of a service is counted by itself, so a change of either is not income.
    fn history(
        &self,
        start: Option<Day>,
        end: Day,
    ) -> Result<(Vec<ServiceReport>, Vec<PayoutRow>), String> {
        let (first, last) = (start.map(iso).unwrap_or_default(), iso(end));
        // One transaction, so the rows and the payouts are of the same moment.
        // Read full history without cutting at `end` so every confirmed payout is
        // allocated once across the whole history and never counted in two exports.
        let (rows, all_payouts) = self
            .earnings
            .app()
            .with_conn(|c| {
                let tx = c.unchecked_transaction()?;
                let mut payouts = list_payouts(&tx, "")?;
                // `list_payouts` returns newest first; reverse to oldest first (`paid_on, id`).
                payouts.reverse();
                Ok((income_daily_readings(&tx, "")?, payouts))
            })?
            .map_err(|e: rusqlite::Error| e.to_string())?;

        let unreadable = |slug: &str| format!("the saved earnings of {slug} cannot be read");
        // Keep one ledger per platform with distinct source keys per (account, pool hash)
        // so each account/address keeps its own baseline while every payout is allocated once.
        let mut ledgers: BTreeMap<String, Ledger> = BTreeMap::new();
        for row in rows {
            let currency = match row.currency.trim() {
                "" => "USD".to_owned(),
                unit => unit.to_uppercase(),
            };
            let reading = Reading {
                day: parse_day(&row.day).map_err(|_| unreadable(&row.platform))?,
                balance: row.balance,
                currency,
                earned: None,
                fx_rate_usd: row.fx_rate_usd,
            };
            let source = format!("desktop:{}:{}", row.account_id, row.pool_address_hash);
            let stream =
                Stream::new(&row.platform, &source, None).map_err(|_| unreadable(&row.platform))?;
            let saved = ledgers
                .entry(row.platform)
                .or_default()
                .upsert(&stream, reading);
            saved.map_err(|_| unreadable(stream.platform()))?;
        }
        for p in &all_payouts {
            if let Some(ledger) = ledgers.get_mut(&p.platform)
                && let Some(day) = cashpilot_earnings::parse_utc_day(&p.paid_on)
            {
                let currency = match p.currency.trim() {
                    "" => "USD".to_owned(),
                    unit => unit.to_uppercase(),
                };
                let _ = ledger.add_payout(
                    &p.platform,
                    cashpilot_earnings::Payout {
                        day,
                        amount: p.amount,
                        currency,
                    },
                );
            }
        }
        let reports = ledgers.into_iter().map(|(slug, ledger)| {
            let (category, pool) = self.kind(&slug);
            ServiceReport {
                report: ledger.report(&slug, end),
                slug,
                category,
                pool,
            }
        });
        let payouts = all_payouts
            .into_iter()
            .filter(|p| (first.is_empty() || p.paid_on >= first) && p.paid_on <= last)
            .map(|p| {
                let (category, pool) = self.kind(&p.platform);
                PayoutRow {
                    slug: p.platform,
                    category,
                    pool,
                    id: p.id,
                    confirmed: true,
                    paid_on: p.paid_on,
                    currency: p.currency,
                    amount: p.amount,
                    fx_rate_usd: p.fx_rate_usd,
                    method: p.method,
                }
            });
        Ok((reports.collect(), payouts.collect()))
    }

    /// Waits for the network, so the export runs on a blocking thread of the runtime.
    fn daily_fiat_rates(&self, currency: &str, first: Day, end: Day) -> Result<Rates, RatesError> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| RatesError::Failed)?;
        let exchange = self.earnings.exchange();
        runtime
            .block_on(exchange.fetch_daily_fiat_rates(currency, first, end))
            .map_err(|why| match why {
                DailyRatesError::UnknownFiat => RatesError::UnknownFiat,
                DailyRatesError::Unavailable => RatesError::Failed,
            })
    }
}
