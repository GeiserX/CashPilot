use super::{Value, json, money, number, text};
use chrono::{Datelike, Days, NaiveDate};
use std::collections::BTreeSet;

pub(super) struct Heat {
    pub settings: Value,
    pub parsed: Value,
    share: f64,
}

impl Heat {
    pub fn read(cfg: &Value, prefix: &str, rate: Option<f64>, today: NaiveDate) -> Self {
        let mut settings = json!({});
        for key in ["heat", "heat_cop", "heat_price", "heat_months"] {
            let v = &cfg[format!("{prefix}_{key}")];
            settings[key] = if v.is_number() {
                json!(v.to_string())
            } else {
                json!(text(v).trim())
            };
        }
        let source = text(&settings["heat"]).to_lowercase();
        settings["heat"] = json!(source);
        let mut result = Self {
            settings,
            parsed: Value::Null,
            share: 0.0,
        };
        let months: Option<BTreeSet<u32>> = text(&result.settings["heat_months"])
            .split(',')
            .map(|s| {
                let s = s.trim();
                if !s.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                s.parse().ok().filter(|n| (1..=12).contains(n))
            })
            .collect();
        let Some(months) = months else { return result };
        result.settings["heat_months"] = json!(
            months
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut parsed = json!({"source":source,"months":months});
        match source.as_str() {
            "resistive" => {}
            "heat_pump" => {
                let Some(cop) =
                    number(&result.settings["heat_cop"]).filter(|n| (1.0..=10.0).contains(n))
                else {
                    return result;
                };
                parsed["cop"] = json!(cop);
            }
            "fuel" => {
                let Some(price) = number(&result.settings["heat_price"])
                    .filter(|n| *n > 0.0)
                    .zip(rate)
                    .map(|(price, fx)| price * fx)
                    .filter(|p| p.is_finite() && *p > 0.0)
                else {
                    return result;
                };
                parsed["price"] = json!(price);
            }
            _ => return result,
        }
        result.parsed = parsed;
        result.share = (0..30)
            .filter_map(|n| today.checked_sub_days(Days::new(n)))
            .filter(|d| months.contains(&d.month()))
            .count() as f64
            / 30.0;
        result
    }

    pub fn credit(&self, kwh: f64, price: f64) -> f64 {
        let value = match text(&self.parsed["source"]) {
            "resistive" => price,
            "heat_pump" => price / self.parsed["cop"].as_f64().unwrap_or(1.0),
            "fuel" => self.parsed["price"].as_f64().unwrap_or_default().min(price),
            _ => 0.0,
        };
        (kwh * self.share * value).min(kwh * price)
    }

    pub fn break_even(&self, row: &mut Value, base: f64) {
        if self.parsed.is_null() {
            return;
        }
        let price = match text(&self.parsed["source"]) {
            "heat_pump" => self.parsed["cop"]
                .as_f64()
                .filter(|&n| n > 1.0)
                .map(|cop| base / (1.0 - 1.0 / cop)),
            "fuel" => self.parsed["price"].as_f64().map(|p| base + p),
            _ => None,
        };
        row["heat_covers_all_in_season"] = json!(price.is_none());
        row["break_even_price_per_kwh_heating"] = json!(price.map(money));
    }
}
