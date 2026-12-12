//! Synthetic inputs only. The seed's starting units and example MYST rate
//! inspire this snapshot. It does not replay the seed's 60-day history.
use cashpilot_ui::{Amount, Direction, Labels, Service, Snapshot, Status, Total};

pub fn labels() -> Labels {
    Labels {
        language: "en".into(),
        direction: Direction::Ltr,
        title: "Dashboard".into(),
        balance: "Balance".into(),
        daily: "Earned per day".into(),
        priced: "Across convertible services".into(),
        partial: "Some balances could not be priced".into(),
        unpriced: "Balances could not be priced".into(),
        no_readings: "No balances have been read yet".into(),
        services: "Services".into(),
        service: "Service".into(),
        status: "Status".into(),
        native_balance: "Native balance".into(),
        running: "Running".into(),
        stopped: "Stopped".into(),
        elsewhere: "Elsewhere".into(),
        unknown: "Unknown".into(),
        missing: "Unavailable".into(),
        empty: "No services to show".into(),
    }
}

pub fn snapshot() -> Snapshot {
    use Status::*;
    // PacketStream has no reading. Repocket has a measured zero.
    let readings = [
        ("Honeygain", Running, Some(14.60), "USD"),
        ("EarnApp", Running, Some(2.10), "USD"),
        ("Mysterium", Running, Some(1.20), "MYST"),
        ("Pawns.app", Running, Some(0.80), "USD"),
        ("TraffMonetizer", Stopped, Some(7.20), "USD"),
        ("Repocket", Running, Some(0.0), "USD"),
        ("PacketStream", Unknown, None, "USD"),
        ("Grass", Elsewhere, Some(9000.0), "GRASS"),
    ];
    let services = readings
        .into_iter()
        .map(|(name, status, value, unit)| Service {
            name: name.into(),
            status,
            native: value.and_then(|n| Amount::new(n, unit, |n| format!("{n:.2}"))),
        })
        .collect();
    // 24.70 USD + 1.20 MYST at 0.172 USD. GRASS is unpriced by design, but
    // PacketStream's missing reading leaves the subtotal partial.
    let total = Amount::new(24.91, "USD", |n| format!("{n:.2}")).unwrap();
    Snapshot {
        total: Total::Partial(total),
        daily: vec![],
        services,
    }
}
