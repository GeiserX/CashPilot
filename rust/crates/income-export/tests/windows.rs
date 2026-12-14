//! CashPilot c3c833f4 WINDOW_CASES, TestTaxWindow and the input checks from
//! CashPilot-Desktop 26eaf87a TestExportIncomeCSVValidatesInputsBeforeDialog.
use cashpilot_income_export::{Error, Request, parse_day, tax_reminder};

fn day(text: &str) -> i64 {
    parse_day(text).unwrap()
}

#[test]
fn inclusive_finished_months_only() {
    for (start, end, today, first, last) in [
        (
            "2026-03-10",
            "2026-11-15",
            "2026-11-15",
            "2026-03-01",
            "2026-10-31",
        ),
        (
            "2026-09-01",
            "2026-10-31",
            "2026-10-31",
            "2026-09-01",
            "2026-09-30",
        ),
        ("", "2026-11-29", "2026-11-29", "2025-11-01", "2026-10-31"),
        (
            "2025-04-06",
            "2026-04-05",
            "2026-05-01",
            "2025-04-01",
            "2026-04-30",
        ),
        (
            "2025-11-15",
            "2025-11-20",
            "2026-01-15",
            "2025-11-01",
            "2025-11-30",
        ),
        (
            "2025-01-01",
            "2025-12-31",
            "2026-11-29",
            "2025-11-01",
            "2025-12-31",
        ),
        ("2024-02-02", "", "2024-03-01", "2024-02-01", "2024-02-29"),
    ] {
        let request = Request::server(start, end, "USD", "koinly-accrual", day(today)).unwrap();
        assert_eq!(request.window(), (Some(day(first)), day(last)));
    }
    for (start, end, today) in [
        ("2026-11-01", "2026-11-15", "2026-11-15"),
        ("2024-01-01", "2024-12-31", "2026-11-29"),
    ] {
        assert_eq!(
            Request::server(start, end, "USD", "koinly-accrual", day(today)),
            Err(Error::NoFinishedMonth)
        );
    }
}

#[test]
fn dates_are_calendar_days_in_utc() {
    assert_eq!(day("1970-01-01"), 0);
    assert_eq!(day("1969-12-31"), -1);
    assert_eq!(day("2000-02-29"), 11016);
    let today = day("2026-03-10");
    for bad in [
        "2026-13-01",
        "1900-02-29",
        "2025-02-30",
        "2025-00-10",
        "2025-1-01",
        "2026-03-00",
        "not-a-date",
        "2025-11-15\n",
        "0000-01-01",
    ] {
        assert_eq!(
            Request::server(bad, "", "USD", "cashpilot", today),
            Err(Error::InvalidDate)
        );
    }
    for (start, end, currency, error) in [
        ("", "9999-12-31", "USD", Error::FutureEnd),
        ("2026-03-05", "2026-03-04", "USD", Error::ReversedRange),
        ("", "2026-02-30", "USD", Error::InvalidDate),
        ("", "", "US", Error::InvalidCurrency),
        ("", "", "eur1", Error::InvalidCurrency),
    ] {
        assert_eq!(
            Request::server(start, end, currency, "cashpilot", today),
            Err(error)
        );
        assert_eq!(Request::desktop(start, end, currency, today), Err(error));
    }
    assert_eq!(
        Request::server("", "", "USD", "koinly", today),
        Err(Error::UnknownFormat)
    );
    assert_eq!(
        Request::server("", "", "eur", "cashpilot", today),
        Err(Error::InvalidCurrency)
    );
    assert_eq!(
        Request::desktop(" 2026-03-10\n", "", " eur ", today)
            .unwrap()
            .window(),
        (Some(today), today)
    );
}

#[test]
fn january_reminder_resets_each_year() {
    let done = Some(day("2027-01-05"));
    for date in ["2026-11-30", "2026-12-31", "2027-02-01", "2027-06-15"] {
        assert_eq!(tax_reminder(day(date), None), None);
    }
    for date in ["2027-01-01", "2027-01-31"] {
        assert_eq!(tax_reminder(day(date), Some(day("2026-12-03"))), Some(2026));
        assert_eq!(tax_reminder(day(date), done), None);
    }
    assert_eq!(tax_reminder(day("2028-01-01"), done), Some(2027));
}
