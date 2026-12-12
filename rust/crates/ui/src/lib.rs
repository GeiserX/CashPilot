//! Read-only dashboard shared by the web shell and desktop WebView.
//! The host supplies the priced summary, latest native readings and translations.
use leptos::{either::Either, prelude::*};

pub const DASHBOARD_CSS: &str = include_str!("dashboard.css");

#[derive(Clone, Copy, Debug)]
pub enum Direction {
    Ltr,
    Rtl,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ltr => "ltr",
            Self::Rtl => "rtl",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Labels {
    pub language: String,
    pub direction: Direction,
    pub title: String,
    pub balance: String,
    pub priced: String,
    pub partial: String,
    pub unpriced: String,
    pub no_readings: String,
    pub services: String,
    pub service: String,
    pub status: String,
    pub native_balance: String,
    pub running: String,
    pub stopped: String,
    pub elsewhere: String,
    pub unknown: String,
    pub missing: String,
    pub empty: String,
}

/// A display value, never used for arithmetic. Keep the current reading's unit
/// together with its amount, including when a service changes payout currency.
#[derive(Clone, Debug)]
pub struct Amount {
    number: String,
    unit: String,
}

impl Amount {
    /// The adapter controls precision and localization. Missing input should
    /// remain None. A measured zero is a valid number.
    pub fn new(value: f64, unit: &str, format: impl FnOnce(f64) -> String) -> Option<Self> {
        if !value.is_finite() || unit.trim().is_empty() {
            return None;
        }
        let number = format(value);
        if number.trim().is_empty() {
            return None;
        }
        Some(Self {
            number,
            unit: unit.trim().to_owned(),
        })
    }
}

#[derive(Clone, Debug)]
pub enum Total {
    NoReadings,
    Unpriced,
    Partial(Amount),
    Priced(Amount),
}

#[derive(Clone, Copy, Debug)]
pub enum Status {
    Running,
    Stopped,
    Elsewhere,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Service {
    pub name: String,
    pub status: Status,
    pub native: Option<Amount>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub total: Total,
    pub services: Vec<Service>,
}

fn amount_view(amount: Option<Amount>, missing: &str) -> impl IntoView + use<> {
    match amount {
        Some(Amount { number, unit }) => Either::Left(view! {
            <bdi dir="ltr">{format!("{number} {unit}")}</bdi>
        }),
        None => Either::Right(view! {
            <span aria-hidden="true">"—"</span>
            <span class="cp-sr">{missing.to_owned()}</span>
        }),
    }
}

fn service_row(service: Service, labels: &Labels) -> impl IntoView + use<> {
    let (class, status) = match service.status {
        Status::Running => ("cp-running", &labels.running),
        Status::Stopped => ("cp-stopped", &labels.stopped),
        Status::Elsewhere => ("cp-elsewhere", &labels.elsewhere),
        Status::Unknown => ("cp-unknown", &labels.unknown),
    };
    view! {
        <tr>
            <th scope="row"><bdi>{service.name}</bdi></th>
            <td><span class=class>{status.clone()}</span></td>
            <td class="cp-value">{amount_view(service.native, &labels.missing)}</td>
        </tr>
    }
}

#[component]
pub fn Dashboard(snapshot: Snapshot, labels: Labels) -> impl IntoView {
    let is_empty = snapshot.services.is_empty();
    let rows = snapshot
        .services
        .into_iter()
        .map(|service| service_row(service, &labels))
        .collect_view();
    let empty = is_empty.then(|| {
        view! {
            <tr><td colspan="3" class="cp-empty">{labels.empty}</td></tr>
        }
    });
    let (amount, caption, warning) = match snapshot.total {
        Total::NoReadings => (None, labels.no_readings, false),
        Total::Unpriced => (None, labels.unpriced, true),
        Total::Partial(amount) => (Some(amount), labels.partial, true),
        Total::Priced(amount) => (Some(amount), labels.priced, false),
    };
    view! {
        <main class="cp-dashboard" lang=labels.language dir=labels.direction.as_str()>
            <h1>{labels.title}</h1>
            <section class="cp-total" aria-labelledby="cp-balance">
                <h2 id="cp-balance">{labels.balance}</h2>
                <div class="cp-value" aria-live="polite" aria-atomic="true">
                    {amount_view(amount, &labels.missing)}
                    <small class:cp-warning=warning>{caption}</small>
                </div>
            </section>
            <section aria-labelledby="cp-services">
                <h2 id="cp-services">{labels.services}</h2>
                <table aria-labelledby="cp-services">
                    <thead>
                        <tr>
                            <th scope="col">{labels.service}</th>
                            <th scope="col">{labels.status}</th>
                            <th scope="col" class="cp-value">{labels.native_balance}</th>
                        </tr>
                    </thead>
                    <tbody>{rows}{empty}</tbody>
                </table>
            </section>
        </main>
    }
}
