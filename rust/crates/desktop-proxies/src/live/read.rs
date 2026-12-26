//! What the copies look like now, and what each of them needs. Nothing here changes anything.
use super::{engine, gate, tunnel};
use crate::{
    bindings::{Counters, LAST_COUNT, LiveCopy, STATUS},
    ledger::Traffic,
    probe::ProbeHost,
};
use cashpilot_docker_engine::{EngineSession, api};
use chrono::DateTime;
use http::Method;
use percent_encoding::utf8_percent_encode;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::poll_fn,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    task::Poll,
    time::Duration,
};
use tokio::time::{Instant, timeout, timeout_at};

/// How many copies are read side by side, each over a connection of its own.
const SIDE_BY_SIDE: usize = 4;
/// How long one copy may take, so that one that hangs does not cost the others their turn.
const ONE: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 20 });
/// How long all of it may take, from the first request on. The caller gives up later than
/// that, so many slow copies cost their own reading and not the whole listing.
pub(super) const ALL: Duration = Duration::from_secs(if cfg!(test) { 7 } else { 50 });
const _: () = assert!(ALL.as_secs() < STATUS.as_secs());
pub(crate) const UNSAID: &str =
    "Docker does not say which network this copy has, so it was neither started nor stopped.";
const UNREADABLE: &str = "Docker did not say everything about this copy.";
pub(crate) const APART: &str =
    "The copy does not run in the network of its tunnel, so it was not started. Deploy it again.";

/// The names of a copy's earner and of its tunnel.
pub(crate) fn names(slug: &str, id: i64) -> [String; 2] {
    let earner = format!("{}-p{id}", api::container_name(slug, 1));
    [earner, format!("cashpilot-tunnel-{slug}-p{id}")]
}

/// Whether these labels are of a part of this copy.
pub(crate) fn ours(labels: &Value, slug: &str, id: i64, tunnel: bool) -> bool {
    let proxy = id.to_string();
    labels[api::LABEL_MANAGED] == "true"
        && labels[api::LABEL_RUNTIME] == api::DESKTOP_RUNTIME_LABEL
        && labels[api::LABEL_SERVICE] == slug
        && labels[api::LABEL_PROXY] == proxy
        && (labels[api::LABEL_ROLE] == api::ROLE_TUNNEL) == tunnel
}

/// Whose network a container has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Network<'a> {
    Unsaid,
    /// Not that of another container.
    Own,
    Of(&'a str),
}

/// One container, as an inspect says it. `known` is false for what only the listing says.
#[derive(Clone)]
pub(crate) struct Part {
    pub ins: Value,
    pub known: bool,
}
impl Part {
    pub fn id(&self) -> &str {
        self.ins["Id"].as_str().unwrap_or_default()
    }
    pub fn status(&self) -> &str {
        self.ins["State"]["Status"].as_str().unwrap_or_default()
    }
    pub fn since(&self) -> &str {
        self.ins["State"]["StartedAt"].as_str().unwrap_or_default()
    }
    pub fn label(&self, key: &str) -> &str {
        self.ins["Config"]["Labels"][key]
            .as_str()
            .unwrap_or_default()
    }
    /// Whether it runs, or can go on by itself. Paused is not down.
    pub fn up(&self) -> bool {
        !matches!(self.status(), "exited" | "created" | "dead")
    }
    pub fn runs(&self) -> bool {
        self.status() == "running"
    }
    pub fn network(&self) -> Network<'_> {
        match self.ins["HostConfig"]["NetworkMode"].as_str() {
            None | Some("") => Network::Unsaid,
            Some(mode) => mode
                .strip_prefix("container:")
                .map_or(Network::Own, Network::Of),
        }
    }
    /// Whether it has the network of this very container and no other. A name does not say
    /// that: it can go to another one.
    pub fn is_in(&self, tunnel: &Self) -> bool {
        self.network() == Network::Of(tunnel.id())
    }
    /// Whether it is up with a network of its own. No tunnel is asked for that.
    pub fn is_loose(&self) -> bool {
        self.known && self.up() && self.network() == Network::Own
    }
    /// Whether Docker starts it by itself.
    pub fn restarts(&self) -> bool {
        let policy = self.ins["HostConfig"]["RestartPolicy"]["Name"].as_str();
        !matches!(policy.unwrap_or_default(), "" | "no")
    }
    /// Whether this one was started before `other`. As texts they do not compare: `.1Z` is
    /// after `.12Z`.
    fn before(&self, other: &Self) -> bool {
        let at = |p: &Self| DateTime::parse_from_rfc3339(p.since()).ok();
        matches!((at(self), at(other)), (Some(a), Some(b)) if a < b)
    }
}

/// The two parts of a copy, those that are there and ours.
#[derive(Clone, Default)]
pub(crate) struct Pair {
    pub earner: Option<Part>,
    pub tunnel: Option<Part>,
}

/// Read a copy by its names. An error when Docker does not say what it has.
pub(crate) async fn pair(session: &EngineSession, slug: &str, id: i64) -> Result<Pair, String> {
    let [earner, tunnel] = names(slug, id);
    Ok(Pair {
        earner: named(session, &earner, slug, id, false).await?,
        tunnel: named(session, &tunnel, slug, id, true).await?,
    })
}

pub(crate) async fn named(
    session: &EngineSession,
    name: &str,
    slug: &str,
    id: i64,
    tunnel: bool,
) -> Result<Option<Part>, String> {
    let name = utf8_percent_encode(name, engine::UNRESERVED).to_string();
    let found = engine::inspect(session, &name).await?;
    let mine = found.filter(|ins| ours(&ins["Config"]["Labels"], slug, id, tunnel));
    Ok(mine.map(|ins| Part { ins, known: true }))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Need {
    #[default]
    Nothing,
    /// The gate is down, so the tunnel has no way out: both parts stop, and start anew.
    NewGate,
    /// The earner has another network than its tunnel: it may not run.
    Apart,
    /// The tunnel is down and something behind it is not.
    Rest,
    /// The tunnel is ready and its earner is down.
    Start,
    /// The tunnel was started after its earner, which still has the network from before.
    Restart,
}

/// Where an earner is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Behind its tunnel, or without any way out.
    Behind,
    /// It can leave through the user's own address.
    Outside,
    Unsaid,
}

/// Where the earner of a copy is. Only the ID of the tunnel matters, not whether it runs.
pub(crate) async fn place(session: &EngineSession, slug: &str, id: i64, pair: &Pair) -> Place {
    let Some(e) = pair.earner.as_ref().filter(|e| e.known) else {
        return Place::Behind;
    };
    match (e.network(), &pair.tunnel) {
        (Network::Unsaid, _) => Place::Unsaid,
        (Network::Own, _) => Place::Outside,
        (Network::Of(of), Some(t)) if of == t.id() => Place::Behind,
        (Network::Of(_), Some(_)) => Place::Outside,
        // A network ends with its container.
        (Network::Of(of), None) => {
            let of = utf8_percent_encode(of, engine::UNRESERVED).to_string();
            match engine::inspect(session, &of).await {
                Ok(None) => Place::Behind,
                Ok(Some(ins)) if ours(&ins["Config"]["Labels"], slug, id, true) => Place::Behind,
                Ok(Some(_)) => Place::Outside,
                Err(_) => Place::Unsaid,
            }
        }
    }
}

/// A copy as it is, and what it needs.
pub(crate) struct Look {
    pub copy: LiveCopy,
    pub need: Need,
    /// Its tunnel is from an earlier version, and Docker starts it by itself.
    pub restarts: bool,
    /// Whether Docker answered every question.
    pub known: bool,
}

/// What a tunnel has moved in this run. Docker answers for one that is down as if it had no
/// counters, so they are missing only if it is still in the same run after that.
pub(crate) async fn counted(session: &EngineSession, t: &Part) -> (Traffic, Counters) {
    let mut traffic = Traffic {
        tunnel_id: t.id().into(),
        started_at: t.since().into(),
        ..Default::default()
    };
    if !t.runs() {
        return (traffic, Counters::NoAnswer);
    }
    let read = async {
        let read = engine::counters(session, t.id()).await.ok()?;
        let now = engine::inspect(session, t.id()).await.ok()??;
        let now = Part {
            ins: now,
            known: true,
        };
        (now.runs() && now.since() == t.since()).then_some(read)
    };
    match timeout(LAST_COUNT, read).await.ok().flatten() {
        Some((Some(rx), Some(tx))) => {
            (traffic.rx, traffic.tx) = (Some(rx), Some(tx));
            (traffic, Counters::Read)
        }
        Some(_) => (traffic, Counters::None),
        None => (traffic, Counters::NoAnswer),
    }
}

/// Look at a copy. The ready file is read last: that ends the connection.
pub(crate) async fn look(
    session: &EngineSession,
    slug: &str,
    id: i64,
    pair: &Pair,
    place: Place,
    counters: bool,
) -> Look {
    let status = |p: &Option<Part>| p.as_ref().map_or("missing", Part::status).to_owned();
    let mut c = LiveCopy {
        id,
        slug: slug.into(),
        status: status(&pair.earner),
        tunnel_status: status(&pair.tunnel),
        ..Default::default()
    };
    let up = pair.earner.as_ref().is_some_and(Part::up);
    c.outside = up && place == Place::Outside;
    let mut known = [&pair.earner, &pair.tunnel]
        .into_iter()
        .flatten()
        .all(|p| p.known);
    known &= place != Place::Unsaid;
    let (mut gate, mut restarts, mut ready, mut tag) = (gate::State::Missing, false, false, "");
    if let Some(t) = &pair.tunnel {
        c.traffic = Traffic {
            tunnel_id: t.id().into(),
            started_at: t.since().into(),
            ..Default::default()
        };
        restarts = t.known && t.restarts();
        c.tripped = t.known && gate::tripped(&t.ins);
        tag = t.label(api::LABEL_GATE);
        if !tag.is_empty() {
            match gate::state(session, tag).await {
                Ok(now) => gate = now,
                Err(_) => known = false,
            }
            c.tripped |= gate == gate::State::Tripped;
        }
        if t.runs() {
            if counters {
                (c.traffic, c.counters) = counted(session, t).await;
            }
            let file = engine::read_file(session, t.id(), tunnel::READY_FILE).await;
            if let Some(exit) = file.ok().as_deref().and_then(tunnel::ready) {
                (c.traffic.exit_ip, c.traffic.exit_country) = (exit.exit_ip, exit.country);
                ready = true
            }
        }
        c.app_starts = known && !restarts;
    }
    let need = match place {
        // Whatever its tunnel, its gate or anything else says.
        _ if c.outside => Need::Apart,
        _ if !known => Need::Nothing,
        Place::Behind => need(pair, tag, gate, ready),
        // It is down, and nothing starts it.
        _ => match need(pair, tag, gate, false) {
            Need::Start | Need::Restart => Need::Nothing,
            need => need,
        },
    };
    // What nobody can put right is told.
    c.needs = need != Need::Nothing || restarts || (up && place == Place::Unsaid);
    c.problem = match place {
        Place::Outside => APART.into(),
        Place::Unsaid => UNSAID.into(),
        Place::Behind if !known => UNREADABLE.into(),
        Place::Behind => String::new(),
    };
    // It has no way out, so for the app it is down.
    if !c.outside && !tag.is_empty() && c.tunnel_status != "running" && c.status == "running" {
        c.status = "exited".into()
    }
    Look {
        copy: c,
        need,
        restarts,
        known,
    }
}

fn need(pair: &Pair, tag: &str, gate: gate::State, ready: bool) -> Need {
    let up = |p: &Option<Part>| p.as_ref().is_some_and(Part::up);
    let gated = !tag.is_empty() && gate == gate::State::Runs;
    if !up(&pair.tunnel) {
        return if up(&pair.earner) || gated {
            Need::Rest
        } else {
            Need::Nothing
        };
    }
    let (Some(t), e) = (&pair.tunnel, &pair.earner) else {
        return Need::Nothing;
    };
    if t.runs() && !tag.is_empty() && !gated {
        return Need::NewGate;
    }
    let Some(e) = e else { return Need::Nothing };
    match e.status() {
        // Until it has proved its exit, an earner could show the address of this computer.
        _ if !ready || !t.runs() => Need::Nothing,
        "exited" | "created" => Need::Start,
        "running" if e.before(t) => Need::Restart,
        _ => Need::Nothing,
    }
}

/// All containers with these labels.
pub(crate) async fn list(session: &EngineSession, labels: &[&str]) -> Result<Vec<Value>, String> {
    let mut all = vec![
        format!("{}=true", api::LABEL_MANAGED),
        format!("{}={}", api::LABEL_RUNTIME, api::DESKTOP_RUNTIME_LABEL),
    ];
    all.extend(labels.iter().map(|l| (*l).to_owned()));
    let filters = json!({"label":all}).to_string();
    let filters = utf8_percent_encode(&filters, engine::UNRESERVED);
    let path = format!("/containers/json?all=1&filters={filters}");
    let raw = engine::request(session, Method::GET, &path, None).await?;
    serde_json::from_slice(&raw).map_err(|e| e.to_string())
}

/// The name of a container in a listing.
pub(crate) fn name_of(row: &Value) -> &str {
    let name = row["Names"][0].as_str().unwrap_or_default();
    name.trim_start_matches('/')
}

/// The service and the proxy that the labels of a container in a listing name.
pub(crate) fn copy_of(row: &Value) -> Option<(String, i64)> {
    let labels = &row["Labels"];
    let slug = labels[api::LABEL_SERVICE].as_str()?;
    let id = labels[api::LABEL_PROXY].as_str()?.parse().ok()?;
    let mine = ours(labels, slug, id, false) || ours(labels, slug, id, true);
    (mine && !slug.is_empty() && id > 0).then(|| (slug.to_owned(), id))
}

/// A copy that was read, and whether its earner was seen outside: that holds also when the
/// rest gets no answer.
type Row = (Mutex<Option<LiveCopy>>, AtomicBool);
/// Every copy as it is now. One that Docker does not answer for is shown as the listing has
/// it, and is no reason to do anything.
pub(crate) async fn all(
    host: &dyn ProbeHost,
    session: Arc<EngineSession>,
    counters: bool,
    until: Instant,
) -> Result<Vec<LiveCopy>, String> {
    let mut pairs = BTreeMap::<(String, i64), Pair>::new();
    for row in list(&session, &[api::LABEL_PROXY]).await? {
        let Some(key) = copy_of(&row).filter(|_| !name_of(&row).ends_with(tunnel::STAGED)) else {
            continue;
        };
        let part = Part {
            ins: json!({
                "Id":row["Id"],"State":{"Status":row["State"]},"Config":{"Labels":row["Labels"]}
            }),
            known: false,
        };
        let pair = pairs.entry(key).or_default();
        if part.label(api::LABEL_ROLE) == api::ROLE_TUNNEL {
            pair.tunnel = Some(part)
        } else {
            pair.earner = Some(part)
        }
    }
    let rows = pairs
        .into_iter()
        .map(|(key, pair)| (key, pair, Row::default()))
        .collect::<Vec<_>>();
    let left = Mutex::new(rows.iter());
    let next = || left.lock().unwrap().next();
    let work = async |session: Option<Arc<EngineSession>>| {
        let mut own = session;
        while let Some(((slug, id), listed, row)) = next() {
            // One that was cut off can still get its answer, so the next one has a new one.
            let session = match own.take() {
                Some(s) => s,
                None => match host.engine().open_engine_session().await {
                    Ok(s) => Arc::new(s),
                    Err(_) => return,
                },
            };
            let read = timeout(ONE, async {
                let mut pair = Pair {
                    earner: asked(&session, &listed.earner).await,
                    tunnel: listed.tunnel.clone(),
                };
                let place = place(&session, slug, *id, &pair).await;
                let up = pair.earner.as_ref().is_some_and(Part::up);
                row.1.store(up && place == Place::Outside, SeqCst);
                pair.tunnel = asked(&session, &listed.tunnel).await;
                look(&session, slug, *id, &pair, place, counters).await.copy
            });
            if let Ok(copy) = read.await {
                *row.0.lock().unwrap() = Some(copy);
                own = Some(session)
            }
        }
    };
    let count = rows.len().min(SIDE_BY_SIDE);
    let mut first = Some(session);
    let reads = side_by_side((0..count).map(|_| work(first.take())).collect());
    // What is not read by then is unknown, as one that Docker does not answer for.
    let _ = timeout_at(until, reads).await;
    let shown = |((slug, id), listed, row): &((String, i64), Pair, Row)| {
        let read = row.0.lock().unwrap().take();
        read.unwrap_or_else(|| {
            let outside = row.1.load(SeqCst);
            let status = |p: &Option<Part>| p.as_ref().map_or("missing", Part::status).to_owned();
            LiveCopy {
                id: *id,
                slug: slug.clone(),
                status: status(&listed.earner),
                tunnel_status: status(&listed.tunnel),
                traffic: Traffic {
                    tunnel_id: listed.tunnel.as_ref().map_or("", Part::id).into(),
                    ..Default::default()
                },
                needs: outside,
                outside,
                problem: if outside { APART } else { UNREADABLE }.into(),
                ..Default::default()
            }
        })
    };
    Ok(rows.iter().map(shown).collect())
}

/// What an inspect says now about a container of a listing.
async fn asked(session: &EngineSession, listed: &Option<Part>) -> Option<Part> {
    let listed = listed.as_ref()?;
    match engine::inspect(session, listed.id()).await {
        Ok(ins) => ins.map(|ins| Part { ins, known: true }),
        Err(_) => Some(listed.clone()),
    }
}

/// Run them at the same time in this task. Whoever drops it drops them all.
async fn side_by_side(rows: Vec<impl Future<Output = ()>>) {
    let mut rows = rows.into_iter().map(Box::pin).collect::<Vec<Pin<_>>>();
    poll_fn(|cx| {
        rows.retain_mut(|f| f.as_mut().poll(cx).is_pending());
        if rows.is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await
}
