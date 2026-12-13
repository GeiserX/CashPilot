//! Offline batches of provider responses. The host supplies the clock and stream identities.

use cashpilot_collectors::{Input, parse};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub use cashpilot_collectors::{Context, ErrorKind, Output, Response, State};
pub use cashpilot_earnings::Stream;

/// One provider run. The stream's platform selects the collector.
/// Every job owns its response sequence, including retries and optional probes.
pub struct Job {
    pub stream: Stream,
    pub arguments: Value,
    pub context: Context,
    pub responses: Vec<Response>,
}

/// Failures outside the provider's own result taxonomy.
#[derive(Debug, PartialEq, Eq)]
pub enum Rejection {
    /// Only the first occurrence of a stream runs within a batch.
    DuplicateStream,
    /// Dispatch, arguments or request sequence rejected by the collector.
    Collector(String),
}

#[derive(Debug, PartialEq)]
pub struct Attempt {
    pub stream: Stream,
    /// A valid sequence may still yield [State::Unknown] or [State::Error].
    pub result: Result<Output, Rejection>,
}

impl Attempt {
    fn reading(&self) -> Option<&Output> {
        self.result
            .as_ref()
            .ok()
            .filter(|o| o.state == State::Reading)
    }
}

#[derive(Debug, PartialEq)]
pub struct Batch {
    /// Unix seconds shared by the parsers and this batch's readings.
    pub observed_at: i64,
    /// Number of distinct configured streams, including failures.
    pub configured: usize,
    /// One result per input position in submission order.
    pub attempts: Vec<Attempt>,
}

impl Batch {
    /// Only successful observations from this run, including zero and warnings.
    /// Node details already contribute to the provider balance.
    pub fn readings(&self) -> impl Iterator<Item = (&Stream, &Output)> {
        self.attempts
            .iter()
            .filter_map(|attempt| attempt.reading().map(|output| (&attempt.stream, output)))
    }
}

#[derive(Debug, PartialEq)]
pub struct Observation {
    pub observed_at: i64,
    pub output: Output,
}

/// Keep one runtime per independent collection scope.
#[derive(Default)]
pub struct Runtime {
    latest: BTreeMap<Stream, Observation>,
}

impl Runtime {
    /// Latest successful sample for exactly this platform, source and account.
    /// Its timestamp and metadata remain historical after a failed attempt.
    pub fn last_good(&self, stream: &Stream) -> Option<&Observation> {
        self.latest.get(stream)
    }

    /// Run each distinct stream once, continuing after individual failures.
    /// A historical replay cannot displace a newer successful observation.
    pub fn run_batch(&mut self, observed_at: i64, jobs: impl IntoIterator<Item = Job>) -> Batch {
        let mut seen = BTreeSet::new();
        let mut attempts = Vec::new();
        for Job {
            stream,
            arguments,
            context,
            responses,
        } in jobs
        {
            let result = if seen.insert(stream.clone()) {
                let input = Input::new(arguments, Some(observed_at), context, responses);
                parse(stream.platform(), input).map_err(Rejection::Collector)
            } else {
                Err(Rejection::DuplicateStream)
            };
            let attempt = Attempt { stream, result };
            if let Some(output) = attempt.reading()
                && self
                    .last_good(&attempt.stream)
                    .is_none_or(|old| old.observed_at <= observed_at)
            {
                self.latest.insert(
                    attempt.stream.clone(),
                    Observation {
                        observed_at,
                        output: output.clone(),
                    },
                );
            }
            attempts.push(attempt);
        }
        Batch {
            observed_at,
            configured: seen.len(),
            attempts,
        }
    }
}
