//! Local scoring rules from internal/ipquality/ipquality.go:291-462.
use crate::lanfence::public_ip;
use regex::Regex;
use serde::Serialize;
use std::{collections::BTreeMap, sync::LazyLock};

pub fn mode(raw: &str) -> &'static str {
    if raw.trim().eq_ignore_ascii_case("off") {
        "off"
    } else {
        "local"
    }
}

pub fn clean_mode(raw: &str) -> Result<&'static str, &'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "local" => Ok(mode(raw)),
        _ => Err("IP checks must be off or local"),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Asn {
    pub number: i64,
    pub name: String,
    pub country: String,
}

#[derive(Default)]
pub struct Local {
    pub asn: Option<Asn>,
    /// Absent on read failure or when the list hasn't been downloaded.
    pub lists: BTreeMap<&'static str, bool>,
}

#[derive(Debug, Default, Serialize)]
pub struct Flags {
    pub hosting: Option<bool>,
    pub vpn: Option<bool>,
    pub proxy: Option<bool>,
    pub tor: Option<bool>,
    pub abuse: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Score {
    pub ip: String,
    pub verdict: &'static str,
    pub score: Option<i32>,
    pub ip_type: &'static str,
    pub flags: Flags,
    pub asn: Option<Asn>,
    pub reasons: Vec<&'static str>,
    pub mode: &'static str,
    pub state: &'static str,
}

impl Score {
    pub fn scored(&self) -> bool {
        self.state == "local_only" && !matches!(self.verdict, "unknown" | "")
    }
}

fn hosting_guess(name: &str) -> bool {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u:\b)(HOSTING|HOSTER|CLOUD|DATA ?CENT(?:ER|RE)|SERVERS?|VPS|COLO(?:CATION)?|DEDICATED|COMPUTE)(?-u:\b)").unwrap()
    });
    WORDS.is_match(&name.to_uppercase().replace(['-', '_'], " "))
}

pub fn score(ip: &str, local: Local, hint: &str, setting: &str) -> Score {
    let mut out = Score {
        ip: public_ip(ip),
        verdict: "unknown",
        score: None,
        ip_type: "unknown",
        flags: Flags::default(),
        asn: None,
        reasons: vec![],
        mode: mode(setting),
        state: "off",
    };
    if out.mode == "off" {
        return out;
    }
    if out.ip.is_empty() {
        out.state = "not_public";
        return out;
    }
    out.state = "local_only";
    out.asn = local.asn;
    // Option<bool> ordering gives true over false over missing.
    let get = |id: &str| local.lists.get(id).copied();
    let tor = get("tor");
    let vpn = get("vpn").max(get("vpn_asn"));
    let dc = get("dc").max(get("dc_asn"));
    let drop = get("drop").max(get("drop_asn"));
    let ipsum = get("ipsum");
    let anonymous = tor.max(vpn) == Some(true);
    out.flags = Flags {
        hosting: dc,
        vpn,
        proxy: None,
        tor,
        abuse: drop.max(ipsum),
    };
    let mut raw = 100;
    let reasons = &mut out.reasons;
    if tor == Some(true) {
        reasons.push("tor_exit");
        raw -= 80
    }
    if vpn == Some(true) {
        reasons.push("vpn");
        raw -= 50
    }
    if dc == Some(true) {
        out.ip_type = "hosting";
        reasons.push("hosting_list");
        raw -= 60;
    } else if hint == "hosting" {
        out.ip_type = "hosting";
        out.flags.hosting = Some(true);
        reasons.push("worker_says_hosting");
        raw -= 60;
    } else if let Some(asn) = &out.asn {
        if hint == "residential" && !anonymous {
            out.ip_type = "residential";
            reasons.push("worker_says_residential");
        } else if hosting_guess(&asn.name) {
            out.ip_type = "hosting";
            out.flags.hosting = None;
            reasons.push("hosting_guess");
            raw -= 35;
        } else if !anonymous {
            out.ip_type = "residential";
            reasons.push("residential_asn");
            raw -= 20;
        }
    }
    if tor == Some(true) && out.ip_type == "unknown" {
        out.ip_type = "hosting"
    }
    if drop == Some(true) {
        reasons.push("drop_listed");
        raw -= 60;
    }
    if ipsum == Some(true) {
        reasons.push("ipsum_listed");
        raw -= 40;
    }
    let (verdict, points) = if reasons.is_empty() {
        reasons.push("no_data");
        return out;
    } else if anonymous || out.flags.abuse == Some(true) || out.flags.hosting == Some(true) {
        (
            "poor",
            (39.0 * ((raw + 100) as f64 / 200.0).clamp(0., 1.)).round_ties_even() as i32,
        )
    } else if reasons.as_slice() == ["worker_says_residential"] {
        ("good", raw.clamp(70, 100))
    } else {
        (
            "fair",
            40 + (29.0 * (raw as f64 / 100.0).clamp(0., 1.)).round_ties_even() as i32,
        )
    };
    out.verdict = verdict;
    out.score = Some(points);
    out
}
