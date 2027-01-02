//! Offline collector parsers. The caller supplies authenticated responses in request order.

use serde::Deserialize;
use serde_json::Value;
use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, BTreeSet};

mod bandwidth;
mod devices;
mod nodes;
mod pools;

pub use bandwidth::proxyrack_amount;
pub use devices::grass_settled_points;
pub use nodes::storj_payout_cents;
pub use pools::hero_address;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Reading,
    Unknown,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ErrorKind {
    Auth,
    Transient,
    Shape,
    Unread,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub state: State,
    pub balance: Option<f64>,
    pub currency: Option<String>,
    pub error_kind: Option<ErrorKind>,
    pub error: String,
    pub warning: bool,
    pub warning_message: Option<String>,
    pub nodes: Option<Vec<Value>>,
    pub unlinked_devices: Option<Vec<String>>,
    pub payout_address: Option<String>,
    pub payout_threshold: Option<f64>,
    pub hashrate: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Context {
    pub device_ids: BTreeSet<String>,
    pub node_readings: Option<Vec<Value>>,
    pub previous_balance: Option<f64>,
    pub unreached_workers: Vec<String>,
    pub node_readers: BTreeMap<String, String>,
    pub known_nodes: BTreeSet<String>,
    pub workers_settling: bool,
}

#[derive(Debug)]
pub struct Response {
    pub method: String,
    pub path_suffix: String,
    pub status: u16,
    pub json: Value,
    pub text: Option<String>,
    pub final_path: Option<String>,
}

#[derive(Debug)]
pub struct Input {
    pub arguments: Value,
    pub now_unix: Option<i64>,
    pub context: Context,
    responses: Vec<Response>,
    cursor: Cell<usize>,
    mismatch: OnceCell<String>,
}

impl Output {
    fn new(state: State, balance: Option<f64>, error: String) -> Self {
        Self {
            state,
            balance,
            currency: None,
            error_kind: None,
            error,
            warning: false,
            warning_message: None,
            nodes: None,
            unlinked_devices: None,
            payout_address: None,
            payout_threshold: None,
            hashrate: None,
        }
    }

    pub fn reading(balance: f64) -> Self {
        if !balance.is_finite() {
            return Self::error(ErrorKind::Shape);
        }
        Self::new(State::Reading, Some(balance), String::new())
    }

    pub fn error(kind: ErrorKind) -> Self {
        let message = match kind {
            ErrorKind::Auth => "authentication failed",
            ErrorKind::Transient => "temporary provider failure",
            ErrorKind::Shape => "invalid provider response",
            ErrorKind::Unread => "no usable readings",
        };
        Self::with_error(kind, message)
    }

    pub fn with_error(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            error_kind: Some(kind),
            ..Self::unclassified(message)
        }
    }

    pub fn unclassified(message: impl Into<String>) -> Self {
        Self::new(State::Error, None, message.into())
    }

    pub fn unknown() -> Self {
        Self::unknown_with("pool has no record of this address")
    }

    pub fn unknown_with(message: impl Into<String>) -> Self {
        Self::new(State::Unknown, None, message.into())
    }
}

/// Accept finite JSON numbers and decimal strings. Null and bool are not amounts.
pub fn number(value: &Value) -> Option<f64> {
    let amount = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    amount.is_finite().then_some(amount)
}

/// Apply after handling any provider-specific redirects, retries or missing records.
pub fn status_error(status: u16) -> Option<Output> {
    match status {
        200..=299 => None,
        401 | 403 => Some(Output::error(ErrorKind::Auth)),
        // The number tells a limit on requests from a provider that is down.
        429 => Some(Output::with_error(
            ErrorKind::Transient,
            "temporary provider failure (HTTP 429)",
        )),
        500..=599 => Some(Output::error(ErrorKind::Transient)),
        _ => Some(Output::unclassified(format!("HTTP {status}"))),
    }
}

impl Input {
    pub fn new(
        arguments: Value,
        now_unix: Option<i64>,
        context: Context,
        responses: Vec<Response>,
    ) -> Self {
        Self {
            arguments,
            now_unix,
            context,
            responses,
            cursor: Cell::new(0),
            mismatch: OnceCell::new(),
        }
    }

    pub fn get(&self, path: &str) -> &Response {
        self.request("GET", path)
    }

    pub fn post(&self, path: &str) -> &Response {
        self.request("POST", path)
    }

    fn request(&self, method: &str, path: &str) -> &Response {
        // A parser may recover from an HTTP error. Preserve protocol mismatches
        // separately so even a successful fallback cannot mask an invalid replay.
        static UNAVAILABLE: Response = Response {
            method: String::new(),
            path_suffix: String::new(),
            status: 0,
            json: Value::Null,
            text: None,
            final_path: None,
        };
        let index = self.cursor.get();
        let path = path.split_once('?').map_or(path, |(path, _)| path);
        let Some(response) = self.responses.get(index) else {
            self.mismatch
                .get_or_init(|| format!("extra request {method} {path}"));
            return &UNAVAILABLE;
        };
        self.cursor.set(index + 1);
        if response.method != method
            || response.path_suffix.is_empty()
            || !path.ends_with(&response.path_suffix)
        {
            self.mismatch.get_or_init(|| {
                format!(
                    "request {} expected {} …{}, got {method} {path}",
                    index + 1,
                    response.method,
                    response.path_suffix
                )
            });
            return &UNAVAILABLE;
        }
        response
    }
}

enum Currency {
    Fixed(&'static str),
    PayoutCoin,
}

use Currency::{Fixed, PayoutCoin};

pub struct Provider {
    pub slug: &'static str,
    currency: Currency,
    parser: fn(&str, &Input) -> Output,
}

const fn provider(
    slug: &'static str,
    currency: Currency,
    parser: fn(&str, &Input) -> Output,
) -> Provider {
    Provider {
        slug,
        currency,
        parser,
    }
}

pub const PROVIDERS: &[Provider] = &[
    provider("2miners-etc", Fixed("ETC"), pools::parse),
    provider("anyone-protocol", Fixed("ANYONE"), nodes::parse),
    provider("bitping", Fixed("USD"), nodes::parse),
    provider("bytelixir", Fixed("USD"), bandwidth::parse),
    provider("earnapp", Fixed("USD"), devices::parse),
    provider("earnfm", Fixed("USD"), bandwidth::parse),
    provider("grass", Fixed("GRASS"), devices::parse),
    provider("herominers-kas", Fixed("KAS"), pools::parse),
    provider("herominers-prl", Fixed("PRL"), pools::parse),
    provider("herominers-quantus", Fixed("QTC"), pools::parse),
    provider("honeygain", Fixed("USD"), devices::parse),
    provider("idlepay", Fixed("USD"), devices::parse),
    provider("iproyal", Fixed("USD"), bandwidth::parse),
    provider("mysterium", Fixed("MYST"), nodes::parse),
    provider("ocean", Fixed("BTC"), pools::parse),
    provider("packetstream", Fixed("USD"), bandwidth::parse),
    provider("proxyrack", Fixed("USD"), bandwidth::parse),
    provider("repocket", Fixed("USD"), bandwidth::parse),
    provider("salad", Fixed("USD"), devices::parse),
    provider("storj", Fixed("USD"), nodes::parse),
    provider("supportxmr", Fixed("XMR"), pools::parse),
    provider("traffmonetizer", Fixed("USD"), bandwidth::parse),
    provider("unmineable", PayoutCoin, pools::parse),
    provider("vast-ai", Fixed("USD"), nodes::parse),
];

/// Consume one request sequence. Invalid dispatch and replay errors are distinct
/// from provider errors, which are reported in the returned output.
pub fn parse(slug: &str, input: Input) -> Result<Output, String> {
    let provider = PROVIDERS
        .iter()
        .find(|p| p.slug == slug)
        .ok_or_else(|| format!("unknown collector {slug}"))?;
    let mut output = (provider.parser)(slug, &input);
    if let Some(error) = input.mismatch.into_inner() {
        return Err(error);
    }
    // A parser that reports an error stops there, while a live reader goes on with the next
    // node or device. The answers that are left do not replace that error.
    if output.state == State::Reading && input.cursor.get() != input.responses.len() {
        return Err(format!(
            "{} unused responses",
            input.responses.len() - input.cursor.get()
        ));
    }
    if output.state == State::Reading {
        output.currency = Some(match provider.currency {
            Fixed(currency) => currency.to_owned(),
            PayoutCoin => input.arguments["coin"]
                .as_str()
                .map(str::trim)
                .filter(|coin| !coin.is_empty())
                .ok_or("missing payout coin")?
                .to_ascii_uppercase(),
        });
    }
    Ok(output)
}
