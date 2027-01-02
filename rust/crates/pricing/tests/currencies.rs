use cashpilot_pricing::{
    ISO4217_FIAT, MAX_CARRY_FORWARD_DAYS, fiat_decimals, is_iso4217_fiat, is_valid_quote_date,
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
