//! Offline interpretation of unpaid mining pool balances.

use crate::{ErrorKind, Input, Output, Response, number};
use serde_json::Value;
use std::borrow::Cow;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn parse(slug: &str, input: &Input) -> Output {
    let address = input.arguments["address"]
        .as_str()
        .unwrap_or_default()
        .trim();
    match slug {
        "2miners-etc" => two_miners(input, address),
        "herominers-kas" => hero_miners(input, "KAS", 8, hero_address(slug, address)),
        "herominers-prl" => hero_miners(input, "PRL", 8, hero_address(slug, address)),
        "herominers-quantus" => hero_miners(input, "QTC", 12, hero_address(slug, address)),
        "ocean" => ocean(input, address),
        "supportxmr" => support_xmr(input, address),
        "unmineable" => unmineable(input, address),
        _ => failure(ErrorKind::Shape, "Unrecognized mining pool."),
    }
}

fn failure(kind: ErrorKind, message: impl Into<String>) -> Output {
    Output {
        error: message.into(),
        ..Output::error(kind)
    }
}

fn json_body(response: &Response) -> Option<Cow<'_, Value>> {
    match &response.text {
        Some(text) => serde_json::from_str(text).ok().map(Cow::Owned),
        None => Some(Cow::Borrowed(&response.json)),
    }
}

// Public endpoint denials are transient only for 2Miners and HeroMiners.
// unMineable has its own ordering, including a special case for 429.
fn pool_http_error(pool: &str, status: u16, denied: ErrorKind) -> Option<Output> {
    let message = || format!("{pool} returned HTTP {status}.");
    match status {
        200..=299 => None,
        401 | 403 => Some(failure(denied, message())),
        500.. => Some(failure(ErrorKind::Transient, message())),
        _ => Some(Output::unclassified(message())),
    }
}

fn base58(text: &str) -> bool {
    text.bytes()
        .all(|c| c.is_ascii_alphanumeric() && !matches!(c, b'0' | b'O' | b'I' | b'l'))
}

fn bech32(text: &str) -> bool {
    text.bytes()
        .all(|c| b"qpzry9x8gf2tvdw0s3jn54khce6mua7l".contains(&c))
}

// Scale the exact integer before rounding to f64, including above 2^53.
fn from_units(units: u128, places: u8) -> f64 {
    format!("{units}e-{places}")
        .parse()
        .expect("unsigned decimal units")
}

fn stale_hours(input: &Input, last_share: f64) -> Option<i64> {
    let now = input.now_unix.map_or_else(
        || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64()
        },
        |now| now as f64,
    );
    let age = now - last_share;
    (last_share > 0.0 && age > 3600.0).then_some((age / 3600.0).floor() as i64)
}

fn two_miners(input: &Input, address: &str) -> Output {
    if !address
        .strip_prefix("0x")
        .is_some_and(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return failure(
            ErrorKind::Auth,
            "Enter the ETC payout address your miner uses on 2Miners.",
        );
    }
    let response = input.get(&format!("/api/accounts/{address}"));
    if response.status == 404 {
        return Output::unknown_with(
            "2Miners has no record of this address yet. Check your payout address and wait for your first shares.",
        );
    }
    if let Some(error) = pool_http_error("2Miners", response.status, ErrorKind::Transient) {
        return error;
    }
    let Some(payload) = json_body(response) else {
        return Output::error(ErrorKind::Shape);
    };
    let stats = &payload["stats"];
    if payload.get("error").is_some() || !stats.is_object() {
        return failure(ErrorKind::Shape, "2Miners did not return account stats.");
    }
    // Older replies mark unseen addresses with a zero timestamp, even without a balance.
    let last_share = stats["lastShare"].as_u64();
    if last_share == Some(0) {
        return Output::unknown_with(
            "2Miners has no record of this address yet. Check your payout address and wait for your first shares.",
        );
    }
    let (Some(balance), Some(last_share)) = (stats["balance"].as_u64(), last_share) else {
        return failure(
            ErrorKind::Shape,
            "2Miners did not return a valid unpaid balance or share time.",
        );
    };
    let warning_message = stale_hours(input, last_share as f64)
        .map(|h| format!("2Miners has had no shares from this address for {h} h."));
    Output {
        warning: warning_message.is_some(),
        warning_message,
        ..Output::reading(from_units(balance.into(), 9))
    }
}

fn hero_units(value: &Value) -> Option<u128> {
    let digits = value.as_str()?;
    if !(1..=20).contains(&digits.len()) || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn kaspa_address(address: &str) -> bool {
    address
        .strip_prefix("kaspa:")
        .is_some_and(|s| matches!(s.len(), 61 | 63) && bech32(s))
}

// Pearl mainnet is bech32m: witness version 1 or 2 with a 32-byte program. No version 0.
fn pearl_address(address: &str) -> bool {
    address
        .strip_prefix("prl1")
        .and_then(|s| s.strip_prefix(['p', 'z']))
        .is_some_and(|s| s.len() == 58 && bech32(s))
}

// Quantus mainnet is SS58 with prefix 189, so an address is 49 base58 characters from "qz".
fn quantus_address(address: &str) -> bool {
    address
        .strip_prefix("qz")
        .is_some_and(|s| s.len() == 47 && base58(s))
}

/// Whether this is a payout address of that HeroMiners pool's coin.
pub fn hero_address(slug: &str, address: &str) -> bool {
    match slug {
        "herominers-kas" => kaspa_address(address),
        "herominers-prl" => pearl_address(address),
        "herominers-quantus" => quantus_address(address),
        _ => false,
    }
}

/// One reader for every HeroMiners pool. They differ in coin, units and address format.
fn hero_miners(input: &Input, currency: &str, places: u8, valid_address: bool) -> Output {
    let invalid = || {
        failure(
            ErrorKind::Auth,
            format!("Enter the full {currency} payout address your miner uses on HeroMiners."),
        )
    };
    if !valid_address {
        return invalid();
    }
    let response = input.get("/api/stats_address");
    if let Some(error) = pool_http_error("HeroMiners", response.status, ErrorKind::Transient) {
        return error;
    }
    let Some(payload) = json_body(response) else {
        return Output::error(ErrorKind::Shape);
    };
    if let Some(error) = payload.get("error") {
        return match error.as_str() {
            Some("Not found") => Output::unknown_with(
                "HeroMiners has no record of this address yet. Check your payout address and wait for your first shares.",
            ),
            Some("Invalid address") => invalid(),
            _ => failure(
                ErrorKind::Shape,
                "HeroMiners did not return a valid unpaid balance.",
            ),
        };
    }
    let stats = &payload["stats"];
    let Some(balance) = hero_units(&stats["balance"]) else {
        return failure(
            ErrorKind::Shape,
            "HeroMiners did not return a valid unpaid balance.",
        );
    };
    let warning_message = hero_units(&stats["lastShare"])
        .and_then(|t| stale_hours(input, t as f64))
        .map(|h| format!("HeroMiners has had no shares from this address for {h} h."));
    Output {
        warning: warning_message.is_some(),
        warning_message,
        ..Output::reading(from_units(balance, places))
    }
}

fn ocean_address(address: &str) -> Option<String> {
    if address
        .get(..3)
        .is_some_and(|s| s.eq_ignore_ascii_case("bc1"))
    {
        let lower = address.to_ascii_lowercase();
        let suffix = &lower[3..];
        return ((11..=71).contains(&suffix.len()) && bech32(suffix)).then_some(lower);
    }
    ((26..=35).contains(&address.len()) && address.starts_with(['1', '3']) && base58(address))
        .then(|| address.to_owned())
}

fn has_error(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

// Python compares the original decimal before conversion. A nonzero
// negative mantissa can underflow to -0.0, which compares equal to zero.
fn nonnegative_decimal(value: &Value) -> Option<f64> {
    if let Some(rest) = value.as_str().and_then(|s| s.trim().strip_prefix('-')) {
        let mantissa = rest.split(['e', 'E']).next()?;
        if mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
            return None;
        }
    }
    number(value).filter(|&n| n >= 0.0)
}

fn ocean(input: &Input, address: &str) -> Output {
    let Some(address) = ocean_address(address) else {
        return failure(
            ErrorKind::Auth,
            "This is not a Bitcoin address, so it was not sent to OCEAN. \
             Paste the address your miner uses as its username, without the .workername part.",
        );
    };
    let response = input.get(&format!("/v1/statsnap/{address}"));
    if let Some(error) = pool_http_error("OCEAN", response.status, ErrorKind::Auth) {
        return error;
    }
    let Some(payload) = json_body(response) else {
        return Output::unclassified("JSONDecodeError: invalid OCEAN response");
    };
    let error = &payload["error"];
    if has_error(error) {
        let error_text = error
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| error.to_string());
        if error_text.to_ascii_lowercase().contains("no such user") {
            return Output {
                error: "OCEAN has no record of this address yet. Check that it is exactly the \
                        username your miner uses; a miner that has not sent shares yet also shows this."
                    .to_owned(),
                ..Output::unknown()
            };
        }
        let clipped: String = error_text.chars().take(200).collect();
        return failure(
            ErrorKind::Shape,
            format!("OCEAN answered with an error: {clipped}"),
        );
    }

    let result = &payload["result"];
    let Some(unpaid) = nonnegative_decimal(&result["unpaid"]) else {
        return failure(
            ErrorKind::Shape,
            "OCEAN's answer has no unpaid balance: the API shape may have changed",
        );
    };
    // "lastest" is the API's spelling.
    let now = input.now_unix.map_or_else(
        || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64()
        },
        |now| now as f64,
    );
    let mut notes = Vec::new();
    if let Some(last_share) =
        number(&result["lastest_share_ts"]).filter(|&t| t > 0.0 && now - t > 3600.0)
    {
        let hours = ((now - last_share) / 3600.0).floor() as i64;
        notes.push(format!(
            "OCEAN has had no shares from this address for {hours} h."
        ));
    }
    if unpaid == 0.0 && number(&result["estimated_payout_next_block"]).is_some_and(|n| n > 0.0) {
        notes.push(
            "OCEAN pays this address in every block it finds, so the unpaid balance stays at 0. \
             CashPilotClub cannot count those payouts yet."
                .to_owned(),
        );
    }
    let warning_message = (!notes.is_empty()).then(|| notes.join(" "));
    Output {
        payout_address: Some(address),
        hashrate: number(&result["hashrate_300s"]).filter(|&n| n >= 0.0),
        warning: warning_message.is_some(),
        warning_message,
        ..Output::reading(unpaid)
    }
}

fn support_xmr(input: &Input, address: &str) -> Output {
    let standard = address.len() == 95 && address.starts_with(['4', '8']);
    let integrated = address.len() == 106 && address.starts_with('4');
    if !(standard || integrated) || !base58(address) {
        return failure(
            ErrorKind::Auth,
            "This is not a Monero address, so it was not sent to SupportXMR. \
             Paste the address your miner uses as its username, without any .workername or +difficulty part.",
        );
    }
    let response = input.get(&format!("/api/miner/{address}/stats"));
    if let Some(error) = pool_http_error("SupportXMR", response.status, ErrorKind::Auth) {
        return error;
    }
    let Some(stats) = json_body(response) else {
        return Output::unclassified("JSONDecodeError: invalid SupportXMR response");
    };
    // txnCount does not establish whether this address has ever mined.
    let [Some(due), Some(paid), Some(last_hash), Some(total)] =
        ["amtDue", "amtPaid", "lastHash", "totalHashes"].map(|key| stats[key].as_u64())
    else {
        return failure(
            ErrorKind::Shape,
            "SupportXMR's answer has missing or invalid balance or mining history fields.",
        );
    };
    if due == 0 && paid == 0 && last_hash == 0 && total == 0 {
        return Output::unknown_with(
            "SupportXMR has no record of this address yet. Check that it is exactly the \
             username your miner uses; a miner that has not sent shares yet also shows this.",
        );
    }
    let warning_message = stale_hours(input, last_hash as f64)
        .map(|h| format!("SupportXMR has had no shares from this address for {h} h."));
    Output {
        warning: warning_message.is_some(),
        warning_message,
        ..Output::reading(from_units(due.into(), 12))
    }
}

fn unmineable(input: &Input, address: &str) -> Output {
    let coin = input.arguments["coin"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    if !(2..=10).contains(&coin.len()) || !coin.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return failure(
            ErrorKind::Auth,
            "Enter the ticker of the coin unMineable pays you, such as XMR, SHIB or DOGE.",
        );
    }
    if !(20..=128).contains(&address.len()) || !address.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return failure(
            ErrorKind::Auth,
            format!(
                "Enter the {coin} payout address your miner uses on unMineable, \
                 without the coin, worker name or referral code."
            ),
        );
    }

    let response = input.get(&format!("/v4/address/{address}"));
    let status = response.status;
    if matches!(status, 401 | 403 | 429 | 500..) {
        return failure(
            ErrorKind::Transient,
            format!("unMineable returned HTTP {status}."),
        );
    }
    let payload = json_body(response).unwrap_or_default();
    let success = payload["success"].as_bool();
    if success == Some(false) {
        let message = payload["msg"].as_str().unwrap_or_default();
        if message.starts_with("Invalid address") {
            return failure(
                ErrorKind::Auth,
                format!(
                    "unMineable does not accept this address for {coin}. \
                     Check the address and the coin, and that the address is on a network unMineable pays for this coin."
                ),
            );
        }
        if message.starts_with("Invalid or missing coin") {
            return failure(
                ErrorKind::Auth,
                format!("unMineable does not list the coin {coin}."),
            );
        }
    }
    if status >= 400 {
        return Output::unclassified(format!("unMineable returned HTTP {status}."));
    }
    let data = &payload["data"];
    if success != Some(true) || !data.is_object() {
        return failure(ErrorKind::Shape, "unMineable did not return address stats.");
    }
    match data["fresh"].as_bool() {
        Some(true) => {
            return Output::unknown_with(format!(
                "unMineable has no record of this {coin} address yet. Check that it is exactly the \
                 address your miner uses; a miner that has not sent shares yet also shows this."
            ));
        }
        Some(false) => {}
        None => return Output::error(ErrorKind::Shape),
    }
    let amount = |v: &Value| {
        v.as_str()?;
        nonnegative_decimal(v)
    };
    let (Some(balance), Some(threshold)) = (
        amount(&data["balance"]),
        amount(&data["payment_threshold"]).filter(|&n| n > 0.0),
    ) else {
        return failure(
            ErrorKind::Shape,
            "unMineable did not return a valid balance and payment threshold.",
        );
    };
    let flags = &data["err_flags"];
    let raised: Vec<&str> = [
        ("payment_error", "a payment error"),
        ("missing_memo", "a missing memo"),
        ("not_activated", "an address that is not activated"),
        ("restricted", "a restricted address"),
    ]
    .into_iter()
    .filter_map(|(key, desc)| (flags[key].as_bool() == Some(true)).then_some(desc))
    .collect();
    let warning_message = (!raised.is_empty()).then(|| {
        format!(
            "unMineable reports {} for this address.",
            raised.join(" and ")
        )
    });
    Output {
        payout_threshold: Some(threshold),
        warning: warning_message.is_some(),
        warning_message,
        ..Output::reading(balance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_decimal_sign_before_underflow() {
        for value in ["-1e-400", " -0.1E-500 ", "-1", "-NaN"] {
            assert_eq!(nonnegative_decimal(&Value::from(value)), None);
        }
        for value in ["-0", "-0.00E-400", "1e-400"] {
            assert_eq!(nonnegative_decimal(&Value::from(value)), Some(0.0));
        }
    }

    #[test]
    fn pool_warnings_carry_3x_messages() {
        use crate::{Context, Input, Response};
        use serde_json::json;

        let make_resp = |path: &str, body: Value| Response {
            method: "GET".to_owned(),
            path_suffix: path.to_owned(),
            status: 200,
            json: body,
            text: None,
            final_path: None,
        };

        // 2Miners stale share (3 hours old)
        let addr_2m = "0x1234567890abcdef1234567890abcdef12345678";
        let out_2m = parse(
            "2miners-etc",
            &Input::new(
                json!({"address": addr_2m}),
                Some(1000 + 3 * 3600 + 50),
                Context::default(),
                vec![make_resp(
                    &format!("/api/accounts/{addr_2m}"),
                    json!({"stats": {"balance": 1_000_000_000u64, "lastShare": 1000u64}}),
                )],
            ),
        );
        assert!(out_2m.warning);
        assert_eq!(
            out_2m.warning_message.as_deref(),
            Some("2Miners has had no shares from this address for 3 h.")
        );

        // HeroMiners stale share (2 hours old)
        let addr_hm = format!("kaspa:{}", "q".repeat(61));
        let out_hm = parse(
            "herominers-kas",
            &Input::new(
                json!({"address": addr_hm}),
                Some(1000 + 2 * 3600 + 10),
                Context::default(),
                vec![make_resp(
                    "/api/stats_address",
                    json!({"stats": {"balance": "100000000", "lastShare": "1000"}}),
                )],
            ),
        );
        assert!(out_hm.warning);
        assert_eq!(
            out_hm.warning_message.as_deref(),
            Some("HeroMiners has had no shares from this address for 2 h.")
        );

        // SupportXMR stale share (4 hours old)
        let addr_xmr = format!("4{}", "A".repeat(94));
        let out_xmr = parse(
            "supportxmr",
            &Input::new(
                json!({"address": addr_xmr}),
                Some(1000 + 4 * 3600 + 5),
                Context::default(),
                vec![make_resp(
                    &format!("/api/miner/{addr_xmr}/stats"),
                    json!({"amtDue": 1000, "amtPaid": 0, "lastHash": 1000, "totalHashes": 10}),
                )],
            ),
        );
        assert!(out_xmr.warning);
        assert_eq!(
            out_xmr.warning_message.as_deref(),
            Some("SupportXMR has had no shares from this address for 4 h.")
        );

        // unMineable err_flags
        let addr_um = "A".repeat(32);
        let out_um = parse(
            "unmineable",
            &Input::new(
                json!({"address": addr_um, "coin": "DOGE"}),
                None,
                Context::default(),
                vec![make_resp(
                    &format!("/v4/address/{addr_um}"),
                    json!({
                        "success": true,
                        "data": {
                            "fresh": false,
                            "balance": "12.5",
                            "payment_threshold": "30",
                            "err_flags": {"payment_error": true, "restricted": true}
                        }
                    }),
                )],
            ),
        );
        assert!(out_um.warning);
        assert_eq!(
            out_um.warning_message.as_deref(),
            Some("unMineable reports a payment error and a restricted address for this address.")
        );
    }
}
