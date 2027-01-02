use crate::validate::{date, flags, only, text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::Path,
};

#[derive(Deserialize)]
pub(crate) struct Rules {
    criteria: Vec<Criterion>,
    points: HashMap<String, u32>,
    bands: Vec<Band>,
    caps: Vec<Cap>,
    kinds: HashMap<String, String>,
}

#[derive(Deserialize)]
struct Criterion {
    key: String,
    title: String,
}

#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialOrd, Ord, PartialEq, Eq)]
enum Grade {
    A,
    B,
    C,
    D,
    F,
}

#[derive(Deserialize)]
struct Band {
    grade: Grade,
    min_percent: f64,
}

#[derive(Deserialize, Serialize)]
struct Cap {
    key: Condition,
    max_grade: Grade,
    reason: String,
    #[serde(skip_serializing)]
    min_unknown: Option<usize>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Condition {
    ContainerProhibited,
    PoorPayoutOrSafety,
    ThinEvidence,
}

pub(crate) fn unrated() -> Value {
    json!({"rated": false, "grade": null, "summary": "Not rated yet"})
}

impl Rules {
    pub fn load(root: &Path) -> io::Result<Self> {
        let path = root.join("_ratings.yml");
        if !fs::metadata(&path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a regular _ratings.yml file",
            ));
        }
        Self::from_bytes(&fs::read(path)?)
    }

    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let rules: Self = serde_norway::from_slice(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid _ratings.yml"))?;
        let mut keys = HashSet::new();
        if rules
            .criteria
            .iter()
            .any(|criterion| !keys.insert(&criterion.key))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "duplicate rating criterion",
            ));
        }
        if rules.criteria.is_empty()
            || rules
                .caps
                .iter()
                .any(|c| matches!(c.key, Condition::ThinEvidence) && c.min_unknown.is_none())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incomplete _ratings.yml",
            ));
        }
        Ok(rules)
    }

    pub fn valid(&self, service: &Value) -> bool {
        let rating = &service["rating"];
        let verdicts = &rating["verdicts"];
        let notes = &rating["notes"];
        let req = &service["requirements"];
        if !only(
            rating,
            &["reviewed_on", "verdicts", "notes", "cons", "pros"],
        ) || !date(&rating["reviewed_on"])
            || verdicts
                .as_object()
                .is_none_or(|v| v.len() != self.criteria.len())
            || (!req.is_null() && !req.is_object())
            || !flags(req, &["container_prohibited"])
            || (req["container_prohibited"] == true && verdicts["terms_fit"] != "poor")
        {
            return false;
        }
        if !notes.is_null()
            && !notes.as_object().is_some_and(|map| {
                map.iter()
                    .all(|(k, v)| verdicts.get(k).is_some() && text(v))
            })
        {
            return false;
        }

        for section in ["cons", "pros"] {
            if rating[section].is_null() {
                continue;
            }
            let Some(items) = rating[section].as_array() else {
                return false;
            };
            for item in items {
                if !text(&item["text"])
                    || !item["criterion"]
                        .as_str()
                        .is_some_and(|key| verdicts.get(key).is_some())
                    || !item["kind"]
                        .as_str()
                        .is_some_and(|k| self.kinds.contains_key(k))
                    || !date(&item["checked_on"])
                    || item.get("source").is_some_and(|v| {
                        !v.as_str()
                            .is_some_and(|s| s.starts_with("https://") && !s.trim().contains(' '))
                    })
                {
                    return false;
                }
            }
        }
        self.criteria.iter().all(|c| {
            let section = match verdicts[&c.key].as_str() {
                Some("unknown") => return notes.get(&c.key).is_some(),
                Some("good") => "pros",
                Some("fair" | "poor") => "cons",
                _ => return false,
            };
            rating[section]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v["criterion"] == c.key))
        })
    }

    pub fn grade(&self, service: &Value) -> Value {
        let rating = &service["rating"];
        let raw = &rating["verdicts"];
        let mut score = 0u64;
        let mut unknowns = 0;
        let verdicts: Vec<_> = self
            .criteria
            .iter()
            .map(|c| {
                let verdict = raw[&c.key].as_str().unwrap_or("unknown");
                score += u64::from(*self.points.get(verdict).unwrap_or(&0));
                unknowns += usize::from(verdict == "unknown");
                json!({"key": c.key, "title": c.title, "verdict": verdict})
            })
            .collect();
        let maximum = u64::from(*self.points.values().max().unwrap_or(&0)) * verdicts.len() as u64;
        let exact = if maximum == 0 {
            0.0
        } else {
            100.0 * score as f64 / maximum as f64
        };
        let band = self
            .bands
            .iter()
            .find(|b| exact >= b.min_percent)
            .map_or(Grade::F, |b| b.grade);
        let mut grade = band;
        let mut applied = Vec::new();
        // Only the first thin-evidence threshold controls the summary.
        // Each ceiling still applies independently to the original band.
        let thin = self
            .caps
            .iter()
            .find(|cap| matches!(cap.key, Condition::ThinEvidence))
            .is_some_and(|cap| unknowns >= cap.min_unknown.unwrap());
        for cap in &self.caps {
            let holds = match cap.key {
                Condition::ContainerProhibited => {
                    service["requirements"]["container_prohibited"] == true
                }
                Condition::PoorPayoutOrSafety => {
                    raw["payout_record"] == "poor" || raw["account_safety"] == "poor"
                }
                Condition::ThinEvidence => unknowns >= cap.min_unknown.unwrap(),
            };
            if holds && cap.max_grade > band {
                grade = grade.max(cap.max_grade);
                applied.push(cap);
            }
        }
        let cons = rating["cons"].as_array().map_or(&[][..], Vec::as_slice);
        let pros = rating["pros"].as_array().map_or(&[][..], Vec::as_slice);
        let mut summary = format!("{grade:?}, {score} of {maximum}");
        if thin {
            summary.push_str(&format!(
                ", thin evidence: {unknowns} of {} criteria unchecked",
                verdicts.len()
            ));
        }
        // Formatting rounds the original binary value to one decimal.
        // Multiplying by ten first can manufacture an exact half-way tie.
        let percent: f64 = format!("{exact:.1}").parse().expect("finite percentage");
        json!({
            "rated": true, "grade": grade, "band_grade": band, "score": score, "max": maximum,
            "percent": percent,
            "caps": applied, "unknown_count": unknowns, "thin_evidence": thin,
            "reviewed_on": rating["reviewed_on"], "verdicts": verdicts,
            "notes": rating["notes"].as_object().cloned().unwrap_or_default(),
            "cons": cons, "pros": pros, "top_cons": &cons[..cons.len().min(3)], "summary": summary
        })
    }
}
