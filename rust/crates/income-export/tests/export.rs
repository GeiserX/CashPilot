//! Port of CashPilot c3c833f4 tests/test_income_export.py and Desktop 26eaf87a
//! internal/incomeexport/incomeexport_test.go. All ledger inputs are synthetic.

use cashpilot_earnings::{Day, Ledger, Reading, Report, Scope, Selection, Stream};
use cashpilot_income_export::{
    Error, HEADER, KOINLY_HEADER, Payout, Provider, Rates, Request, Service, parse_day,
};

const EARLIER: &str = "2025-11-13";
const SATURDAY: &str = "2025-11-15";
const SUNDAY: &str = "2025-11-16";
const MONDAY: &str = "2025-11-17";

fn day(date: &str) -> Day {
    parse_day(date).unwrap()
}

fn service(slug: &str) -> Service<'_> {
    let pool = matches!(slug, "ocean" | "unmineable");
    let category = match slug {
        "presearch" => "depin",
        "ocean" | "unmineable" | "kryptex-pearl" => "mining",
        _ => "",
    };
    Service {
        slug,
        category,
        pool,
    }
}

fn payout<'a>(
    slug: &'a str,
    at: &'a str,
    currency: &'a str,
    amount: f64,
    fx_rate_usd: Option<f64>,
    method: &'a str,
) -> Payout<'a> {
    Payout {
        service: service(slug),
        id: 1,
        confirmed: true,
        at,
        currency,
        amount,
        fx_rate_usd,
        method,
    }
}

fn reading(date: &str, balance: f64, coin: &str, rate: Option<f64>) -> Reading {
    Reading {
        day: day(date),
        balance,
        earned: None,
        currency: coin.into(),
        fx_rate_usd: rate,
    }
}

fn history(slug: &str, coin: &str, closes: &[(&str, f64, Option<f64>)]) -> Report {
    let mut ledger = Ledger::default();
    let stream = Stream::new(slug, "server", None).unwrap();
    for &(at, balance, rate) in closes {
        ledger
            .upsert(&stream, reading(at, balance, coin, rate))
            .unwrap();
    }
    ledger.report(slug, Day::MAX)
}

fn provider<'a>(slug: &'a str, report: &'a Report) -> Provider<'a> {
    Provider {
        service: service(slug),
        report,
    }
}

fn no_rates(_: &str, _: Day, _: Day) -> Result<Rates, Error> {
    panic!("unexpected fiat request")
}

fn server(format: &str) -> Request {
    Request::server("", "", "USD", format, day("2026-01-15")).unwrap()
}

#[test]
fn native_export_matches_desktop_and_server_bytes() {
    // income.csv transcribes Desktop's TestBuildCSVDistinguishesEarnedAccruedAndPayoutAndKeepsNativeUnpriced.
    // The server's test_unpriced_steps_and_accrual also prices the first step after a gap.
    let earned = history(
        "honeygain",
        "USD",
        &[
            (EARLIER, 10., None),
            (SATURDAY, 15., None),
            (SUNDAY, 3., None),
            (MONDAY, 4., None),
        ],
    );
    let btc = history(
        "ocean",
        "BTC",
        &[
            (EARLIER, 0.001, None),
            (SATURDAY, 0.00112345, Some(100_000.)),
        ],
    );
    let kas = history(
        "unmineable",
        "KAS",
        &[
            (EARLIER, 10., None),
            (SATURDAY, 12.5, None),
            (MONDAY, 13., Some(0.5)),
        ],
    );
    let points = history(
        "grass",
        "GRASS",
        &[(EARLIER, 100., None), (SATURDAY, 250., None)],
    );
    assert_eq!(btc.steps[0].usd, None);
    assert!(points.steps.is_empty());
    let providers = [
        provider("unmineable", &kas),
        provider("ocean", &btc),
        provider("honeygain", &earned),
        provider("grass", &points),
    ];
    let payouts = [
        payout("mysterium", MONDAY, "MYST", 8., Some(0.25), "crypto"),
        payout("honeygain", SUNDAY, "USD", 12.5, Some(9.), "card"),
        payout("ocean", EARLIER, "BTC", 0.00012345, None, "wallet"),
        Payout {
            confirmed: false,
            ..payout("probable", EARLIER, "USD", 99., None, "")
        },
        payout("grass", MONDAY, " grass ", 500., None, "points"),
    ];
    let today = day(MONDAY);
    let web = Request::server(EARLIER, MONDAY, "EUR", "cashpilot", today).unwrap();
    let desktop = Request::desktop(EARLIER, MONDAY, " eur ", today).unwrap();
    for (request, input) in [(desktop, &payouts[..]), (web, &payouts[..4])] {
        let csv = request
            .build(&providers, input, |unit, first, end| {
                assert_eq!((unit, first, end), ("EUR", day(EARLIER), today));
                Ok(Rates::from([
                    (day(EARLIER), 0.90),
                    (day("2025-11-14"), 0.92),
                    (today, 0.95),
                ]))
            })
            .unwrap();
        assert_eq!(
            csv.filename,
            "cashpilot-income-2025-11-13_2025-11-17-EUR.csv"
        );
        assert_eq!(csv.first_day, Some(day(EARLIER)));
        assert_eq!(
            csv.chunks.concat().as_bytes(),
            include_str!("fixtures/income.csv")
                .replace('\n', "\r\n")
                .as_bytes()
        );
    }
    assert_eq!(btc.steps[0].closing_rate_usd, Some(100_000.));
    assert_eq!(kas.steps[0].closing_rate_usd, None);
    assert_eq!(kas.steps[1].closing_rate_usd, Some(0.5));
}

#[test]
fn koinly_universal_matches_both_pinned_files() {
    // Verbatim LF fixtures from c3c833f4 tests/fixtures/koinly, with the
    // same CRLF conversion as _golden and the inputs from _invented_history.
    let usd = history(
        "honeygain",
        "USD",
        &[
            ("2025-10-30", 10., None),
            ("2025-11-03", 11.5, None),
            ("2025-11-20", 13., None),
            ("2025-12-02", 14., None),
        ],
    );
    let myst = history(
        "mysterium",
        "MYST",
        &[
            ("2025-11-01", 20., Some(0.2)),
            ("2025-11-10", 25., Some(0.25)),
            ("2025-11-25", 28., None),
        ],
    );
    let btc = history(
        "ocean",
        "BTC",
        &[
            ("2025-11-01", 0.001, Some(100_000.)),
            (SATURDAY, 0.0015, Some(100_000.)),
        ],
    );
    let pre = history(
        "presearch",
        "PRE",
        &[
            ("2025-11-28", 100., Some(0.01)),
            ("2025-12-03", 140., Some(0.012)),
        ],
    );
    let providers = [
        provider("presearch", &pre),
        provider("ocean", &btc),
        provider("mysterium", &myst),
        provider("honeygain", &usd),
    ];
    let payouts = [
        payout(
            "mysterium",
            "2025-11-17 12:00:00",
            "MYST",
            8.,
            Some(0.25),
            "crypto",
        ),
        payout(
            "honeygain",
            "2025-11-18T12:00:00.456Z",
            "USD",
            12.5,
            None,
            "paypal",
        ),
        payout(
            "ocean",
            "2025-12-01 12:00:00",
            "BTC",
            0.0001,
            None,
            "wallet",
        ),
    ];
    for (format, golden) in [
        ("koinly-cash", include_str!("fixtures/universal-cash.csv")),
        (
            "koinly-accrual",
            include_str!("fixtures/universal-accrual.csv"),
        ),
    ] {
        let request =
            Request::server("2025-11-01", "2025-12-31", "EUR", format, day("2026-01-15")).unwrap();
        let csv = request
            .build(&providers, &payouts, |_, first, last| {
                assert_eq!((first, last), (day("2025-11-03"), day("2025-12-31")));
                Ok(Rates::from([
                    (day("2025-10-30"), 0.9),
                    (day("2025-11-14"), 0.92),
                    (day("2025-12-01"), 0.95),
                ]))
            })
            .unwrap();
        assert_eq!(
            csv.filename,
            format!("cashpilot-{format}-2025-11-01_2025-12-31-EUR.csv")
        );
        assert_eq!(
            csv.chunks.concat().as_bytes(),
            golden.replace('\n', "\r\n").as_bytes()
        );
    }
}

#[test]
fn linked_mirrors_contribute_two_per_provider_only_after_confirmation() {
    let mut ledger = Ledger::default();
    let now = day(MONDAY) * 86400;
    for slug in ["first", "second"] {
        let streams = [
            Stream::new(slug, "server", Some("00000000-0000-4000-8000-000000000001")).unwrap(),
            Stream::new(
                slug,
                "desktop",
                Some("00000000-0000-4000-8000-000000000002"),
            )
            .unwrap(),
        ];
        for stream in &streams {
            for (at, value) in [(SATURDAY, 10.), (SUNDAY, 11.), (MONDAY, 12.)] {
                ledger
                    .upsert(stream, reading(at, value, "USD", None))
                    .unwrap();
            }
        }
        let selection = Selection {
            streams: streams.to_vec(),
            scope: Scope::History,
        };
        let preview = ledger.preview(7, now, &selection).unwrap();
        let before = ledger.report(slug, day(MONDAY));
        let csv = server("cashpilot")
            .build(&[provider(slug, &before)], &[], no_rates)
            .unwrap();
        assert_eq!(
            csv.chunks.concat().matches(",USD,1,1,1,USD,1,1,").count(),
            4
        );
        ledger.confirm(&preview, 7, now, &selection, true).unwrap();
    }
    let first = ledger.report("first", day(MONDAY));
    let second = ledger.report("second", day(MONDAY));
    let providers = [provider("second", &second), provider("first", &first)];
    for count in 1..=2 {
        let input = &providers[..count];
        let plain = server("cashpilot")
            .build(input, &[], no_rates)
            .unwrap()
            .chunks
            .concat();
        assert_eq!(plain.lines().count(), 1 + count * 2);
        assert_eq!(plain.matches(",USD,1,1,1,USD,1,1,").count(), count * 2);
        let accrual = server("koinly-accrual")
            .build(input, &[], no_rates)
            .unwrap()
            .chunks
            .concat();
        assert_eq!(accrual.matches(",,,2,USD,,,2,USD,").count(), count);
    }
}

#[test]
fn independent_sources_use_counters_and_preserve_the_pre_range_baseline() {
    let mut ledger = Ledger::default();
    for (source, date, balance, earned) in [
        ("desktop", EARLIER, 10., 20.),
        ("server", EARLIER, 4., 40.),
        ("desktop", MONDAY, 2., 25.),
        ("server", SATURDAY, 7., 43.),
        ("server", "2025-11-18", 50., 60.),
    ] {
        let stream = Stream::new("mysterium", source, None).unwrap();
        ledger
            .upsert(
                &stream,
                Reading {
                    earned: Some(earned),
                    ..reading(date, balance, "MYST", Some(0.5))
                },
            )
            .unwrap();
    }
    let report = ledger.report("mysterium", Day::MAX);
    let providers = [provider("mysterium", &report)];
    let request = Request::server(SATURDAY, MONDAY, "EUR", "cashpilot", day("2026-01-15")).unwrap();
    let csv = request
        .build(
            &providers,
            &[payout("old", EARLIER, "USD", 5., None, "")],
            |_, first, last| {
                assert_eq!((first, last), (day(SATURDAY), day(MONDAY)));
                Ok(Rates::from([(day(EARLIER), 0.9), (day(MONDAY), 0.91)]))
            },
        )
        .unwrap();
    assert_eq!(
        csv.chunks.concat(),
        format!(
            "{HEADER}\r\n2025-11-15,2025-11-13,earned,mysterium,MYST,3,0.5,1.5,EUR,0.9,1.35,\r\n2025-11-17,2025-11-13,earned,mysterium,MYST,5,0.5,2.5,EUR,0.91,2.275,\r\n"
        )
    );
}

#[test]
fn address_change_needs_a_new_opening_close() {
    let mut ledger = Ledger::default();
    for (source, closes) in [
        ("a", [(EARLIER, 0.01), (SATURDAY, 0.012)]),
        ("b", [(SATURDAY, 0.05), (SUNDAY, 0.053)]),
    ] {
        let stream = Stream::new("ocean", source, None).unwrap();
        for (at, balance) in closes {
            ledger
                .upsert(&stream, reading(at, balance, "BTC", Some(80_000.)))
                .unwrap();
        }
    }
    let report = ledger.report("ocean", day(MONDAY));
    let request = Request::desktop("", "", "", day(MONDAY)).unwrap();
    let csv = request
        .build(&[provider("ocean", &report)], &[], no_rates)
        .unwrap();
    assert_eq!(
        csv.chunks.concat(),
        format!(
            "{HEADER}\r\n2025-11-15,2025-11-13,accrued,ocean,BTC,0.002,80000,160,USD,1,160,\r\n2025-11-16,2025-11-15,accrued,ocean,BTC,0.003,80000,240,USD,1,240,\r\n"
        )
    );
}

#[test]
fn exact_utf8_guard_and_embedded_newlines_follow_each_writer() {
    let payouts = [
        payout(" café", SATURDAY, " usd ", 1., None, "a,\"b\"\nc\rd"),
        payout("＝sum", SATURDAY, "\tBTC", 2., None, "\rlabel"),
        payout(" +cmd", SATURDAY, "=1+1", 3., None, "\n＠cmd"),
        payout("サービス", SATURDAY, "USD", 4., None, "\\."),
    ];
    let web = server("cashpilot").build(&[], &payouts, no_rates).unwrap();
    let desktop = Request::desktop("", "", "", day(MONDAY))
        .unwrap()
        .build(&[], &payouts, no_rates)
        .unwrap();
    assert_eq!(
        web.chunks.concat().as_bytes(),
        format!(
            concat!(
                "{}\r\n",
                "2025-11-15,,payout, café, usd ,1,,,USD,1,,\"a,\"\"b\"\"\nc\rd\"\r\n",
                "2025-11-15,,payout,'＝sum,'\tBTC,2,,,USD,1,,\"'\rlabel\"\r\n",
                "2025-11-15,,payout,' +cmd,'=1+1,3,,,USD,1,,\"'\n＠cmd\"\r\n",
                "2025-11-15,,payout,サービス,USD,4,1,4,USD,1,4,\\.\r\n",
            ),
            HEADER
        )
        .as_bytes()
    );
    assert_eq!(
        desktop.chunks.concat().as_bytes(),
        format!(
            concat!(
                "{}\r\n",
                "2025-11-15,,payout,\" café\",USD,1,1,1,USD,1,1,\"a,\"\"b\"\"\r\ncd\"\r\n",
                "2025-11-15,,payout,'＝sum,BTC,2,,,USD,1,,\"'label\"\r\n",
                "2025-11-15,,payout,' +cmd,'=1+1,3,,,USD,1,,\"'\r\n'＠cmd\"\r\n",
                "2025-11-15,,payout,サービス,USD,4,1,4,USD,1,4,\"\\.\"\r\n",
            ),
            HEADER
        )
        .as_bytes()
    );
    for method in [
        "=SUM(A1)",
        " +cmd",
        "-1",
        "@evil",
        "\t123",
        "＝fullwidth",
        "＋plus",
        "－minus",
        "＠at",
        "  ＝word",
        "\u{2003}@cmd",
    ] {
        let p = payout("service", SATURDAY, "USD", 1., None, method);
        let csv = server("cashpilot").build(&[], &[p], no_rates).unwrap();
        assert!(csv.chunks.concat().ends_with(&format!(",'{method}\r\n")));
    }
}

#[test]
fn payout_precision_invalid_prices_and_order() {
    let p = payout(
        "service",
        "2025-11-17T21:04:33Z",
        "TOK",
        0.12345678901249,
        Some(1.000000000001),
        "wallet",
    );
    let payouts = [
        Payout {
            id: 2,
            amount: -1.,
            fx_rate_usd: Some(0.),
            ..p
        },
        p,
        payout("earlier", "2025-11-17 12:00:00", "USD", -1., Some(9.), ""),
    ];
    let plain = server("cashpilot").build(&[], &payouts, no_rates).unwrap();
    assert_eq!(
        plain.filename,
        "cashpilot-income-2025-11-17_2026-01-15-USD.csv"
    );
    assert_eq!(
        plain.chunks.concat(),
        format!(
            concat!(
                "{}\r\n",
                "2025-11-17,,payout,earlier,USD,0,1,0,USD,1,0,\r\n",
                "2025-11-17,,payout,service,TOK,0.123456789012,1.000000000001,0.12345679,USD,1,0.12345679,wallet\r\n",
                "2025-11-17,,payout,service,TOK,0,,,USD,1,,wallet\r\n",
            ),
            HEADER
        )
    );
    for price in [-1., 0., f64::NAN, f64::INFINITY] {
        let invalid = Payout {
            fx_rate_usd: Some(price),
            ..p
        };
        let csv = server("cashpilot")
            .build(&[], &[invalid], no_rates)
            .unwrap();
        assert!(
            csv.chunks
                .concat()
                .ends_with("0.123456789012,,,USD,1,,wallet\r\n")
        );
    }
}

#[test]
fn koinly_payout_times_and_formula_text() {
    let csv = server("koinly-cash")
        .build(
            &[],
            &[
                payout(
                    "kryptex-pearl",
                    "2025-11-17 21:04:33",
                    "PRL",
                    2.,
                    Some(0.5),
                    "",
                ),
                payout("mysterium", SATURDAY, "=MYST", 1., None, "@cmd"),
            ],
            no_rates,
        )
        .unwrap();
    assert_eq!(
        csv.chunks.concat(),
        format!(
            concat!(
                "{}\r\n",
                "2025-11-15 00:00:00,,,1,'=MYST,,,,,other income,CashPilot: mysterium payout via @cmd,\r\n",
                "2025-11-17 21:04:33,,,2,PRL,,,1,USD,mining,CashPilot: kryptex-pearl payout,\r\n",
            ),
            KOINLY_HEADER
        )
    );
}

#[test]
fn month_reexport_is_stable_and_never_includes_partial_worth() {
    let report = history(
        "honeygain",
        "USD",
        &[
            ("2025-10-31", 10., None),
            ("2025-11-10", 12., None),
            ("2025-11-20", 15., None),
            ("2025-12-01", 16., None),
        ],
    );
    let providers = [provider("honeygain", &report)];
    let export = |start, end, first_rate| {
        Request::server(start, end, "EUR", "koinly-accrual", day("2025-12-15"))
            .unwrap()
            .build(&providers, &[], |_, _, _| {
                Ok(Rates::from([(day(first_rate), 0.9)]))
            })
            .unwrap()
    };
    let part = export(SATURDAY, "2025-11-20", "2025-11-20");
    assert_eq!(part, export("2025-11-01", "2025-11-30", "2025-11-20"));
    assert!(
        part.chunks
            .concat()
            .contains("2025-11-30 00:00:00,,,5,USD,,,,,other income,")
    );
    let usd = export(SATURDAY, "2025-11-20", "2025-12-01");
    assert!(usd.chunks.concat().contains(",,,5,USD,,,5,USD,"));
}

#[test]
fn empty_history_rate_errors_and_chunk_boundaries() {
    for (format, header) in [
        ("cashpilot", HEADER),
        ("koinly-cash", KOINLY_HEADER),
        ("koinly-accrual", KOINLY_HEADER),
    ] {
        let request = Request::server("", "", "EUR", format, day("2026-01-15")).unwrap();
        let empty = request.build(&[], &[], no_rates).unwrap();
        assert_eq!(empty.first_day, None);
        assert_eq!(empty.chunks, vec![format!("{header}\r\n")]);
    }
    let p = payout("service", SATURDAY, "USD", 1., None, "");
    let request = Request::desktop("1998-12-30", MONDAY, "EUR", day(MONDAY)).unwrap();
    for error in [Error::UnknownFiat, Error::RatesUnavailable] {
        assert_eq!(
            request.build(&[], &[p], |_, first, _| {
                assert_eq!(first, day(SATURDAY));
                Err(error)
            }),
            Err(error)
        );
    }
    for (rows, expected) in [(500, 1), (25 * 199, 10)] {
        let csv = server("cashpilot")
            .build(&[], &vec![p; rows], no_rates)
            .unwrap();
        assert_eq!(csv.chunks.len(), expected);
        assert_eq!(csv.chunks[0].lines().count(), 501);
        assert_eq!(csv.chunks.concat().matches("\r\n").count(), rows + 1);
    }
}

#[test]
fn retained_opening_close_and_missing_history_have_different_results() {
    // c3c833f4 test_koinly_month_survives_the_purge_of_its_opening_reading.
    // Retention is a store operation. Model the surviving snapshots on each side.
    let closes = [
        ("2025-11-01", 8., None),
        ("2025-12-20", 10., None),
        ("2026-01-05", 12., None),
        ("2026-01-20", 15., None),
        ("2026-02-03", 16., None),
    ];
    let today = day("2027-01-25");
    let export = |from: usize, format: &str| {
        let report = history("honeygain", "USD", &closes[from..]);
        Request::server("2026-01-01", "2026-01-31", "USD", format, today)
            .unwrap()
            .build(&[provider("honeygain", &report)], &[], no_rates)
            .unwrap()
            .chunks
            .concat()
    };
    let whole = export(0, "koinly-accrual");
    assert!(whole.contains("2026-01-31 00:00:00,,,5,USD,,,5,USD,"));
    assert_eq!(whole, export(1, "koinly-accrual"));
    assert_eq!(
        export(2, "cashpilot"),
        format!("{HEADER}\r\n2026-01-20,2026-01-05,earned,honeygain,USD,3,1,3,USD,1,3,\r\n")
    );
    assert_eq!(export(3, "cashpilot"), format!("{HEADER}\r\n"));
}

#[test]
fn same_day_payouts_use_id_order_on_desktop_and_server_keeps_confirmed_points() {
    let first = payout("early", SATURDAY, "USD", 1., None, "");
    let payouts = [
        Payout {
            id: 3,
            ..payout("late", SATURDAY, "USD", 2., None, "")
        },
        Payout {
            id: 2,
            ..payout("grass", SATURDAY, "GRASS", 50., None, "")
        },
        first,
    ];
    let desktop = Request::desktop("", "", "", day(MONDAY))
        .unwrap()
        .build(&[], &payouts, no_rates)
        .unwrap();
    assert_eq!(
        desktop.chunks.concat(),
        format!(
            "{HEADER}\r\n2025-11-15,,payout,early,USD,1,1,1,USD,1,1,\r\n2025-11-15,,payout,late,USD,2,1,2,USD,1,2,\r\n"
        )
    );
    let web = server("cashpilot").build(&[], &payouts, no_rates).unwrap();
    assert_eq!(
        web.chunks.concat().lines().nth(2),
        Some("2025-11-15,,payout,grass,GRASS,50,,,USD,1,,")
    );
}

/// A spreadsheet with another list separator splits the line at it. The server's file stays
/// as it is, byte for byte.
#[test]
fn a_formula_behind_a_separator_is_guarded_on_desktop_only() {
    for (method, web, desktop) in [
        ("x;=1+1", "x;=1+1", "x;'=1+1"),
        ("x; ＝1", "x; ＝1", "x;' ＝1"),
        ("x\t@cmd", "x\t@cmd", "x\t'@cmd"),
        ("x\n-1", "\"x\n-1\"", "\"x\r\n'-1\""),
        ("x;\"=1\"", "\"x;\"\"=1\"\"\"", "\"x;'\"\"=1\"\"\""),
        ("=1;=2", "'=1;=2", "'=1;'=2"),
        ("a;b-c;\n", "\"a;b-c;\n\"", "\"a;b-c;\r\n\""),
        ("bank é;é", "bank é;é", "bank é;é"),
    ] {
        let p = [payout("service", SATURDAY, "USD", 1., None, method)];
        let last = |request: Request| {
            let csv = request.build(&[], &p, no_rates).unwrap().chunks.concat();
            let row = csv.strip_prefix(HEADER).unwrap().to_owned();
            let row = row.strip_suffix("\r\n").unwrap();
            row.splitn(12, ',').last().unwrap().to_owned()
        };
        let own = Request::desktop("", "", "", day(MONDAY)).unwrap();
        assert_eq!(last(server("cashpilot")), web, "{method:?}");
        assert_eq!(last(own), desktop, "{method:?}");
    }
}
