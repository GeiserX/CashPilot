//! Canonical ISO-4217 fiat currency list and minor-unit (decimal) precision table.
//!
//! Covers the 155 circulating ISO-4217 fiat currencies quoted by Frankfurter v2
//! (`type == "currency"`, `iso_numeric != null`, excluding IMF `XDR`).
//! Crypto tokens, precious metals (`XAU`, `XAG`, `XPD`, `XPT`), non-ISO regional
//! codes (`CMD`, `CNH`, `GGP`, `IMP`, `JEP`), and `XDR` are excluded so they never
//! enter fiat selectors or fiat rate maps.
//!
//! Minor units are verified against SIX Group's official ISO 4217 List One
//! (`CcyMnrUnts`), with `ANG` retaining its pre-retirement minor unit of `2`
//! while Frankfurter v2 continues to quote it alongside `XCG`.

/// Maximum calendar days a carry-forward quote may pre-date the requested day.
/// Covers extended bank-holiday blocks (Golden Week, New Year) while rejecting
/// retired or abandoned series.
pub const MAX_CARRY_FORWARD_DAYS: i64 = 10;

/// Sorted `(ISO-4217 code, minor_units)` table of the 155 circulating fiat currencies
/// served by Frankfurter v2.
pub const ISO4217_FIAT: &[(&str, u8)] = &[
    ("AED", 2),
    ("AFN", 2),
    ("ALL", 2),
    ("AMD", 2),
    ("ANG", 2),
    ("AOA", 2),
    ("ARS", 2),
    ("AUD", 2),
    ("AWG", 2),
    ("AZN", 2),
    ("BAM", 2),
    ("BBD", 2),
    ("BDT", 2),
    ("BHD", 3),
    ("BIF", 0),
    ("BMD", 2),
    ("BND", 2),
    ("BOB", 2),
    ("BRL", 2),
    ("BSD", 2),
    ("BTN", 2),
    ("BWP", 2),
    ("BYN", 2),
    ("BZD", 2),
    ("CAD", 2),
    ("CDF", 2),
    ("CHF", 2),
    ("CLP", 0),
    ("CNY", 2),
    ("COP", 2),
    ("CRC", 2),
    ("CUP", 2),
    ("CVE", 2),
    ("CZK", 2),
    ("DJF", 0),
    ("DKK", 2),
    ("DOP", 2),
    ("DZD", 2),
    ("EGP", 2),
    ("ERN", 2),
    ("ETB", 2),
    ("EUR", 2),
    ("FJD", 2),
    ("FKP", 2),
    ("GBP", 2),
    ("GEL", 2),
    ("GHS", 2),
    ("GIP", 2),
    ("GMD", 2),
    ("GNF", 0),
    ("GTQ", 2),
    ("GYD", 2),
    ("HKD", 2),
    ("HNL", 2),
    ("HTG", 2),
    ("HUF", 2),
    ("IDR", 2),
    ("ILS", 2),
    ("INR", 2),
    ("IQD", 3),
    ("IRR", 2),
    ("ISK", 0),
    ("JMD", 2),
    ("JOD", 3),
    ("JPY", 0),
    ("KES", 2),
    ("KGS", 2),
    ("KHR", 2),
    ("KMF", 0),
    ("KPW", 2),
    ("KRW", 0),
    ("KWD", 3),
    ("KYD", 2),
    ("KZT", 2),
    ("LAK", 2),
    ("LBP", 2),
    ("LKR", 2),
    ("LRD", 2),
    ("LSL", 2),
    ("LYD", 3),
    ("MAD", 2),
    ("MDL", 2),
    ("MGA", 2),
    ("MKD", 2),
    ("MMK", 2),
    ("MNT", 2),
    ("MOP", 2),
    ("MRU", 2),
    ("MUR", 2),
    ("MVR", 2),
    ("MWK", 2),
    ("MXN", 2),
    ("MYR", 2),
    ("MZN", 2),
    ("NAD", 2),
    ("NGN", 2),
    ("NIO", 2),
    ("NOK", 2),
    ("NPR", 2),
    ("NZD", 2),
    ("OMR", 3),
    ("PAB", 2),
    ("PEN", 2),
    ("PGK", 2),
    ("PHP", 2),
    ("PKR", 2),
    ("PLN", 2),
    ("PYG", 0),
    ("QAR", 2),
    ("RON", 2),
    ("RSD", 2),
    ("RUB", 2),
    ("RWF", 0),
    ("SAR", 2),
    ("SBD", 2),
    ("SCR", 2),
    ("SDG", 2),
    ("SEK", 2),
    ("SGD", 2),
    ("SHP", 2),
    ("SLE", 2),
    ("SOS", 2),
    ("SRD", 2),
    ("SSP", 2),
    ("STN", 2),
    ("SVC", 2),
    ("SYP", 2),
    ("SZL", 2),
    ("THB", 2),
    ("TJS", 2),
    ("TMT", 2),
    ("TND", 3),
    ("TOP", 2),
    ("TRY", 2),
    ("TTD", 2),
    ("TWD", 2),
    ("TZS", 2),
    ("UAH", 2),
    ("UGX", 0),
    ("USD", 2),
    ("UYU", 2),
    ("UZS", 2),
    ("VES", 2),
    ("VND", 0),
    ("VUV", 0),
    ("WST", 2),
    ("XAF", 0),
    ("XCD", 2),
    ("XCG", 2),
    ("XOF", 0),
    ("XPF", 0),
    ("YER", 2),
    ("ZAR", 2),
    ("ZMW", 2),
    ("ZWG", 2),
];

fn lookup(code: &str) -> Option<u8> {
    let trimmed = code.trim().as_bytes();
    if trimmed.len() != 3 || !trimmed.iter().all(u8::is_ascii_alphabetic) {
        return None;
    }
    let upper = [
        trimmed[0].to_ascii_uppercase(),
        trimmed[1].to_ascii_uppercase(),
        trimmed[2].to_ascii_uppercase(),
    ];
    let key = std::str::from_utf8(&upper).ok()?;
    ISO4217_FIAT
        .binary_search_by_key(&key, |&(c, _)| c)
        .ok()
        .map(|idx| ISO4217_FIAT[idx].1)
}

/// True when `code` is one of the 155 circulating ISO-4217 fiat currencies.
pub fn is_iso4217_fiat(code: &str) -> bool {
    lookup(code).is_some()
}

/// ISO-4217 minor-unit decimal places for `code` (0 for JPY/KRW/..., 3 for
/// KWD/BHD/..., 2 for EUR/USD and any unrecognized or empty code).
pub fn fiat_decimals(code: &str) -> usize {
    usize::from(lookup(code).unwrap_or(2))
}

/// True when `quote_day` is on or before `requested_day` and no older than
/// [`MAX_CARRY_FORWARD_DAYS`] days before `requested_day`.
pub fn is_valid_quote_date(quote_day: i64, requested_day: i64) -> bool {
    quote_day <= requested_day && requested_day.saturating_sub(quote_day) <= MAX_CARRY_FORWARD_DAYS
}
