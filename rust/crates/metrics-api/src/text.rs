use crate::families::FAMILIES;
use indexmap::IndexMap;
use std::{collections::HashMap, fmt::Write};

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Counter,
    Gauge,
    Histogram(&'static [f64]),
}

#[derive(Clone, Default)]
pub(crate) struct Registry(HashMap<&'static str, IndexMap<Vec<String>, Series>>);

#[derive(Clone, Default)]
pub(crate) struct Series {
    pub value: f64,
    buckets: Vec<u64>,
    /// When a live recorder first made this child (prometheus_client `_created`).
    pub created: Option<f64>,
}

impl Series {
    pub fn observe(&mut self, bounds: &[f64], value: f64) {
        self.value += value;
        self.buckets.resize(bounds.len() + 1, 0);
        // Each observation contributes to all upper bounds at or above it.
        let first = bounds.partition_point(|bound| *bound < value);
        for count in &mut self.buckets[first..] {
            *count += 1;
        }
    }
}

impl Registry {
    pub fn series(&mut self, name: &'static str, labels: &[&str]) -> &mut Series {
        let key = labels.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        self.0.entry(name).or_default().entry(key).or_default()
    }

    pub fn render(mut self, created: f64) -> String {
        let mut out = String::new();
        for &(name, help, kind, keys) in FAMILIES {
            let family = format!("cashpilot_{name}");
            let ty = match kind {
                Kind::Gauge => "gauge",
                Kind::Counter => "counter",
                Kind::Histogram(_) => "histogram",
            };
            metadata(&mut out, &family, help, ty);
            // The Python registry instantiates unlabelled children at registration.
            if keys.is_empty() {
                self.series(name, &[]);
            }
            let Some(rows) = self.0.get(name) else {
                continue;
            };
            for (values, series) in rows {
                let labels = labels(keys, values, None);
                if let Kind::Histogram(bounds) = kind {
                    for (index, bound) in bounds.iter().copied().chain([f64::INFINITY]).enumerate()
                    {
                        let count = series.buckets.get(index).copied().unwrap_or(0);
                        let bucket = self::labels(keys, values, Some(&number(bound)));
                        writeln!(out, "{family}_bucket{bucket} {count}.0").unwrap();
                    }
                    let count = series.buckets.last().copied().unwrap_or(0);
                    writeln!(out, "{family}_count{labels} {count}.0").unwrap();
                    writeln!(out, "{family}_sum{labels} {}", number(series.value)).unwrap();
                } else {
                    writeln!(out, "{family}{labels} {}", number(series.value)).unwrap();
                }
            }
            if !matches!(kind, Kind::Gauge) {
                let created_name = format!("{}_created", family.trim_end_matches("_total"));
                metadata(&mut out, &created_name, help, "gauge");
                for (values, series) in rows {
                    writeln!(
                        out,
                        "{created_name}{} {}",
                        labels(keys, values, None),
                        number(series.created.unwrap_or(created))
                    )
                    .unwrap();
                }
            }
        }
        out
    }
}

fn metadata(out: &mut String, family: &str, help: &str, kind: &str) {
    writeln!(out, "# HELP {family} {help}\n# TYPE {family} {kind}").unwrap();
}

fn labels<'a>(keys: &'a [&str], values: &'a [String], le: Option<&'a str>) -> String {
    let mut pairs: Vec<_> = keys
        .iter()
        .copied()
        .zip(values.iter().map(String::as_str))
        .collect();
    if let Some(bound) = le {
        pairs.push(("le", bound));
    }
    if pairs.is_empty() {
        return String::new();
    }
    pairs.sort_unstable_by_key(|&(key, _)| key);
    let mut out = String::from("{");
    for (index, (key, value)) in pairs.into_iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let escaped = value
            .replace('\\', "\\\\")
            .replace('\n', "\\n")
            .replace('"', "\\\"");
        write!(out, "{key}=\"{escaped}\"").unwrap();
    }
    out.push('}');
    out
}

fn number(value: f64) -> String {
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Inf"
        } else {
            "+Inf"
        }
        .into();
    }
    if value >= 1e6 || value <= -1e16 || (value != 0.0 && value.abs() < 1e-4) {
        let scientific = format!("{value:e}");
        let (base, exponent) = scientific.split_once('e').unwrap();
        return format!("{base}e{:+03}", exponent.parse::<i32>().unwrap());
    }
    format!("{value:?}")
}
