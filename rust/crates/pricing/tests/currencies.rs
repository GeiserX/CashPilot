use cashpilot_pricing::{
    ISO4217_FIAT, MAX_CARRY_FORWARD_DAYS, fiat_decimals, format_display_fiat, format_fiat_decimal,
    format_native_fiat, is_iso4217_fiat, is_valid_quote_date, is_valid_quote_series,
};

#[test]
fn iso4217_table_has_155_sorted_unique_fiat_codes() {
    assert_eq!(ISO4217_FIAT.len(), 155);
    for pair in ISO4217_FIAT.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "ISO4217_FIAT must be strictly sorted and unique: {} >= {}",
            pair[0].0,
            pair[1].0
        );
    }
    for &(code, decimals) in ISO4217_FIAT {
        assert_eq!(code.len(), 3, "{code}");
        assert!(code.bytes().all(|b| b.is_ascii_uppercase()), "{code}");
        assert!(matches!(decimals, 0 | 2 | 3), "{code}: {decimals}");
        assert!(is_iso4217_fiat(code), "{code}");
        assert!(is_iso4217_fiat(&format!(" {} ", code.to_ascii_lowercase())));
        assert_eq!(fiat_decimals(code), usize::from(decimals), "{code}");
    }
}

#[test]
fn iso4217_decimals_match_official_minor_units() {
    let zero_decimal = [
        "BIF", "CLP", "DJF", "GNF", "ISK", "JPY", "KMF", "KRW", "PYG", "RWF", "UGX", "VND", "VUV",
        "XAF", "XOF", "XPF",
    ];
    let three_decimal = ["BHD", "IQD", "JOD", "KWD", "LYD", "OMR", "TND"];

    let actual_zero: Vec<&str> = ISO4217_FIAT
        .iter()
        .filter(|&&(_, d)| d == 0)
        .map(|&(c, _)| c)
        .collect();
    let actual_three: Vec<&str> = ISO4217_FIAT
        .iter()
        .filter(|&&(_, d)| d == 3)
        .map(|&(c, _)| c)
        .collect();
    assert_eq!(actual_zero, zero_decimal);
    assert_eq!(actual_three, three_decimal);

    // HUF, MGA, and MRU have ISO 4217 minor unit 2 (not Frankfurter's subunit_to_unit).
    for two_dec in [
        "USD", "EUR", "GBP", "HUF", "MGA", "MRU", "ANG", "XCG", "ZWG",
    ] {
        assert_eq!(fiat_decimals(two_dec), 2, "{two_dec}");
    }
    // Lowercase/whitespace and unknown defaults.
    assert_eq!(fiat_decimals(" jpy "), 0);
    assert_eq!(fiat_decimals("kwd"), 3);
    assert_eq!(fiat_decimals(""), 2);
    assert_eq!(fiat_decimals("UNKNOWN"), 2);
}

#[test]
fn crypto_metals_and_non_iso_codes_are_excluded_from_fiat() {
    let excluded = [
        // Crypto from Frankfurter v2
        "AAVE", "ADA", "ALGO", "APT", "ARB", "ATOM", "AVAX", "AXS", "BCH", "BTC", "CHZ", "CRV",
        "DOT", "ENA", "ETC", "ETH", "FIL", "HBAR", "ICP", "LINK", "LTC", "MANA", "NEAR", "OP",
        "POL", "RENDER", "SAND", "SHIB", "SOL", "SUI", "TON", "TRX", "UNI", "XLM", "XRP",
        // CashPilot reward tokens
        "MYST", "GRASS", "STORJ", "XMR", "KAS", // Precious metals
        "XAG", "XAU", "XPD", "XPT", // Non-ISO currency codes & IMF SDR
        "CMD", "CNH", "GGP", "IMP", "JEP", "XDR", // Retired currency
        "BGN", // Malformed
        "", "US", "USDD", "123", "EU1",
    ];
    for code in excluded {
        assert!(!is_iso4217_fiat(code), "{code} must not be ISO-4217 fiat");
    }
}

#[test]
fn quote_date_validation_rejects_future_and_too_old_quotes() {
    let day = 20_454; // 2026-01-01
    assert!(is_valid_quote_date(day, day));
    assert!(is_valid_quote_date(day - 1, day));
    assert!(is_valid_quote_date(day - MAX_CARRY_FORWARD_DAYS, day));
    assert!(!is_valid_quote_date(day + 1, day));
    assert!(!is_valid_quote_date(day - MAX_CARRY_FORWARD_DAYS - 1, day));
    assert!(!is_valid_quote_date(day - 152, day));
}

#[test]
fn quote_series_checks_opening_internal_and_tail_gaps() {
    let start = 20_446; // 2025-12-24
    let end = 20_456; // 2026-01-03
    // Real ECB 5-day Christmas/New Year gaps pass comfortably.
    assert!(is_valid_quote_series(
        [start, start + 5, start + 10],
        start,
        end
    ));
    // Exact MAX_CARRY_FORWARD_DAYS (10) internal and tail gaps pass.
    assert!(is_valid_quote_series(
        [
            start - MAX_CARRY_FORWARD_DAYS,
            start,
            start + MAX_CARRY_FORWARD_DAYS
        ],
        start,
        start + 2 * MAX_CARRY_FORWARD_DAYS
    ));
    // Empty series fails.
    assert!(!is_valid_quote_series([], start, end));
    // Opening quote after start fails.
    assert!(!is_valid_quote_series([start + 1, end], start, end));
    // Opening quote older than 10 days fails.
    assert!(!is_valid_quote_series(
        [start - MAX_CARRY_FORWARD_DAYS - 1, start, end],
        start,
        end
    ));
    // Internal gap > 10 days fails.
    assert!(!is_valid_quote_series(
        [start, start + MAX_CARRY_FORWARD_DAYS + 1],
        start,
        start + MAX_CARRY_FORWARD_DAYS + 1
    ));
    // Tail gap > 10 days between last quote and end fails.
    assert!(!is_valid_quote_series(
        [start],
        start,
        start + MAX_CARRY_FORWARD_DAYS + 1
    ));
    // Quote after end fails.
    assert!(!is_valid_quote_series([start, end + 1], start, end));
}

#[test]
fn fiat_decimal_formatting_uses_half_expand_and_preserves_native_digits() {
    // Shared canonical native vector across pricing, payouts, preferences-ui, Web, and Desktop.
    for (value, code, expected) in [
        (1500.0, "JPY", "1500"),
        (12.5, "JPY", "12.5"),
        (12.25, "JPY", "12.25"),
        (12.345, "JPY", "12.35"),
        (12.001, "JPY", "12"),
        (-0.001, "JPY", "0"),
        (1.2, "KWD", "1.200"),
        (1.2345, "KWD", "1.235"),
        (1.005, "EUR", "1.01"),
        (1.125, "EUR", "1.13"),
        (2.675, "USD", "2.68"),
        (99.995, "USD", "100.00"),
    ] {
        assert_eq!(
            format_native_fiat(value, code),
            expected,
            "native {value} {code}"
        );
    }

    // Converted display amounts use minor units with halfExpand rounding.
    for (value, code, expected) in [
        (12.5, "JPY", "13"),
        (13.5, "JPY", "14"),
        (-12.5, "JPY", "-13"),
        (1500.45, "JPY", "1500"),
        (1.2345, "KWD", "1.235"),
        (1.005, "EUR", "1.01"),
        (1.125, "EUR", "1.13"),
        (2.675, "USD", "2.68"),
    ] {
        assert_eq!(
            format_display_fiat(value, code),
            expected,
            "display {value} {code}"
        );
    }
    assert_eq!(format_fiat_decimal(1e-5, 2, 2), "0.00");
    assert_eq!(format_fiat_decimal(9.999, 0, 2), "10");
}
