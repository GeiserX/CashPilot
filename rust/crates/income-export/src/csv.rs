use super::{Format, Record, date};

pub const HEADER: &str = "date,period_start,kind,service,coin,amount,usd_rate,usd_value,local_currency,local_rate,local_value,method";
pub const KOINLY_HEADER: &str = "Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash";

const CHUNK_ROWS: usize = 500;

pub(super) struct Writer {
    desktop: bool,
    chunks: Vec<String>,
    buffer: String,
    rows: usize,
}

impl Writer {
    pub fn new(format: Format) -> Self {
        let header = match format {
            Format::Desktop | Format::CashPilot => HEADER,
            Format::KoinlyCash | Format::KoinlyAccrual => KOINLY_HEADER,
        };
        Self {
            desktop: format == Format::Desktop,
            chunks: Vec::new(),
            buffer: format!("{header}\r\n"),
            rows: 0,
        }
    }

    pub fn income(&mut self, record: &Record<'_>, currency: &str, local: Option<f64>) {
        let usd = record.usd();
        let local_value = usd.zip(local).map(|(u, r)| u * r);
        self.row(
            [
                &date::iso(record.day),
                &record.since.map(date::iso).unwrap_or_default(),
                record.kind,
                record.service.slug,
                &record.coin,
                &number(Some(record.amount), 12, self.desktop),
                &number(record.usd_rate, 12, self.desktop),
                &number(usd, 8, self.desktop),
                currency,
                &number(local, 12, self.desktop),
                &number(local_value, 8, self.desktop),
                record.method,
            ],
            &[3, 4, 8, 11],
        );
    }

    pub fn row(&mut self, fields: [&str; 12], text_columns: &[usize]) {
        for (index, field) in fields.into_iter().enumerate() {
            if index != 0 {
                self.buffer.push(',');
            }
            let guard = text_columns.contains(&index) && dangerous(field, self.desktop);
            // Go encoding/csv also quotes a leading space and the PostgreSQL
            // terminator. Apply this check after the spreadsheet guard.
            let quote = field.contains([',', '"', '\r', '\n'])
                || (self.desktop
                    && !guard
                    && (field == "\\." || field.starts_with(char::is_whitespace)));
            if quote {
                self.buffer.push('"');
            }
            if guard {
                self.buffer.push('\'');
            }
            if quote {
                for ch in field.chars() {
                    match ch {
                        '"' => self.buffer.push_str("\"\""),
                        '\r' if self.desktop => (),
                        '\n' if self.desktop => self.buffer.push_str("\r\n"),
                        _ => self.buffer.push(ch),
                    }
                }
                self.buffer.push('"');
            } else {
                self.buffer.push_str(field);
            }
        }
        self.buffer.push_str("\r\n");
        self.rows += 1;
        if self.rows == CHUNK_ROWS {
            self.chunks.push(std::mem::take(&mut self.buffer));
            self.rows = 0;
        }
    }

    pub fn finish(mut self) -> Vec<String> {
        if !self.buffer.is_empty() {
            self.chunks.push(self.buffer);
        }
        self.chunks
    }
}

fn dangerous(value: &str, desktop: bool) -> bool {
    let trimmed = value.trim_start_matches(|c: char| {
        c.is_whitespace() || (!desktop && ('\u{1c}'..='\u{1f}').contains(&c))
    });
    value.starts_with(['\t', '\r', '\n'])
        || trimmed.starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])
}

pub(super) fn number(value: Option<f64>, places: usize, desktop: bool) -> String {
    let Some(value) = value.filter(|v| v.is_finite()) else {
        return String::new();
    };
    let formatted = format!("{value:.places$}");
    let compact = formatted.trim_end_matches('0').trim_end_matches('.');
    if desktop && compact == "-0" {
        "0".into()
    } else {
        compact.into()
    }
}
