//! B10 `ExportIncomeCSV`: the tax-ready income CSV for a date range, saved where the
//! user chooses. Port of Go `income_export.go` (CashPilot-Desktop 9aeb83bc) on the
//! shared `cashpilot-income-export` crate, which already matches Desktop's CSV.
//!
//! The ledger history and the fiat rates come through [`IncomeHistory`]: B19d's
//! earnings crate turns Desktop's readings into the ledger reports this needs.

use std::fs;
use std::path::{Path, PathBuf};

use cashpilot_desktop_app::i18n::t;
use cashpilot_earnings::{Day, Report};
use cashpilot_income_export::{Error, Payout, Provider, Rates, Request, Service};

use crate::host::{AppContext, Dialogs, FileFilter, SaveDialog};
use cashpilot_desktop_runtime::crypto::create_private_file;

use crate::state::{BindingError, sync_dir, write_beside};

/// One service's ledger report through the export's end.
pub struct ServiceReport {
    pub slug: String,
    pub category: String,
    /// The catalog says the service accrues in a pool (Go `Collector.Accrual == "pool"`).
    pub pool: bool,
    pub report: Report,
}

/// One payout row (Go `store.ListPayoutsInRange`).
pub struct PayoutRow {
    pub slug: String,
    pub category: String,
    pub pool: bool,
    pub id: i64,
    pub confirmed: bool,
    /// The paid-on day, `YYYY-MM-DD`.
    pub paid_on: String,
    pub currency: String,
    pub amount: f64,
    pub fx_rate_usd: Option<f64>,
    pub method: String,
}

/// Why the fiat rates could not be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatesError {
    /// The exchange does not know the currency (Go `exchange.ErrUnknownFiat`).
    UnknownFiat,
    /// Any other failure.
    Failed,
}

/// The income history and the fiat rates an export reads.
pub trait IncomeHistory {
    /// Every service's ledger report through `end` and the payouts in the range.
    fn history(
        &self,
        start: Option<Day>,
        end: Day,
    ) -> Result<(Vec<ServiceReport>, Vec<PayoutRow>), String>;
    /// USD-to-`currency` daily rates from `first` through `end` (Go
    /// `exchange.FetchDailyFiatRates`).
    fn daily_fiat_rates(&self, currency: &str, first: Day, end: Day) -> Result<Rates, RatesError>;
}

fn message(locale: &str, err: Error, currency: &str) -> String {
    match err {
        Error::InvalidDate => t(
            locale,
            "go.app.incomeExport.dateInvalid",
            &[("format", "YYYY-MM-DD")],
        ),
        Error::FutureEnd => t(locale, "go.app.incomeExport.endFuture", &[]),
        Error::ReversedRange => t(locale, "go.app.incomeExport.startAfterEnd", &[]),
        Error::InvalidCurrency => t(locale, "go.app.incomeExport.currencyInvalid", &[]),
        Error::UnknownFiat => t(
            locale,
            "go.app.incomeExport.unknownFiat",
            &[("currency", currency)],
        ),
        Error::RatesUnavailable | Error::UnknownFormat | Error::NoFinishedMonth => {
            t(locale, "go.app.incomeExport.ratesFailed", &[])
        }
    }
}

/// B10: build the income CSV for `[start, end]` in `currency` and save it where the
/// user chooses (Go `ExportIncomeCSV`). Empty start exports all history through end;
/// empty end is today (UTC); empty currency is USD. Returns the path written, or ""
/// when the dialog was dismissed.
pub fn export_income_csv(
    app: &impl AppContext,
    history: &dyn IncomeHistory,
    dialogs: &dyn Dialogs,
    start: &str,
    end: &str,
    currency: &str,
) -> Result<String, BindingError> {
    app.ready().map_err(BindingError::msg)?;
    let locale = app.locale();
    let today: Day = app.now().div_euclid(86_400);
    let coin = match currency.trim() {
        "" => "USD".to_owned(),
        c => c.to_uppercase(),
    };
    let request = Request::desktop(start, end, currency, today)
        .map_err(|e| BindingError::msg(message(&locale, e, &coin)))?;
    let (first, last) = request.window();
    let (reports, payouts) = history.history(first, last).map_err(BindingError::msg)?;
    let providers: Vec<Provider<'_>> = reports
        .iter()
        .map(|r| Provider {
            service: Service {
                slug: &r.slug,
                category: &r.category,
                pool: r.pool,
            },
            report: &r.report,
        })
        .collect();
    let rows: Vec<Payout<'_>> = payouts
        .iter()
        .map(|p| Payout {
            service: Service {
                slug: &p.slug,
                category: &p.category,
                pool: p.pool,
            },
            id: p.id,
            confirmed: p.confirmed,
            at: &p.paid_on,
            currency: &p.currency,
            amount: p.amount,
            fx_rate_usd: p.fx_rate_usd,
            method: &p.method,
        })
        .collect();
    let csv = request
        .build(&providers, &rows, |cur, first, end| {
            history
                .daily_fiat_rates(cur, first, end)
                .map_err(|e| match e {
                    RatesError::UnknownFiat => Error::UnknownFiat,
                    RatesError::Failed => Error::RatesUnavailable,
                })
        })
        .map_err(|e| BindingError::msg(message(&locale, e, &coin)))?;

    let path = dialogs
        .save(&SaveDialog {
            title: t(&locale, "go.app.incomeExport.saveTitle", &[]),
            default_filename: csv.filename.clone(),
            can_create_directories: true,
            filters: vec![FileFilter {
                display_name: t(
                    &locale,
                    "go.app.incomeExport.filter",
                    &[("patterns", "*.csv")],
                ),
                pattern: "*.csv".to_owned(),
            }],
        })
        .map_err(BindingError::msg)?;
    if path.trim().is_empty() {
        return Ok(String::new());
    }
    // Only this, because the dialog can be open for as long as the user likes.
    let written = app.change(|| write_private(Path::new(&path), csv.chunks.concat().as_bytes()));
    if let Err(err) = written.map_err(BindingError::msg)? {
        return Err(BindingError::msg(format!(
            "{}: {err}",
            t(&locale, "go.app.incomeExport.saveFailed", &[])
        )));
    }
    Ok(path)
}

/// Go `os.WriteFile` empties the file first, so a failed write there loses an earlier
/// export. Here the new file is complete before it takes the place of the old one, and
/// only the user can read it.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    write_whole(path, data, |_, new| create_private_file(new), sync_dir)
}

/// `create` makes the file that takes the place of the first path. It is empty, and has the
/// rights that it keeps.
pub(crate) fn write_whole(
    path: &Path,
    data: &[u8],
    create: impl FnOnce(&Path, &Path) -> std::io::Result<fs::File>,
    sync: impl Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let path = &behind_links(path)?;
    // A rename would replace a file that the user protected against changes.
    if fs::metadata(path).is_ok_and(|old| old.permissions().readonly()) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    match write_beside(path, data, |new| create(path, new), sync) {
        Err(e) if !e.committed => Err(e.source),
        // The file is there, whole and under its name. That its folder could not be synced
        // is no failed export: the user can make the file again at any time.
        _ => Ok(()),
    }
}

/// The file to write. Through a link that is the file it points at, also one that does not
/// exist yet, so the link always stays.
fn behind_links(path: &Path) -> std::io::Result<PathBuf> {
    let mut path = path.to_owned();
    // As many links as Linux follows, and what the last one points at.
    for _ in 0..=40 {
        if let Ok(real) = fs::canonicalize(&path) {
            return Ok(real);
        }
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
            return Ok(path);
        }
        let to = fs::read_link(&path)?;
        path = path.parent().unwrap_or(Path::new("")).join(to);
    }
    Err(std::io::Error::other("too many links"))
}

#[cfg(test)]
mod tests {
    use super::{create_private_file, write_whole};
    use std::io::{Error, ErrorKind};

    #[test]
    fn a_complete_export_is_no_failure_when_its_folder_cannot_be_synced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("income.csv");
        std::fs::write(&path, "earlier").unwrap();
        let failed = |_: &std::path::Path| Err(Error::other("the disk is gone"));
        let create = |_: &std::path::Path, new: &std::path::Path| create_private_file(new);
        write_whole(&path, b"new", create, failed).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");

        // What fails before the file has its name is still a failure.
        let nowhere = dir.path().join("missing").join("income.csv");
        let error = write_whole(&nowhere, b"new", create, failed).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
    }
}
