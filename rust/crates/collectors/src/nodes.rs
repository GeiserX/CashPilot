use crate::{ErrorKind, Input, Output, Response, number, status_error};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn parse(slug: &str, input: &Input) -> Output {
    match slug {
        "anyone-protocol" => anyone(input),
        "bitping" => bitping(input),
        "mysterium" => mysterium(input),
        "storj" => storj(input),
        "vast-ai" => vast(input),
        _ => Output::unclassified("unsupported node collector"),
    }
}

fn body(response: &Response) -> Option<Cow<'_, Value>> {
    match &response.text {
        Some(raw) => serde_json::from_str(raw).ok().map(Cow::Owned),
        None => Some(Cow::Borrowed(&response.json)),
    }
}

fn get_with_refresh<'a>(input: &'a Input, path: &str) -> &'a Response {
    let response = input.get(path);
    if response.status == 401 {
        input.get(path)
    } else {
        response
    }
}

// The web collectors only classify 401/403 and server errors.
fn web_error(status: u16) -> Option<Output> {
    match status {
        429 => Some(Output::unclassified("HTTP 429")),
        _ => status_error(status),
    }
}

// Decimal formatting rounds the original float to nearest, ties to even, as
// Python round does. Scaling the float first can introduce a spurious tie.
fn rounded(value: f64, places: usize) -> f64 {
    format!("{value:.places$}").parse().unwrap_or(value)
}

fn anyone(input: &Input) -> Output {
    let fingerprints = input.arguments["fingerprints"].as_str().unwrap_or_default();
    let mut fingerprints = fingerprints
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .peekable();
    if fingerprints.peek().is_none() {
        return Output::unclassified("No fingerprints configured");
    }

    let mut total = 0.0_f64;
    for fingerprint in fingerprints {
        let response =
            input.get("/pb-19qeB0qlobop3QHOCiR_rQLUR7phal0avuJQJLSs~process@1.0/as/rewards");
        match response.status {
            200..=299 => {}
            404 => return Output::unclassified("Anyone relay-rewards process not found (404)"),
            status => return Output::unclassified(format!("HTTP {status}")),
        }
        let Some(data) = body(response) else {
            return Output::unclassified("invalid rewards JSON");
        };
        if data["fingerprint"].as_str() != Some(fingerprint) {
            return Output::unclassified("Anyone rewards response does not echo that fingerprint");
        }
        let raw: Cow<'_, str> = match &data["reward"] {
            Value::Null => continue,
            Value::String(s) if s.is_empty() => continue,
            Value::String(s) => Cow::Borrowed(s.trim()),
            // JSON integers larger than u64 can arrive in floating-point form.
            Value::Number(n) if n.is_f64() => {
                let Some(amount) = n.as_f64() else {
                    return Output::unclassified("unexpected reward format");
                };
                Cow::Owned(format!("{:.0}", amount.trunc()))
            }
            Value::Number(n) => Cow::Owned(n.to_string()),
            _ => return Output::unclassified("unexpected reward format"),
        };
        // Convert the integer base units and the 18-place scale together,
        // without first rounding a potentially very large integer to f64.
        let digits = raw.strip_prefix(['+', '-']).unwrap_or(&raw);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Output::unclassified("unexpected reward format");
        }
        let Ok(tokens) = format!("{raw}e-18").parse::<f64>() else {
            return Output::unclassified("unexpected reward format");
        };
        total += tokens;
        if !total.is_finite() {
            return Output::unclassified("reward out of range");
        }
    }
    Output::reading(rounded(total.max(0.0), 6))
}

fn bitping(input: &Input) -> Output {
    let response = get_with_refresh(input, "/api/v2/payouts/earnings");
    if let Some(error) = web_error(response.status) {
        return error;
    }
    let Some(data) = body(response) else {
        return Output::unclassified("invalid Bitping JSON");
    };
    let Some(raw) = data.get("usdEarnings").filter(|v| !v.is_null()) else {
        return Output::with_error(
            ErrorKind::Shape,
            "usdEarnings field missing — API shape may have changed",
        );
    };
    match number(raw) {
        Some(usd) => Output::reading(rounded(usd, 4)),
        None => Output::with_error(
            ErrorKind::Shape,
            "usdEarnings field invalid — API shape may have changed",
        ),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

fn mystnodes_missed(
    node: &str,
    unreached: &[String],
    node_readers: &std::collections::BTreeMap<String, String>,
) -> String {
    let reader = node_readers.get(node).map(String::as_str);
    if !unreached.is_empty()
        && (reader.is_none() || reader.is_some_and(|r| unreached.iter().any(|u| u == r)))
    {
        let where_text = reader
            .map(str::to_owned)
            .unwrap_or_else(|| unreached.join(", "));
        let worker = if reader.is_some() || unreached.len() == 1 {
            "worker"
        } else {
            "workers"
        };
        return format!(
            "CashPilotClub couldn't reach {worker} {where_text} to read node {node}; the balance uses its last reading."
        );
    }
    let last = reader
        .map(|r| format!(", last read on {r}"))
        .unwrap_or_default();
    format!("No worker reported node {node} this time{last}; the balance uses its last reading.")
}

fn mysterium(input: &Input) -> Output {
    let response = get_with_refresh(input, "/api/v2/node");
    let account_nodes = if (200..300).contains(&response.status) {
        body(response).and_then(|data| online_node_ids(&data))
    } else {
        None
    };

    // Replace duplicate reports without moving the node in arrival order.
    // The cloud list only informs warnings, never the balance.
    let mut latest = HashMap::new();
    let mut order = Vec::new();
    for report in input.context.node_readings.iter().flatten() {
        let Some(id) = report["node"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        if !truthy(&report["error"]) && latest.insert(id, report).is_none() {
            order.push(id);
        }
    }

    let read_ids: HashSet<String> = order.iter().map(|id| id.to_lowercase()).collect();
    let mut unread: Vec<String> = account_nodes
        .unwrap_or_default()
        .into_iter()
        .filter(|id| !read_ids.contains(id))
        .collect();
    unread.sort();

    let mut unreached: Vec<String> = Vec::new();
    for name in &input.context.unreached_workers {
        if !unreached.contains(name) {
            unreached.push(name.clone());
        }
    }

    let missed: Vec<String> = unread
        .iter()
        .filter(|id| input.context.known_nodes.contains(id.as_str()))
        .map(|id| mystnodes_missed(id, &unreached, &input.context.node_readers))
        .collect();
    let mut never: Vec<String> = unread
        .iter()
        .filter(|id| !input.context.known_nodes.contains(id.as_str()))
        .cloned()
        .collect();

    if order.is_empty() && !missed.is_empty() && never.is_empty() {
        return Output {
            error: format!(
                "{} CashPilotClub tries again on the next collection.",
                missed.join(" ")
            ),
            ..Output::error(ErrorKind::Unread)
        };
    }

    if order.is_empty() {
        let mut msg = String::new();
        for m in &missed {
            msg.push_str(m);
            msg.push(' ');
        }
        if !unreached.is_empty() && missed.is_empty() {
            let label = if unreached.len() == 1 {
                "worker"
            } else {
                "workers"
            };
            msg.push_str(&format!(
                "CashPilotClub couldn't reach {label} {}. ",
                unreached.join(", ")
            ));
        }
        msg.push_str("No CashPilotClub worker could read a Mysterium node's own balance");
        if !unread.is_empty() {
            msg.push_str(&format!(" ({})", unread.join(", ")));
        }
        msg.push_str(
            ". CashPilotClub reads it inside the node, so the node has to run on a CashPilotClub worker \
             that is online and up to date. MystNodes' cloud total covers the last 30 days only, \
             so it is not used.",
        );
        return Output {
            error: msg,
            ..Output::error(ErrorKind::Unread)
        };
    }

    let mut total = 0.0;
    let mut nodes = Vec::with_capacity(order.len());
    for id in order {
        let report = latest[id];
        let (Some(balance), Some(lifetime)) =
            (number(&report["balance"]), number(&report["lifetime"]))
        else {
            return Output::error(ErrorKind::Shape);
        };
        let mut node = json!({"node": id, "balance": balance, "lifetime": lifetime});
        if let Some(obj) = report.as_object() {
            for field in ["worker_id", "account_id"] {
                if let Some(val) = obj.get(field) {
                    node[field] = val.clone();
                }
            }
        }
        for field in ["settled_net", "settled_fees"] {
            if !report[field].is_null() {
                let Some(amount) = number(&report[field]) else {
                    return Output::error(ErrorKind::Shape);
                };
                node[field] = json!(amount);
            }
        }
        total += balance;
        nodes.push(node);
    }
    if !total.is_finite() {
        return Output::error(ErrorKind::Shape);
    }

    if input.context.workers_settling {
        never.clear();
    }
    let mut sentences = missed;
    if !never.is_empty() {
        let which = if never.len() == 1 {
            "1 online node".to_owned()
        } else {
            format!("{} online nodes", never.len())
        };
        sentences.push(format!(
            "{which} on your MystNodes account ran on no CashPilotClub worker this time, so the Mysterium \
             balance leaves out what they hold, or uses what they last reported: {}. \
             CashPilotClub can only read a node that runs on one of its workers.",
            never.join(", ")
        ));
    }
    let warning_message = (!sentences.is_empty()).then(|| sentences.join(" "));
    Output {
        nodes: Some(nodes),
        warning: warning_message.is_some(),
        warning_message,
        ..Output::reading(rounded(total, 6))
    }
}

fn online_node_ids(data: &Value) -> Option<Vec<String>> {
    let listed = data["nodes"].as_array()?;
    let mut ids = Vec::new();
    for node in listed {
        let Some(id) = node["identity"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        let status = &node["nodeStatus"];
        if truthy(status) && !status.is_object() {
            // An unusable listing cannot establish that a worker missed a node.
            return None;
        }
        if truthy(&status["online"]) {
            ids.push(id.to_lowercase());
        }
    }
    Some(ids)
}

fn storj(input: &Input) -> Output {
    let urls = input.arguments["api_url"].as_str().unwrap_or_default();
    let mut seen = HashSet::new();
    let mut urls: Vec<_> = urls
        .split(',')
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|url| !url.is_empty() && seen.insert(*url))
        .collect();
    if urls.is_empty() {
        urls.push("http://localhost:14002");
    }
    let mut total = 0.0;
    let mut warnings = Vec::new();
    for url in &urls {
        let mut response = input.get("/api/sno/estimated-payout");
        if response.status == 404 {
            response = input.get("/api/sno");
        }
        let mut payout = storj_payout(response);
        let Some(balance) = payout.balance else {
            if urls.len() > 1 {
                payout.error = format!("Storagenode at {url}: {}", payout.error);
            }
            return payout;
        };
        total += balance;

        // Always consume each successful node's probe, even after a warning.
        let probe = input.get("/api/sno/");
        if (200..300).contains(&probe.status)
            && let Some(reason) = body(probe).and_then(|data| storj_warning(&data, input.now_unix))
        {
            warnings.push(if urls.len() > 1 {
                format!("Node {url}: {reason}")
            } else {
                reason
            });
        }
    }
    let warning_message = (!warnings.is_empty()).then(|| warnings.join(" "));
    Output {
        warning: warning_message.is_some(),
        warning_message,
        ..Output::reading(rounded(total, 4))
    }
}

fn storj_payout(response: &Response) -> Output {
    if let Some(error) = web_error(response.status) {
        return error;
    }
    let Some(data) = body(response) else {
        return Output::unclassified("invalid storagenode JSON");
    };
    match storj_payout_cents(&data) {
        Ok(Some(amount)) => Output::reading(rounded(amount / 100.0, 4)),
        Ok(None) => Output::error(ErrorKind::Shape),
        Err(message) => Output::unclassified(message),
    }
}

/// Return the unrounded cents for one node. Missing payout fields yield
/// `Ok(None)`, malformed values yield an error, and an explicit zero is valid.
pub fn storj_payout_cents(data: &Value) -> Result<Option<f64>, &'static str> {
    let cents = if let Some(month) = data.get("currentMonth") {
        if month.as_array().is_some_and(Vec::is_empty) {
            return Ok(None);
        }
        let Some(month) = month.as_object() else {
            return Err("invalid storagenode currentMonth");
        };
        let keys = [
            "egressBandwidthPayout",
            "egressRepairAuditPayout",
            "diskSpacePayout",
        ];
        let mut fields = keys.iter().filter_map(|key| month.get(*key)).peekable();
        if fields.peek().is_none() {
            return Ok(None);
        }
        fields.map(Value::as_f64).sum::<Option<f64>>()
    } else if let Some(value) = data
        .get("estimatedPayout")
        .or_else(|| data.get("currentMonthExpectations"))
    {
        value.as_f64()
    } else {
        return Ok(None);
    };
    cents.map(Some).ok_or("invalid storagenode payout in cents")
}

/// Why the satellites cannot reach a node, or not fully. A missing or unreadable ping time is
/// no claim, and a node that started less than 15 minutes ago was not pinged yet.
fn storj_warning(data: &Value, now_unix: Option<i64>) -> Option<String> {
    let now = now_unix.map(|t| t as f64).unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    });
    let young = data["startedAt"]
        .as_str()
        .and_then(node_time)
        .is_some_and(|start| now - start < 900.0);
    let ping = data["lastPinged"].as_str().filter(|_| !young);
    let mut notes = Vec::new();
    if let Some(ping) = ping {
        if ping.starts_with("0001-01-01") {
            notes.push(
                "No satellite has EVER successfully reached this node — it is being counted \
                 offline. Check that the advertised ADDRESS matches your current public IP (prefer \
                 a DDNS hostname) and that port 28967 TCP+UDP is forwarded."
                    .to_owned(),
            );
        } else if let Some(time) = node_time(ping).filter(|time| now - time > 10_800.0) {
            // The time as the node wrote it, without the fraction of a second.
            let (seconds, rest) = ping.split_at("2026-12-18T12:00:00".len());
            let zone = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
            let zone = if matches!(zone, "" | "Z") {
                "+00:00"
            } else {
                zone
            };
            notes.push(format!(
                "No satellite has reached this node for {:.0}h (last ping {seconds}{zone}) — it is \
                 being counted offline. Check the advertised ADDRESS and that port 28967 TCP+UDP \
                 is forwarded.",
                (now - time) / 3600.0
            ));
        }
    }
    // "Refreshing" is normal at the start, so only this value is a problem.
    if data["quicStatus"] == "Misconfigured" {
        notes.push(
            "QUIC is misconfigured: UDP on port 28967 is not reaching the node. TCP transfers \
             still work, but forward UDP 28967 too for full performance."
                .to_owned(),
        );
    }
    (!notes.is_empty()).then(|| notes.join(" "))
}

// Storj emits Go timestamps with optional fractional seconds. Treat a missing
// offset as UTC, but never infer a time of day from a date alone.
fn node_time(raw: &str) -> Option<f64> {
    fn digits(s: &str, width: usize) -> Option<i64> {
        if s.len() != width || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }
    fn hour_minute(s: &str) -> Option<i64> {
        let (hour, minute) = s.split_once(':')?;
        let (hour, minute) = (digits(hour, 2)?, digits(minute, 2)?);
        (hour < 24 && minute < 60).then_some(hour * 3600 + minute * 60)
    }
    let (date, clock) = raw.split_once('T')?;
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let year = digits(year, 4)?;
    let month = digits(month, 2)? as usize;
    let day = digits(day, 2)?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let lengths = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if year == 0 || !(1..=12).contains(&month) || !(1..=lengths[month - 1]).contains(&day) {
        return None;
    }
    let y = year - 1;
    let days = 365 * y + y / 4 - y / 100 + y / 400 - 719_162
        + lengths[..month - 1].iter().sum::<i64>()
        + day
        - 1;
    let (clock, offset) = if let Some((time, zone)) = clock.split_once('+') {
        (time, hour_minute(zone)?)
    } else if let Some((time, zone)) = clock.split_once('-') {
        (time, -hour_minute(zone)?)
    } else {
        (clock.strip_suffix('Z').unwrap_or(clock), 0)
    };
    let (time, second) = clock.rsplit_once(':')?;
    let (second, fraction) = match second.split_once('.') {
        Some((s, digits)) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => (
            s,
            format!("0.{}", &digits[..digits.len().min(6)])
                .parse::<f64>()
                .ok()?,
        ),
        Some(_) => return None,
        None => (second, 0.0),
    };
    let second = digits(second, 2)?;
    if second >= 60 {
        return None;
    }
    Some((days * 86_400 + hour_minute(time)? + second - offset) as f64 + fraction)
}

fn vast(input: &Input) -> Output {
    let path = "/api/v0/users/me/machine-earnings";
    let mut response = input.get(path);
    for _ in 0..2 {
        if response.status != 429 && response.status < 500 {
            break;
        }
        response = input.get(path);
    }
    if !(200..300).contains(&response.status) {
        return Output::unclassified(format!("HTTP {}", response.status));
    }
    match body(response).and_then(|data| vast_earnings(&data)) {
        // Go's math.Round uses half away from zero.
        Some(total) => Output::reading((total * 10_000.0).round() / 10_000.0),
        None => Output::unclassified("invalid Vast.ai machine earnings response"),
    }
}

// Match the desktop decoder's numeric fields: missing and null default to
// zero, while a wrong type fails decoding even in an unused fallback.
fn vast_number(value: &Value) -> Option<f64> {
    if value.is_null() {
        Some(0.0)
    } else {
        value.as_f64()
    }
}

fn vast_machines(rows: &Value) -> Option<f64> {
    if rows.is_null() {
        return Some(0.0);
    }
    let mut sum = 0.0;
    for row in rows.as_array()? {
        if !row.is_object() && !row.is_null() {
            return None;
        }
        if !row["machine_id"].is_null() && !row["machine_id"].is_i64() {
            return None;
        }
        let total = vast_number(&row["total"])?;
        let earned = vast_number(&row["total_earn"])?;
        let components = vast_number(&row["gpu_earn"])?
            + vast_number(&row["sto_earn"])?
            + vast_number(&row["bwu_earn"])?
            + vast_number(&row["bwd_earn"])?;
        sum += if total != 0.0 {
            total
        } else if earned != 0.0 {
            earned
        } else {
            components
        };
    }
    Some(sum)
}

fn vast_earnings(data: &Value) -> Option<f64> {
    let current = &data["current"];
    let summary = &data["summary"];
    for block in [data, current, summary] {
        if !block.is_object() && !block.is_null() {
            return None;
        }
    }
    let primary = vast_machines(&data["per_machine"])?;
    let alternate = vast_machines(&data["machine_earnings"])?;
    let machines = if data["per_machine"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty())
    {
        primary
    } else {
        alternate
    };
    vast_number(&current["credit"])?;
    let window = vast_number(&summary["total_gpu"])?
        + vast_number(&summary["total_stor"])?
        + vast_number(&summary["total_bwu"])?
        + vast_number(&summary["total_bwd"])?;
    let amounts = [
        machines,
        vast_number(&current["total"])?,
        vast_number(&current["balance"])?,
        window,
        vast_number(&data["total"])?,
    ];
    Some(
        amounts
            .into_iter()
            .find(|amount| *amount != 0.0)
            .unwrap_or(0.0),
    )
}
