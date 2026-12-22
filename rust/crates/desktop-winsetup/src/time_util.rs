//! Minimal RFC 3339 (nano) UTC parser/formatter matching Go `time.RFC3339Nano`
//! for `winvm.bootTime` (`internal/winvm/probe.go:255-261`) and
//! `setupresume.restarted` (`internal/setupresume/resume.go:158-172`).

/// Parsed UTC instant as nanoseconds since the Unix epoch (1970-01-01T00:00:00Z).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct UtcNanos(pub i128);

/// Parse an RFC 3339 timestamp with optional fractional seconds (up to 9 digits)
/// and either `Z`/`z` or `±HH:MM` offset into UTC nanoseconds since Unix epoch.
/// `None` for any other text, non-ASCII text included.
pub(crate) fn parse_rfc3339_nano(input: &str) -> Option<UtcNanos> {
    let s = input.trim();
    let bytes = s.as_bytes();
    // The fields are sliced by byte offset below, so every byte must be a character.
    if bytes.len() < 20 || !s.is_ascii() {
        return None;
    }
    // YYYY-MM-DD[T|t]HH:MM:SS
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !(bytes[10] == b'T' || bytes[10] == b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = parse_digits(&s[0..4])?;
    let month: u32 = parse_digits(&s[5..7])? as u32;
    let day: u32 = parse_digits(&s[8..10])? as u32;
    let hour: u32 = parse_digits(&s[11..13])? as u32;
    let minute: u32 = parse_digits(&s[14..16])? as u32;
    let second: u32 = parse_digits(&s[17..19])? as u32;

    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }

    let mut idx = 19;
    let mut nanos: u32 = 0;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        let frac_len = idx - frac_start;
        if frac_len == 0 || frac_len > 9 {
            return None;
        }
        let mut scale: u32 = 100_000_000;
        for &b in &bytes[frac_start..idx] {
            nanos += u32::from(b - b'0') * scale;
            scale /= 10;
        }
    }

    if idx >= bytes.len() {
        return None;
    }
    let offset_secs: i64 = match bytes[idx] {
        b'Z' | b'z' => {
            if idx + 1 != bytes.len() {
                return None;
            }
            0
        }
        b'+' | b'-' => {
            if idx + 6 != bytes.len() || bytes[idx + 3] != b':' {
                return None;
            }
            let sign: i64 = if bytes[idx] == b'+' { 1 } else { -1 };
            let off_h: i64 = parse_digits(&s[idx + 1..idx + 3])?;
            let off_m: i64 = parse_digits(&s[idx + 4..idx + 6])?;
            if off_h > 23 || off_m > 59 {
                return None;
            }
            sign * (off_h * 3600 + off_m * 60)
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)
        - offset_secs;
    Some(UtcNanos(
        i128::from(secs) * 1_000_000_000 + i128::from(nanos),
    ))
}

/// Format UTC nanoseconds in Go's `time.RFC3339Nano` UTC layout:
/// trailing fractional zeros are stripped, and the decimal point is omitted
/// when nanoseconds == 0.
pub(crate) fn format_rfc3339_nano_utc(ts: UtcNanos) -> String {
    let total_secs = ts.0.div_euclid(1_000_000_000) as i64;
    let nanos = ts.0.rem_euclid(1_000_000_000) as u32;
    let days = total_secs.div_euclid(86_400);
    let rem = total_secs.rem_euclid(86_400) as u32;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    if nanos == 0 {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    } else {
        let frac = format!("{nanos:09}");
        let trimmed = frac.trim_end_matches('0');
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{trimmed}Z")
    }
}

/// Normalize an RFC 3339 timestamp to UTC RFC 3339 Nano, or `""` if unparseable
/// (Go `internal/winvm/probe.go:255-261`).
pub fn normalize_boot_time(text: &str) -> String {
    match parse_rfc3339_nano(text) {
        Some(ts) => format_rfc3339_nano_utc(ts),
        None => String::new(),
    }
}

fn parse_digits(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

// Howard Hinnant's civil-from-days / days-from-civil algorithms (public domain).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}
