/// Cardinal rules for the twenty CashPilot locales, from app/i18n.
pub fn plural_category(locale: &str, count: f64) -> &'static str {
    let n = count.abs();
    if !n.is_finite() {
        return "other";
    }
    let whole = n.fract() == 0.0;
    // The server takes plural operands from the count as written. It writes
    // counts below 1e-4 with six fixed decimals, so one that rounds to
    // 0.000000 has no visible fraction (v = 0). The pl/ru/uk rules read v.
    let no_fraction = whole || (n < 0.0001 && format!("{n:.6}") == "0.000000");
    let million = n != 0.0 && n % 1_000_000.0 == 0.0;
    let last = (n % 100.0) as u8;
    let unit = last % 10;
    let lang = locale.split('-').next().unwrap_or_default();
    match lang {
        "en" | "de" | "nl" | "tr" | "it" | "es" if n == 1.0 => "one",
        "fr" | "pt" if n < 2.0 => "one",
        "it" | "es" | "fr" | "pt" if million => "many",
        "pl" | "ru" | "uk" if no_fraction => {
            if n == 1.0 || (lang != "pl" && unit == 1 && last != 11) {
                "one"
            } else if (2..=4).contains(&unit) && !(12..=14).contains(&last) {
                "few"
            } else {
                "many"
            }
        }
        "ar" if whole => match n {
            0.0 => "zero",
            1.0 => "one",
            2.0 => "two",
            _ if (3..=10).contains(&last) => "few",
            _ if (11..=99).contains(&last) => "many",
            _ => "other",
        },
        "hi" | "vi" if n <= 1.0 => "one",
        "fil" => {
            let digit = if whole {
                unit
            } else {
                // The last visible fractional digit determines the category.
                let text = if n < 0.0001 {
                    format!("{n:.6}")
                } else {
                    n.to_string()
                };
                text.trim_end_matches('0')
                    .bytes()
                    .rev()
                    .find(u8::is_ascii_digit)
                    .map_or(0, |ch| ch - b'0')
            };
            if matches!(digit, 4 | 6 | 9) {
                "other"
            } else {
                "one"
            }
        }
        _ => "other",
    }
}

fn decimal_comma(locale: &str) -> bool {
    matches!(
        locale,
        "es" | "pt-BR" | "fr" | "de" | "it" | "nl" | "pl" | "ru" | "uk" | "tr" | "id" | "vi"
    )
}

/// Ungrouped decimal with the server's locale-specific separator.
pub fn decimal(locale: &str, value: f64, digits: usize) -> String {
    let text = format!("{value:.digits$}");
    if decimal_comma(locale) {
        text.replace('.', ",")
    } else {
        text
    }
}

/// The server renders # as a plain number. Desktop groups Latin digits and
/// uses up to 15 fractional places, without padding trailing zeroes.
pub(crate) fn desktop_number(locale: &str, value: f64) -> String {
    let mut text = value.abs().to_string();
    if text
        .split_once('.')
        .is_some_and(|(_, frac)| frac.len() > 15)
    {
        text = format!("{:.15}", value.abs())
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned();
    }
    let (integer, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let separator = match locale {
        "fr" => '\u{202f}',
        "pl" | "ru" | "uk" => '\u{a0}',
        _ if decimal_comma(locale) => '.',
        _ => ',',
    };
    let mut out = String::new();
    if value.is_sign_negative() {
        if locale == "ar" {
            out.push('\u{200e}');
        }
        out.push('-');
    }
    let group = integer.len() >= if matches!(locale, "es" | "pl") { 5 } else { 4 };
    let width = if locale == "hi" { 2 } else { 3 };
    for (index, digit) in integer.char_indices() {
        let left = integer.len() - index;
        if group && index > 0 && left >= 3 && (left - 3) % width == 0 {
            out.push(separator);
        }
        out.push(digit);
    }
    if !fraction.is_empty() {
        out.push(if decimal_comma(locale) { ',' } else { '.' });
        out.push_str(fraction);
    }
    out
}
