//! What changes a copy that exists. Its service is held by whoever calls, so nothing else of
//! this app changes it meanwhile.
use super::{
    engine, gate,
    read::{self, Need, Network, Pair, Part},
    tunnel,
};
use crate::{
    bindings::{Copy, Counted, ProxyError, Start},
    probe::{LEFTOVER, ProbeHost, SeenTests},
    tunnel_image,
};
use cashpilot_desktop_native::i18n::ts;
use cashpilot_docker_engine::{EngineSession, api};
use http::Method;
use percent_encoding::utf8_percent_encode;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use tokio::{sync::OwnedMutexGuard, time::Instant};

/// How long a tunnel gets to end by itself.
const TUNNEL_STOP: u32 = 10;
const CHANGED: &str =
    "The tunnel changed while the copy started, so the copy was stopped again. Try again.";

type Result<T> = std::result::Result<T, ProxyError>;
impl From<String> for ProxyError {
    fn from(text: String) -> Self {
        Self::Failed(text)
    }
}
fn missing(slug: &str, id: i64) -> ProxyError {
    let id = id.to_string();
    let args = [("slug", slug), ("proxy", &id)];
    ProxyError::Missing(ts("go.runtime.proxy.noCopy", &args))
}

/// Say what a tunnel has moved, right before it is stopped.
async fn count(session: &EngineSession, t: &Part, counted: Counted<'_>) {
    if t.runs() {
        counted(read::counted(session, t).await.0)
    }
}

/// Stop a tunnel and its gate, if there is one. The gate is stopped also when the tunnel is
/// down already: it holds the session with the proxy.
async fn stop_tunnel(session: &EngineSession, t: &Part) -> Result<()> {
    if t.up() {
        engine::stop(session, t.id(), TUNNEL_STOP).await?;
    }
    Ok(gate::stop(session, t.label(api::LABEL_GATE), TUNNEL_STOP).await?)
}

/// Stop a copy, and say whether it ran. The tunnel goes first: a stop that ends halfway
/// leaves an earner without a way out, and never a ready tunnel that an earner would be
/// started behind again.
pub(super) async fn stop(session: &EngineSession, copy: &Copy<'_>) -> Result<bool> {
    let slug = copy.held.slug();
    let pair = read::pair(session, slug, copy.id).await?;
    if pair.earner.is_none() && pair.tunnel.is_none() {
        return Err(missing(slug, copy.id));
    }
    let ran = [&pair.earner, &pair.tunnel].into_iter().flatten();
    let ran = ran.fold(false, |ran, p| ran | p.up());
    if let Some(t) = &pair.tunnel {
        stop_tunnel(session, t).await?
    }
    if let Some(e) = pair.earner.filter(Part::up) {
        engine::stop(session, e.id(), copy.stop_timeout_secs).await?
    }
    Ok(ran)
}

/// Remove a copy. The earner goes first, so that none is left behind without its tunnel. It
/// keeps its data. The volume of the tunnel has the login and goes with it.
pub(super) async fn remove(session: &EngineSession, copy: &Copy<'_>) -> Result<()> {
    let pair = read::pair(session, copy.held.slug(), copy.id).await?;
    if let Some(e) = &pair.earner {
        let _ = engine::stop(session, e.id(), copy.stop_timeout_secs).await;
        engine::delete(session, e.id(), false).await?;
    }
    if let Some(t) = &pair.tunnel {
        let _ = engine::stop(session, t.id(), TUNNEL_STOP).await;
        engine::delete(session, t.id(), true).await?;
        gate::remove(session, t.label(api::LABEL_GATE)).await?;
    }
    Ok(())
}

/// What a start has brought up so far. It is stopped again unless the start ends well, also
/// when the caller stops waiting. The next change of the copy waits for that.
struct Begun {
    session: Arc<EngineSession>,
    turn: Option<OwnedMutexGuard<()>>,
    /// The ID of the tunnel and the tag of its gate, from when one of them can run. Nothing
    /// for a tunnel that ran before.
    parts: Option<(String, String)>,
}
impl Begun {
    fn undo(&mut self) -> impl Future<Output = ()> + Send + 'static {
        let (session, turn, parts) = (self.session.clone(), self.turn.take(), self.parts.take());
        async move {
            if let Some((id, tag)) = parts {
                // They stay as they ended, so a trip is still seen.
                let _ = engine::stop(&session, &id, TUNNEL_STOP).await;
                let _ = gate::stop(&session, &tag, TUNNEL_STOP).await;
            }
            drop(turn)
        }
    }
}
impl Drop for Begun {
    fn drop(&mut self) {
        if self.parts.is_some()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(self.undo());
        }
    }
}

/// [`bring_up`], and what it leaves after an error is stopped.
pub(super) async fn start(
    host: &dyn ProbeHost,
    session: &Arc<EngineSession>,
    req: &Start<'_>,
    turn: OwnedMutexGuard<()>,
) -> Result<String> {
    let mut begun = Begun {
        session: session.clone(),
        turn: Some(turn),
        parts: None,
    };
    let done = bring_up(host, session, req, &mut begun).await;
    if done.is_ok() {
        begun.parts = None
    } else if begun.parts.is_some() {
        engine::to_its_end(begun.undo()).await;
    }
    done
}

/// Start a copy: the tunnel on the settings of its proxy as they are now, then its proof,
/// then the earner. The answer is the ID of the tunnel. Nothing is started that a watchdog
/// stopped, unless the user asked for it.
async fn bring_up(
    host: &dyn ProbeHost,
    session: &EngineSession,
    req: &Start<'_>,
    begun: &mut Begun,
) -> Result<String> {
    let (slug, id) = (req.copy.held.slug(), req.copy.id);
    let secs = req.copy.stop_timeout_secs;
    let pair = read::pair(session, slug, id).await?;
    let (Some(earner), Some(t)) = (pair.earner, pair.tunnel) else {
        return Err(missing(slug, id));
    };
    behind(session, &earner, &t, secs).await?;
    let tag = t.label(api::LABEL_GATE);
    let gate = if tag.is_empty() {
        gate::State::Runs
    } else {
        gate::state(session, tag).await?
    };
    if req.unless_tripped && (gate::tripped(&t.ins) || gate == gate::State::Tripped) {
        let tripped = ts("go.runtime.proxy.tripped", &[]);
        return Err(ProxyError::Tripped(tripped));
    }
    let files = tunnel::files(req.definition, req.own_ip, &format!("{slug}-p{id}")).await?;
    let mut keep = t.runs() && gate == gate::State::Runs;
    if keep {
        let file = format!("{}/settings", tunnel::SECRET_DIR);
        let now = engine::read_file(session, t.id(), &file).await;
        keep = now.is_ok_and(|now| now.trim() == files["settings"]);
    }
    // The one that its gate was made on: a tunnel is not to run behind a gate of before.
    let mut network = None;
    if !keep {
        if t.up() {
            if earner.up() {
                engine::stop(session, earner.id(), secs).await?;
            }
            count(session, &t, req.counted).await;
            engine::stop(session, t.id(), TUNNEL_STOP).await?;
        }
        let handed = engine::hand(session, t.id(), tunnel::rewrite(&files)).await;
        handed.map_err(|e| ts("go.runtime.proxy.handSettingsFailedCap", &[("error", &e)]))?;
        let parts = || Some((t.id().to_owned(), tag.to_owned()));
        if !tag.is_empty() {
            let now = host.sidecar_network(session).await;
            let now = network.insert(now.map_err(|e| tunnel::fence_failed(&e))?);
            // The gate runs the image of its tunnel, which knows both roles.
            let image = match t.ins["Config"]["Image"].as_str() {
                Some(image) if !image.is_empty() => image.to_owned(),
                _ => tunnel_image(&std::env::var("CASHPILOT_TUNNEL_IMAGE").unwrap_or_default())?,
            };
            let up = gate::Up {
                inner: t.id(),
                tag,
                network: now,
                image: &image,
                files: &files,
            };
            begun.parts = parts();
            gate::up(host, session, up, req.clean).await?;
        }
        if let Some((e, _)) = tunnel::fenced_off(host, session, network.as_deref()).await {
            return Err(tunnel::fence_failed(&e).into());
        }
        begun.parts = parts();
        if let Err(e) = engine::start(session, t.id()).await {
            let mut text = ts("go.runtime.proxy.tunnelStartFailed", &[("error", &e)]);
            // Docker 29 does not start a container with this form of a volume again.
            if !t.ins["Config"]["Volumes"][tunnel::SECRET_DIR].is_null() {
                text.push_str(" Deploy the copy again.")
            }
            return Err(text.into());
        }
    }
    tunnel::wait_gated(host, session, t.id(), network.as_deref(), tag, req.clean).await?;
    let now = read::pair(session, slug, id).await?;
    let (Some(earner), Some(now)) = (now.earner, now.tunnel.filter(|n| n.id() == t.id())) else {
        let gone = ts("go.runtime.proxy.copyWentAway", &[("slug", slug)]);
        return Err(gone.into());
    };
    run_earner(session, &earner, &now, secs).await?;
    Ok(t.id().to_owned())
}

/// Refuse an earner that is not in the network of its tunnel, and stop it if it is known to
/// have another one.
async fn behind(session: &EngineSession, e: &Part, tunnel: &Part, secs: u32) -> Result<()> {
    match e.network() {
        Network::Of(of) if of == tunnel.id() => Ok(()),
        Network::Unsaid => Err(read::UNSAID.to_owned().into()),
        _ => Err(apart(session, e, secs).await),
    }
}

/// An earner with another network than its tunnel must not run: it could leave through the
/// user's own address. Why the copy does not start.
async fn apart(session: &EngineSession, earner: &Part, secs: u32) -> ProxyError {
    if earner.up()
        && let Err(e) = engine::stop(session, earner.id(), secs).await
    {
        return format!("{} It could not be stopped: {e}", read::APART).into();
    }
    read::APART.to_owned().into()
}

/// Start an earner behind its ready tunnel, or start it again. The tunnel or its gate can
/// end meanwhile, so it is looked at again after that.
async fn run_earner(session: &EngineSession, e: &Part, tunnel: &Part, secs: u32) -> Result<()> {
    behind(session, e, tunnel, secs).await?;
    let started = if e.up() {
        engine::restart(session, e.id(), secs).await
    } else {
        engine::start(session, e.id()).await
    };
    // Also without an answer: it can run all the same.
    if !still_ready(session, tunnel).await {
        engine::stop(session, e.id(), secs).await?;
        return Err(CHANGED.to_owned().into());
    }
    let failed = |e: String| ts("go.runtime.proxy.copyStartFailed", &[("error", &e)]);
    Ok(started.map_err(failed)?)
}

/// Whether a tunnel is in the same run as before, has its proof and its gate.
async fn still_ready(session: &EngineSession, before: &Part) -> bool {
    let file = engine::read_file(session, before.id(), tunnel::READY_FILE).await;
    if file.ok().as_deref().and_then(tunnel::ready).is_none() {
        return false;
    }
    let tag = before.label(api::LABEL_GATE);
    if !tag.is_empty() && gate::state(session, tag).await != Ok(gate::State::Runs) {
        return false;
    }
    let now = engine::inspect(session, before.id()).await;
    let now = now.ok().flatten().map(|ins| Part { ins, known: true });
    now.is_some_and(|now| now.runs() && now.since() == before.since())
}

/// Do what a copy needs, as it is now. One that is `down` stays so, for its owner, a limit
/// or a trip: only what is left of it is stopped.
pub(super) async fn repair(
    session: &EngineSession,
    copy: &Copy<'_>,
    down: bool,
    counted: Counted<'_>,
) -> Result<()> {
    let (slug, secs) = (copy.held.slug(), copy.stop_timeout_secs);
    let [earner, tunnel] = read::names(slug, copy.id);
    let earner = read::named(session, &earner, slug, copy.id, false).await?;
    // No answer about its tunnel makes this one right.
    if let Some(e) = earner.as_ref().filter(|e| e.is_loose()) {
        return Err(apart(session, e, secs).await);
    }
    let tunnel = read::named(session, &tunnel, slug, copy.id, true).await?;
    let pair = Pair { earner, tunnel };
    let place = read::place(session, slug, copy.id, &pair).await;
    let look = read::look(session, slug, copy.id, &pair, place, false).await;
    if !look.known && look.need != Need::Apart {
        return Err(look.copy.problem.into());
    }
    let mut policy = Ok(());
    if let Some(t) = pair.tunnel.as_ref().filter(|_| look.restarts) {
        policy = engine::no_policy(session, t.id()).await;
    }
    let stop_earner = async || match pair.earner.as_ref().filter(|e| e.up()) {
        Some(e) => engine::stop(session, e.id(), secs).await,
        None => Ok(()),
    };
    match (look.need, &pair.earner, &pair.tunnel) {
        (Need::NewGate, _, Some(t)) => {
            let stopped = stop_earner().await;
            count(session, t, counted).await;
            stop_tunnel(session, t).await?;
            stopped?
        }
        (Need::Apart, Some(e), _) => return Err(apart(session, e, secs).await),
        (Need::Rest, _, t) if down => {
            if let Some(t) = t {
                stop_tunnel(session, t).await?
            }
            stop_earner().await?
        }
        (Need::Start | Need::Restart, Some(e), Some(t)) if !down => {
            run_earner(session, e, t, secs).await?
        }
        _ => {}
    }
    Ok(policy.map_err(|e| format!("Docker may still start its tunnel by itself: {e}"))?)
}

/// The copies with a tunnel that a deploy made and never put in place, which this process has
/// seen for longer than any deploy takes. It holds a login.
pub(super) async fn leftovers(
    session: &EngineSession,
    seen: &mut SeenTests,
) -> std::result::Result<Vec<(String, i64)>, String> {
    let role = format!("{}={}", api::LABEL_ROLE, api::ROLE_TUNNEL);
    let found = read::list(session, &[&role, api::LABEL_PROXY]).await?;
    let staged = |row: &&Value| read::name_of(row).ends_with(tunnel::STAGED);
    let found = found.iter().filter(staged);
    let found = found
        .filter_map(|row| Some((engine::hex_id(row)?.to_owned(), read::copy_of(row)?)))
        .collect::<BTreeMap<_, _>>();
    let old = old(seen, found.keys());
    let all = found.into_iter().filter(|(id, _)| old.contains(id));
    Ok(all.map(|(_, copy)| copy).collect())
}

/// Note what there is, and say what of it this process has seen for longer than anything of
/// this app takes. No clock is compared with Docker's.
fn old<'a>(seen: &mut SeenTests, now: impl Iterator<Item = &'a String>) -> BTreeSet<String> {
    let now = now.cloned().collect::<BTreeSet<_>>();
    seen.retain(|key, _| now.contains(key));
    now.into_iter()
        .filter(|key| {
            let since = seen.entry(key.clone()).or_insert_with(Instant::now);
            since.elapsed() >= LEFTOVER
        })
        .collect()
}

/// Remove such a tunnel. A deploy holds the service until it is over, so there is none now.
/// One that an earner uses is not a leftover.
pub(super) async fn clear(session: &EngineSession, copy: &Copy<'_>) -> Result<()> {
    let (slug, id) = (copy.held.slug(), copy.id);
    let [earner, tunnel] = read::names(slug, id);
    let staged = |name: &str| format!("{name}{}", tunnel::STAGED);
    let Some(t) = read::named(session, &staged(&tunnel), slug, id, true).await? else {
        return Ok(());
    };
    for name in [staged(&earner), earner] {
        let e = read::named(session, &name, slug, id, false).await?;
        if e.is_some_and(|e| e.is_in(&t)) {
            return Ok(());
        }
    }
    let _ = engine::stop(session, t.id(), 2).await;
    engine::delete(session, t.id(), true).await?;
    Ok(gate::remove(session, t.label(api::LABEL_GATE)).await?)
}

/// Remove the gates and the networks of gates whose tunnel is gone.
pub(super) async fn sweep_gates(
    session: &EngineSession,
    seen: &mut SeenTests,
) -> std::result::Result<(), String> {
    let tag = |row: &Value, key: &str| row["Labels"][key].as_str().map(str::to_owned);
    let served = read::list(session, &[api::LABEL_GATE]).await?;
    let served = served.iter().filter_map(|row| tag(row, api::LABEL_GATE));
    let served = served.collect::<BTreeSet<_>>();
    let filters = json!({"label":[api::LABEL_GATE_OF]}).to_string();
    let filters = utf8_percent_encode(&filters, engine::UNRESERVED);
    let path = format!("/networks?filters={filters}");
    let networks = engine::request(session, Method::GET, &path, None).await?;
    let networks = serde_json::from_slice::<Vec<Value>>(&networks).map_err(|e| e.to_string())?;
    let gates = read::list(session, &[api::LABEL_GATE_OF]).await?;
    // A removal looks for the name of the tag, and at the label again.
    let left = gates
        .iter()
        .chain(&networks)
        .filter(|row| gate::ours(&row["Labels"]))
        .filter_map(|row| tag(row, api::LABEL_GATE_OF))
        .filter(|tag| !served.contains(tag))
        .collect::<BTreeSet<_>>();
    let mut stay = Ok(());
    for tag in old(seen, left.iter()) {
        let gone = gate::remove(session, &tag).await;
        stay = stay.and(gone.map_err(|e| format!("The gate {tag} stays: {e}")));
    }
    stay
}
