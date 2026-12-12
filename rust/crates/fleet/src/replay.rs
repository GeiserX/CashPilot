use cashpilot_fleet::{
    Rejection,
    desktop::{self, Commands, Container, DailyBalance, FleetExits},
    history::{Catalog, Handover, History, IMPORT_LIMIT, Import},
    worker::{
        Account, Activity, ActivitySetting, CopyState, Heartbeat, Registry, Removal, WorkerInfo,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub(super) struct Traces {
    heartbeat: Heartbeats,
    status: Samples,
    copy_retry: CopyTrace,
    copy_refused: CopyTrace,
    activity: Events<ActivityEvent>,
    desktop_commands: CommandTrace,
    desktop_send: DesktopSend,
    desktop_reply: DesktopReplies,
    import: Imports,
    import_limit: Limits,
    handover: HandoverTrace,
    legacy_handover: HandoverTrace,
}

fn decode<'a, T: Deserialize<'a>>(value: &'a Value) -> Result<T, Rejection> {
    if !value.is_object() {
        return Err(Rejection::InvalidBody);
    }
    T::deserialize(value).map_err(|_| Rejection::InvalidBody)
}

#[derive(Deserialize)]
struct Heartbeats {
    ui_version: String,
    first_worker_id: u64,
    #[serde(flatten)]
    account: Account,
    requests: Vec<Value>,
}

fn heartbeats(trace: Heartbeats) -> Vec<Value> {
    let mut registry = Registry::new(trace.first_worker_id);
    trace
        .requests
        .iter()
        .map(|request| {
            match decode::<Heartbeat>(request)
                .and_then(|report| registry.receive(&report, &trace.ui_version, &trace.account))
            {
                Ok(report) => json!({"http": 200, "client_id": report.client_id,
                "complete": report.complete, "reference_version": report.reference_version,
                "version_skew": report.version_skew, "body": report.body}),
                Err(error) => json!({"http": error.http()}),
            }
        })
        .collect()
}

#[derive(Deserialize)]
struct Samples {
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct Sample {
    #[serde(flatten)]
    worker: WorkerInfo,
    inventory: Option<Vec<String>>,
}

fn statuses(trace: Samples) -> Vec<Value> {
    trace
        .samples
        .into_iter()
        .map(|sample| {
            let status = sample.worker.status(sample.inventory.as_deref());
            json!({"http": 200, "body": status})
        })
        .collect()
}

#[derive(Deserialize)]
struct CopyTrace {
    worker_id: u64,
    events: Vec<CopyEvent>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CopyEvent {
    Initial { initial: u16 },
    Heartbeat { heartbeat: u64 },
    Reply { reply: u16 },
}

fn removals(trace: CopyTrace) -> Result<Vec<Value>, &'static str> {
    let mut copy = Removal::new(trace.worker_id);
    let mut observations = Vec::new();
    for event in trace.events {
        let mut observation = match event {
            CopyEvent::Initial { initial } => {
                copy.begin()?;
                copy.finish(initial)?;
                match copy.state() {
                    CopyState::Pending => json!({"http": 202, "status": "removing"}),
                    CopyState::Gone => json!({"http": initial, "status": "removed"}),
                    _ => json!({"http": initial}),
                }
            }
            CopyEvent::Heartbeat { heartbeat } => {
                copy.heartbeat(heartbeat);
                json!({})
            }
            CopyEvent::Reply { reply } => {
                copy.finish(reply)?;
                json!({})
            }
        };
        observation["calls"] = json!(copy.calls());
        observation["copy"] = json!(copy.state());
        observations.push(observation);
    }
    Ok(observations)
}

#[derive(Deserialize)]
struct Events<T> {
    events: Vec<T>,
}

#[derive(Deserialize)]
struct ActivityEvent {
    new: Option<u64>,
    delivered: Option<u64>,
    #[serde(default)]
    transport_error: bool,
    #[serde(default)]
    reply: Value,
}

fn activity(trace: Events<ActivityEvent>) -> Vec<Value> {
    let mut activity = Activity::default();
    trace
        .events
        .into_iter()
        .map(|event| {
            if let Some(sequence) = event.new {
                activity.queue(sequence);
            }
            if !event.transport_error {
                let setting = event
                    .reply
                    .get("activity")
                    .and_then(|v| decode::<ActivitySetting>(v).ok());
                activity.acknowledge(event.delivered, setting);
            }
            json!(activity)
        })
        .collect()
}

#[derive(Deserialize)]
struct CommandTrace {
    command_url: String,
    replies: Vec<CommandReply>,
}

#[derive(Deserialize)]
struct CommandReply {
    status: u16,
    #[serde(default)]
    body: Value,
}

fn commands(trace: CommandTrace) -> Vec<Value> {
    let mut commands = Commands::default();
    trace
        .replies
        .into_iter()
        .map(|reply| {
            let url = commands.url(&trace.command_url);
            let again =
                commands.apply(reply.status, reply.body.get("features"), &trace.command_url);
            json!({"url": url, "again": again})
        })
        .collect()
}

#[derive(Deserialize)]
struct DesktopSend {
    host: String,
    version: String,
    live: Vec<Container>,
    balances: Vec<DailyBalance>,
}

fn send(trace: DesktopSend) -> Value {
    let heartbeat = desktop::first_report(&trace.host, &trace.version, trace.live);
    let readings: Vec<_> = trace
        .balances
        .iter()
        .filter_map(DailyBalance::reading)
        .collect();
    json!({"heartbeat": heartbeat, "import": {"client_id": heartbeat.client_id, "readings": readings}})
}

#[derive(Deserialize)]
struct DesktopReplies {
    bodies: Vec<Value>,
}

fn replies(trace: DesktopReplies) -> Vec<Value> {
    trace
        .bodies
        .iter()
        .map(|body| {
            let (sent, ips) = match desktop::parse_exits(body.get("fleet_exits")) {
                FleetExits::Missing => (false, None),
                FleetExits::Unavailable => (true, None),
                FleetExits::Listed(ips) => (true, Some(ips)),
            };
            let earnings = match desktop::parse_earnings(body.get("earnings")) {
                Ok(Some(value)) => json!({"total_usd": value.total_usd}),
                Ok(None) => Value::Null,
                Err(_) => json!("decode_error"),
            };
            json!({"exits": {"sent": sent, "ok": ips.is_some(), "ips": ips}, "earnings": earnings})
        })
        .collect()
}

#[derive(Deserialize)]
struct Imports {
    #[serde(flatten)]
    catalog: Catalog,
    requests: Vec<Value>,
}

fn imports(trace: &Imports) -> Value {
    let mut history = History::default();
    let mut responses = Vec::new();
    let mut snapshots = Vec::new();
    for raw in &trace.requests {
        let response =
            decode::<Import>(raw).and_then(|request| history.import(&trace.catalog, &request));
        responses.push(match response {
            Ok(receipt) => json!({"http": 200, "body": receipt}),
            Err(error) => json!({"http": error.http()}),
        });
        let rows: Vec<_> = history
            .days()
            .iter()
            .map(|((slug, source, date), balance)| {
                json!([
                    slug,
                    source,
                    date,
                    balance.amount,
                    balance.currency,
                    balance.fx_rate_usd
                ])
            })
            .collect();
        snapshots.push(rows);
    }
    let unmapped: Vec<_> = history.unmapped().iter().map(|row| &row.original).collect();
    json!({"responses": responses, "snapshots": snapshots, "unmapped": unmapped})
}

#[derive(Deserialize)]
struct Limits {
    client_id: String,
    repeat: Vec<usize>,
    reading: Value,
}

fn limits(trace: Limits, catalog: &Catalog) -> Vec<Value> {
    trace
        .repeat
        .into_iter()
        .map(|count| {
            let mut history = History::default();
            // One row above the bound suffices to exercise rejection without unbounded expansion.
            let request = Import {
                client_id: trace.client_id.clone(),
                readings: vec![trace.reading.clone(); count.min(IMPORT_LIMIT + 1)],
            };
            let response = history.import(catalog, &request);
            let unique = history.days().len();
            match response {
                Ok(receipt) => {
                    json!({"http": 200, "unique_days": unique, "imported": receipt.imported})
                }
                Err(error) => json!({"http": error.http(), "unique_days": unique}),
            }
        })
        .collect()
}

#[derive(Deserialize)]
struct HandoverTrace {
    rows: usize,
    attempts: Vec<Attempt>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Attempt {
    Responses(Vec<u16>),
    Reset(Reset),
}

#[derive(Deserialize)]
enum Reset {
    #[serde(rename = "restart")]
    Restart,
}

fn handovers(trace: HandoverTrace) -> Result<Vec<Value>, &'static str> {
    let mut handover = Handover::default();
    let mut observations = Vec::new();
    for attempt in trace.attempts {
        let Attempt::Responses(codes) = attempt else {
            handover.restart();
            continue;
        };
        let mut chunks = Vec::new();
        let mut replies = codes.into_iter();
        handover.attempt(trace.rows, |range| {
            chunks.push(range.len());
            replies.next().ok_or("missing handover response")
        })?;
        if replies.next().is_some() {
            return Err("unexpected handover response");
        }
        observations
            .push(json!({"chunks": chunks, "marked": handover.marked(), "local_rows": trace.rows}));
    }
    Ok(observations)
}

pub(super) fn replay(input: Traces) -> Result<Value, &'static str> {
    Ok(json!({
        "heartbeat": heartbeats(input.heartbeat),
        "status": statuses(input.status),
        "copy_retry": removals(input.copy_retry)?,
        "copy_refused": removals(input.copy_refused)?,
        "activity": activity(input.activity),
        "desktop_commands": commands(input.desktop_commands),
        "desktop_send": send(input.desktop_send),
        "desktop_reply": replies(input.desktop_reply),
        "import": imports(&input.import),
        "import_limit": limits(input.import_limit, &input.import.catalog),
        "handover": handovers(input.handover)?,
        "legacy_handover": handovers(input.legacy_handover)?,
    }))
}
