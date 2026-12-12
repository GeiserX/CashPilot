//! View projection for a host-selected Leptos rendering mode.
use crate::{Dashboard, Status, Valuation};
use cashpilot_i18n::{Catalog, decimal, direction};
use cashpilot_ui::{self as ui, Amount, DailyBar, Direction, Labels, Service, Snapshot, Total};

/// Use either host's existing plain-text messages, including its English
/// fallback. The host supplies a catalog for the same locale as the page.
pub fn labels(catalog: &Catalog<'_>) -> Labels {
    let language = catalog.locale();
    let text = |web: &str, desktop: &str| {
        catalog
            .lookup(web)
            .or_else(|| catalog.lookup(desktop))
            .unwrap_or(web)
            .to_owned()
    };
    Labels {
        language: language.to_owned(),
        direction: match direction(language) {
            "rtl" => Direction::Rtl,
            _ => Direction::Ltr,
        },
        title: text("dashboard.heading", "main.dashboard.title"),
        balance: text("dashboard.money.balance", "main.dashboard.balance"),
        priced: text("base.total.title", "total.caption.ok"),
        partial: text("app.coll.incomplete", "total.caption.stale"),
        unpriced: text("app.status.unknown", "total.caption.unpriced"),
        no_readings: text("dashboard.money.no_readings", "attention.tag.noReading"),
        daily: catalog
            .lookup("dashboard.chart.title")
            .unwrap_or("Earned per day")
            .to_owned(),
        services: text("dashboard.services.title", "main.dashboard.services"),
        service: text("app.col.service", "services.col.service"),
        status: text("app.col.status", "services.col.status"),
        native_balance: text("app.col.balance", "services.col.balance"),
        running: text("app.status.running", "usage.up"),
        stopped: text("app.status.stopped", "usage.down"),
        elsewhere: text("app.status.external", "services.elsewhere.badge"),
        unknown: text("app.status.unknown", "services.statusUnknown"),
        missing: text("app.row.no_reading", "services.noReading"),
        empty: text("app.services.empty_title", "services.empty.title"),
    }
}

impl From<Status> for ui::Status {
    fn from(status: Status) -> Self {
        match status {
            Status::Running => Self::Running,
            Status::Stopped => Self::Stopped,
            Status::Elsewhere => Self::Elsewhere,
            Status::Unknown => Self::Unknown,
        }
    }
}

fn native_number(language: &str, value: f64) -> String {
    // Keep small token readings visible and avoid padding ordinary balances.
    let digits = value
        .to_string()
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len());
    decimal(language, value, digits.max(2))
}

fn project_earnings(data: &Dashboard, language: &str) -> (Total, Vec<DailyBar>) {
    let Some(summary) = &data.summary else {
        return (Total::Unpriced, vec![]);
    };
    let amount = |n| Amount::new(n, summary.currency(), |n| decimal(language, n, 2));
    let total = match summary.valuation() {
        Valuation::NoReadings => Total::NoReadings,
        Valuation::Unpriced => Total::Unpriced,
        Valuation::Partial(n) => amount(n).map_or(Total::Unpriced, Total::Partial),
        Valuation::Priced(n) => amount(n).map_or(Total::Unpriced, Total::Priced),
    };
    if matches!(total, Total::NoReadings | Total::Unpriced) {
        return (total, vec![]);
    }

    // Dropping a single invalid day would close a gap in the timeline.
    let daily = data
        .daily
        .iter()
        .map(|point| {
            if point.date.trim().is_empty() || point.amount < 0.0 {
                return None;
            }
            Some(DailyBar {
                date: point.date.clone(),
                amount: amount(point.amount)?,
                value: point.amount,
            })
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    (total, daily)
}

/// Produce both component props from one payload and locale. Never infer the
/// headline from the visible rows, which may span currencies and points.
pub fn project(data: &Dashboard, catalog: &Catalog<'_>) -> (Snapshot, Labels) {
    let language = catalog.locale();
    let (total, daily) = project_earnings(data, language);
    let services = data
        .services
        .iter()
        .map(|row| Service {
            name: row.name.clone(),
            status: row.status.into(),
            native: row
                .balance
                .and_then(|n| Amount::new(n, row.unit(), |n| native_number(language, n))),
        })
        .collect();
    (
        Snapshot {
            total,
            services,
            daily,
        },
        labels(catalog),
    )
}

#[cfg(test)]
mod tests {
    use super::native_number;

    #[test]
    fn native_precision_survives_localization() {
        assert_eq!(native_number("en", 0.0), "0.00");
        assert_eq!(native_number("es", 1e-12), "0,000000000001");
        assert_eq!(native_number("es", 2.5), "2,50");
    }
}
