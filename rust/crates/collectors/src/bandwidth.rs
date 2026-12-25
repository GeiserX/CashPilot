use crate::{ErrorKind, Input, Output, Response, number, status_error};
use serde_json::Value;
use std::borrow::Cow;

pub fn parse(slug: &str, input: &Input) -> Output {
    let (response, field) = match slug {
        "bytelixir" => return bytelixir(input),
        "packetstream" => return packetstream(input.get("/dashboard")),
        "earnfm" => (
            input.get("/v2/harvester/view_balance"),
            "/data/totalBalance",
        ),
        "iproyal" => (
            get_with_refresh(input, "/api/v1/users/me/balance-dashboard"),
            "/balance",
        ),
        "proxyrack" => (input.post("/api/balance"), "/data/balance"),
        "repocket" => (
            get_with_refresh(input, "/api/reports/current"),
            "/centsCredited",
        ),
        "traffmonetizer" => (input.get("/api/app_user/get_balance"), "/data/balance"),
        _ => return Output::unclassified("unknown bandwidth collector"),
    };

    if let Some(error) = http_error_for(slug, response) {
        return error;
    }
    let Some(body) = json_body(response) else {
        return Output::unclassified("invalid JSON response");
    };
    let (missing_msg, invalid_msg) = match slug {
        "earnfm" => (
            "totalBalance field missing — API shape may have changed",
            "totalBalance field invalid — API shape may have changed",
        ),
        "repocket" => (
            "centsCredited field missing — API shape may have changed",
            "centsCredited field invalid — API shape may have changed",
        ),
        _ => (
            "balance field missing — API shape may have changed",
            "balance field invalid — API shape may have changed",
        ),
    };
    let Some(raw) = body.pointer(field).filter(|v| !v.is_null()) else {
        return Output::with_error(ErrorKind::Shape, missing_msg);
    };
    let amount = match (slug, raw) {
        ("proxyrack", _) => proxyrack_amount(raw),
        ("repocket", _) => number(raw).map(|cents| cents / 100.0),
        _ => number(raw),
    };
    let Some(amount) = amount else {
        return Output::with_error(ErrorKind::Shape, invalid_msg);
    };
    let mut output = Output::reading(round_usd(amount));
    if slug == "proxyrack" {
        output.unlinked_devices = unlinked_devices(input);
    }
    output
}

/// The ProxyRack balance, a number or a text such as `"$1.50"`. The login check uses the
/// same rule as the reader.
pub fn proxyrack_amount(raw: &Value) -> Option<f64> {
    match raw {
        Value::String(s) => number(&Value::String(s.replace('$', ""))),
        _ => number(raw),
    }
}

fn get_with_refresh<'a>(input: &'a Input, path: &str) -> &'a Response {
    let response = input.get(path);
    if response.status == 401 {
        // Authentication itself is outside the replay. Retry the original request once.
        input.get(path)
    } else {
        response
    }
}

fn http_error_for(slug: &str, response: &Response) -> Option<Output> {
    if matches!(response.status, 401 | 403) {
        let msg = match slug {
            "earnfm" => Some("Auth token rejected — check Earn.fm email/password in Settings"),
            "proxyrack" => Some("Authentication failed — check API key"),
            "traffmonetizer" => Some(
                "Token rejected, so it has expired or was revoked — copy a fresh authToken from browser Local Storage",
            ),
            "bytelixir" if response.status == 401 => {
                Some("Session expired — refresh bytelixir_session cookie in Settings")
            }
            "packetstream" => Some("Authentication failed — check auth JWT cookie"),
            _ => None,
        };
        if let Some(message) = msg {
            return Some(Output::with_error(ErrorKind::Auth, message));
        }
    }
    // The web collectors' generic HTTP exception handler leaves 429 unclassified.
    if response.status == 429 {
        Some(Output::unclassified("HTTP 429"))
    } else {
        status_error(response.status)
    }
}

fn json_body(response: &Response) -> Option<Cow<'_, Value>> {
    match &response.text {
        Some(text) => serde_json::from_str(text).ok().map(Cow::Owned),
        None => Some(Cow::Borrowed(&response.json)),
    }
}

fn round_usd(amount: f64) -> f64 {
    // Round the original binary float to four decimal places as Python does.
    // Multiplying by 10,000 first can introduce a spurious halfway case.
    format!("{amount:.4}").parse().expect("formatted float")
}

fn unlinked_devices(input: &Input) -> Option<Vec<String>> {
    let ids = &input.context.device_ids;
    if ids.is_empty() {
        return None;
    }
    let mut missing = Vec::new();
    for id in ids {
        let response = input.post("/api/device/status");
        let body = json_body(response)?;
        if response.status == 200 && body["status"] == "success" {
            continue;
        }
        let detail = body.pointer("/details/device_id")?;
        if response.status != 400
            || !detail
                .to_string()
                .to_ascii_lowercase()
                .contains("device id is invalid")
        {
            // An incomplete check invalidates even the earlier device results.
            return None;
        }
        missing.push(id.clone());
    }
    Some(missing)
}

fn bytelixir(input: &Input) -> Output {
    let page = input.get("/");
    if page
        .final_path
        .as_deref()
        .is_some_and(|path| path.starts_with("/login"))
    {
        return Output::with_error(
            ErrorKind::Auth,
            "Session expired — refresh bytelixir_session cookie in Settings",
        );
    }
    if page.status == 200 {
        if let Some(total) = page.text.as_deref().and_then(split_span_balance) {
            return Output::reading(round_usd(total));
        }
    }

    let response = input.get("/api/v1/user");
    if let Some(error) = http_error_for("bytelixir", response) {
        return error;
    }
    let Some(body) = json_body(response) else {
        return Output::unclassified("invalid JSON response");
    };
    if !body.is_object() || body.get("data").is_some_and(|data| !data.is_object()) {
        return Output::unclassified("invalid ByteLixir user data");
    }
    let balance = match body.pointer("/data/balance") {
        None => 0.0,
        Some(raw) => match number(raw) {
            Some(value) => round_usd(value),
            None => return Output::unclassified("invalid ByteLixir balance"),
        },
    };

    // The API gives only the withdrawable amount. A lower starting point would
    // count the difference as new earnings on the next successful scrape.
    let fallback_unusable = |why: String| Output {
        error: format!(
            "Could not read the total from the ByteLixir dashboard page. {why}. \
             That is not your total, so CashPilotClub stored nothing and tries again on the next collection."
        ),
        ..Output::error(ErrorKind::Unread)
    };
    if balance <= 0.0 {
        return fallback_unusable(format!(
            "The API gave only the withdrawable balance, ${balance:.2}"
        ));
    }
    let Some(previous) = input.context.previous_balance else {
        return fallback_unusable(format!(
            "The API gave only the withdrawable balance, ${balance:.2}, \
             and there is no earlier balance to check it against"
        ));
    };
    if balance < previous {
        return fallback_unusable(format!(
            "The API gave only the withdrawable balance, ${balance:.2}, \
             below the last recorded balance of ${previous:.2}"
        ));
    }
    Output {
        warning: true,
        warning_message: Some(
            "Withdrawable balance only (HTML scrape failed, using API fallback)".to_owned(),
        ),
        ..Output::reading(balance)
    }
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn decimal(s: &str) -> bool {
    s.split_once('.')
        .is_some_and(|(whole, fraction)| digits(whole) && digits(fraction))
}

fn split_span_balance(html: &str) -> Option<f64> {
    let mut zero = None;
    for part in html.split("<span>$</span>").skip(1) {
        let Some((main, span)) = part.split_once("<span") else {
            continue;
        };
        let Some((extra, _)) = span
            .split_once('>')
            .and_then(|(_, tail)| tail.split_once("</span>"))
        else {
            continue;
        };
        if !decimal(main) || !(extra.is_empty() || digits(extra)) {
            continue;
        }
        if let Ok(value) = format!("{main}{extra}").parse::<f64>() {
            if value > 0.0 {
                return Some(value);
            }
            zero = Some(value);
        }
    }
    zero
}

fn packetstream(response: &Response) -> Output {
    if response
        .final_path
        .as_deref()
        .is_some_and(|path| path.contains("/login"))
    {
        return Output::with_error(
            ErrorKind::Auth,
            "Authentication failed — check auth JWT cookie",
        );
    }
    if let Some(error) = http_error_for("packetstream", response) {
        return error;
    }
    let html = response.text.as_deref().unwrap_or_default();
    if let Some(raw) = metric_amount(html).or_else(|| heading_amount(html)) {
        return match raw.replace(',', "").parse::<f64>() {
            Ok(value) => Output::reading(round_usd(value)),
            Err(_) => Output::unclassified("invalid PacketStream card amount"),
        };
    }
    match legacy_balance(html) {
        Some(value) => Output::reading(round_usd(value)),
        None => Output::with_error(
            ErrorKind::Shape,
            "Could not parse balance from dashboard — page structure may have changed",
        ),
    }
}

fn metric_amount(html: &str) -> Option<&str> {
    const MARKER: &str = "metric-card-balance";
    for (offset, _) in html.match_indices(MARKER) {
        let tail = &html[offset + MARKER.len()..];
        // Bound the distance to the dollar sign, not the length of the amount.
        for (index, ch) in tail.char_indices().take(401) {
            if ch != '$' {
                continue;
            }
            let amount = tail[index + 1..].trim_start();
            let whole = amount
                .bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b',')
                .count();
            if whole == 0 {
                continue;
            }
            if let Some(fraction) = amount[whole..].strip_prefix('.') {
                let count = fraction.bytes().take_while(u8::is_ascii_digit).count();
                if count > 0 {
                    return Some(&amount[..whole + 1 + count]);
                }
            }
            return Some(&amount[..whole]);
        }
    }
    None
}

fn heading_amount(html: &str) -> Option<&str> {
    let (_, content) = html.split_once("<h3>Balance</h3>")?;
    content.split("<h2").skip(1).find_map(|tag| {
        let (_, text) = tag.split_once('>')?;
        let (amount, _) = text.split_once("</h2>")?;
        let amount = amount.strip_prefix('$').unwrap_or(amount);
        (!amount.is_empty() && amount.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            .then_some(amount)
    })
}

fn skip_js_comments(mut script: &str) -> Option<&str> {
    loop {
        script = script.trim_start();
        if let Some(rest) = script.strip_prefix("//") {
            script = rest
                .split_once(['\r', '\n', '\u{2028}', '\u{2029}'])
                .map_or("", |(_, tail)| tail);
        } else if let Some(rest) = script.strip_prefix("/*") {
            script = rest.split_once("*/")?.1;
        } else {
            return Some(script);
        }
    }
}

fn assigned_balance(script: &str) -> Option<f64> {
    let object = skip_js_comments(script)?
        .strip_prefix("window.userData")?
        .trim_start()
        .strip_prefix('=')?
        .trim_start();
    if !object.starts_with('{') {
        return None;
    }
    let mut stream = serde_json::Deserializer::from_str(object).into_iter::<Value>();
    let user = stream.next()?.ok()?;
    let rest = skip_js_comments(&object[stream.byte_offset()..])?;
    // Reject expressions where a following operator could change the value.
    if !rest.is_empty() && !rest.starts_with(';') {
        return None;
    }
    let raw = user.get("balance")?;
    if raw.as_str().is_some_and(|s| !digits(s) && !decimal(s)) {
        return None;
    }
    number(raw).filter(|n| *n >= 0.0)
}

// HTMLParser decodes attributes once. Only slash, whitespace, and numeric
// references can produce characters in the supported script MIME types.
fn script_kind(mut raw: &str) -> String {
    let mut decoded = String::with_capacity(raw.len());
    while let Some((prefix, rest)) = raw.split_once('&') {
        decoded.push_str(prefix);
        raw = rest;
        if let Some(number) = rest.strip_prefix('#') {
            let (digits, radix) = match number.strip_prefix(['x', 'X']) {
                Some(hex) => (hex, 16),
                None => (number, 10),
            };
            let end = digits
                .find(|c: char| !c.is_digit(radix))
                .unwrap_or(digits.len());
            if let Some(c) = u32::from_str_radix(&digits[..end], radix)
                .ok()
                .and_then(char::from_u32)
            {
                decoded.push(c);
                let tail = &digits[end..];
                raw = tail.strip_prefix(';').unwrap_or(tail);
                continue;
            }
        }
        if let Some(tail) = rest.strip_prefix("sol;") {
            decoded.push('/');
            raw = tail;
        } else if let Some(tail) = rest
            .strip_prefix("Tab;")
            .or_else(|| rest.strip_prefix("NewLine;"))
            .or_else(|| rest.strip_prefix("nbsp;"))
        {
            decoded.push(' ');
            raw = tail;
        } else {
            decoded.push('&');
        }
    }
    decoded.push_str(raw);
    decoded.trim().to_ascii_lowercase()
}

// Consume an entire opening tag, including quoted attributes that may contain
// markup. Only the attributes affecting whether a script runs are relevant.
fn opening_tag(tag: &str) -> Option<(&str, bool, &str)> {
    let boundary = |c: char| c.is_whitespace() || matches!(c, '>' | '/');
    let end = tag.find(boundary)?;
    let name = &tag[..end];
    let mut attrs = &tag[end..];
    let mut script_type: Option<String> = None;
    let mut external = false;
    let mut nomodule = false;
    loop {
        if let Some(rest) = attrs.trim_start().strip_prefix("/>") {
            return Some(("", false, rest));
        }
        attrs = attrs.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if let Some(rest) = attrs.strip_prefix('>') {
            let kind = script_type.unwrap_or_default();
            let inline = !external
                && (kind == "module"
                    || (!nomodule
                        && matches!(
                            kind.as_str(),
                            "" | "application/javascript"
                                | "text/javascript"
                                | "application/ecmascript"
                                | "text/ecmascript"
                        )));
            return Some((name, inline, rest));
        }
        let end = attrs.find(|c| boundary(c) || c == '=')?;
        let key = &attrs[..end];
        attrs = attrs[end..].trim_start();
        let mut value = "";
        if let Some(rest) = attrs.strip_prefix('=') {
            attrs = rest.trim_start();
            match attrs.chars().next()? {
                quote @ ('"' | '\'') => (value, attrs) = attrs[1..].split_once(quote)?,
                _ => {
                    (value, attrs) =
                        attrs.split_at(attrs.find(|c: char| c.is_whitespace() || c == '>')?)
                }
            }
        }
        if key.eq_ignore_ascii_case("src") {
            external = true;
        } else if key.eq_ignore_ascii_case("nomodule") {
            nomodule = true;
        } else if key.eq_ignore_ascii_case("type") && script_type.is_none() {
            script_type = Some(script_kind(value));
        }
    }
}

fn raw_element<'a>(html: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    for (pos, _) in html.match_indices("</") {
        let closing = html[pos + 2..].trim_start();
        if !closing
            .get(..name.len())
            .is_some_and(|tag| tag.eq_ignore_ascii_case(name))
        {
            continue;
        }
        if let Some(rest) = closing[name.len()..].trim_start().strip_prefix('>') {
            return Some((&html[..pos], rest));
        }
    }
    None
}

fn legacy_balance(mut html: &str) -> Option<f64> {
    if html.trim_start().starts_with("window.userData") {
        return assigned_balance(html);
    }
    let mut templates = 0_usize;
    while let Some((_, tag)) = html.split_once('<') {
        if let Some(comment) = tag.strip_prefix("!--") {
            html = comment.split_once("-->")?.1;
            continue;
        }
        if let Some(end_tag) = tag.strip_prefix('/') {
            let (name, rest) = end_tag.split_once('>')?;
            if name.trim().eq_ignore_ascii_case("template") {
                templates = templates.saturating_sub(1);
            }
            html = rest;
            continue;
        }
        if !tag.starts_with(['!', '?'])
            && !tag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        {
            html = tag;
            continue;
        }
        let (name, inline, rest) = opening_tag(tag)?;
        html = rest;
        match name.to_ascii_lowercase().as_str() {
            "template" => templates += 1,
            "plaintext" => return None,
            "script" | "style" | "iframe" | "noembed" | "noframes" | "noscript" | "textarea"
            | "title" | "xmp" => {
                let (data, rest) = raw_element(html, name)?;
                html = rest;
                if templates != 0 || !name.eq_ignore_ascii_case("script") || !inline {
                    continue;
                }
                if let Some(value) = assigned_balance(data) {
                    return Some(value);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_nonzero_split_amount_keeps_precision_until_rounding() {
        let html = concat!(
            "<span>$</span>0.00<span></span>",
            "<span>$</span>1.03<span class='small'>125</span>",
            "<span>$</span>3.00<span></span>"
        );
        let balance = split_span_balance(html).unwrap();
        assert_eq!(balance, 1.03125);
        assert_eq!(round_usd(balance), 1.0312);
        assert_eq!(round_usd(1.09375), 1.0938);
    }

    #[test]
    fn decode_script_type_once() {
        for kind in [
            "text&#47;javascript",
            "TE&#x58;T&sol;JavaScript",
            "&Tab;text&#x2f;javascript&#32;",
        ] {
            assert_eq!(script_kind(kind), "text/javascript");
        }
        for kind in [
            "text&amp;#47;javascript",
            "text&#;javascript",
            "text&unknown;javascript",
        ] {
            assert_ne!(script_kind(kind), "text/javascript");
        }
    }

    #[test]
    fn only_inline_account_scripts_supply_legacy_balance() {
        let html = r#"
            <!-- <script>window.userData={"balance":11}</script> -->
            <textarea><script>window.userData={"balance":12}</script></textarea>
            <script src="/a.js">window.userData={"balance":13}</script>
            <script type="text/plain">window.userData={"balance":14}</script>
            <script nomodule>window.userData={"balance":15}</script>
            <script>window.userData={"balance":16} /* continued */ .balance;</script>
            <script type=module nomodule>
                // Account data
                window.userData = {"balance":"0.25"} /* USD */; render();
            </script>
        "#;
        assert_eq!(legacy_balance(html), Some(0.25));
    }

    #[test]
    fn rejects_invalid_legacy_amounts_and_expressions() {
        for script in [
            r#"window.userData={"balance":true}"#,
            r#"window.userData={"balance":"1e3"}"#,
            r#"window.userData={"balance":-2}"#,
            r#"window.userData={"balance":55} && other"#,
            r#"window.userData={"balance":2"#,
        ] {
            assert_eq!(legacy_balance(script), None, "{script}");
        }
    }
}
