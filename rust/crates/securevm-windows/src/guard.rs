//! The Windows Secure VM SYSTEM guard engine (`internal/winvm/guard.go`).
//!
//! Runs Boot, Resume, and Periodic passes against a [`Guarder`], refreshes
//! dynamic Denies (host addresses, own public IPs, tunnel routes), compares
//! against `desired.json` via [`crate::diff::diff`], cuts off the VM on any
//! fence change, tracks drop counters, and writes `state.json` and `status.json`.

use crate::cli::{Guard, GuardStatus};
use crate::diff::{Inputs, Mode, decide, diff, enhanced_session_label, proof_lock_valid};
use crate::host::{Guarder, KnownIds, adopt};
use crate::names::Names;
use crate::types::{
    Acl, Change, DropTracker, Dynamic, FENCE_CUT, FENCE_HELD, FENCE_REPROVE, FENCE_UNPROVEN,
    LOCK_FILE, LiveState, MAX_PLAN_BYTES, NET_ABSENT, NET_CONNECTED, NET_DISCONNECTED, NET_OFF,
    NETWORK_UNKNOWN, OwnIps, PLAN_FILE, Plan, PortAcl, Prefix, STATE_FILE, STATUS_VERSION, Status,
    egress_samples, full_tunnel, host_denies, is_valid_owner, load_plan, load_prefs, network_ok,
    read_capped, static_deny, subnet_collision, tunnel_prefixes, write_status,
};
use cashpilot_securevm_core::gojson::{marshal_indent, write_atomic};
use cashpilot_securevm_core::{Clock, Ctx, GoTime, SystemClock};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// guard.go:26 `GuardInterval`.
pub const GUARD_INTERVAL: Duration = Duration::from_secs(60);
/// guard.go:36 `resumeGap` (90 s).
pub const RESUME_GAP: Duration = Duration::from_secs(90);
/// guard.go:40 `maxLockBytes`.
pub const MAX_LOCK_BYTES: usize = 4 << 10;

/// guard.go:59 `GuardState` persisted in `dir\state.json`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardState {
    #[serde(default)]
    pub own_ips: OwnIps,
    #[serde(default)]
    pub drops: DropTracker,
    #[serde(default)]
    pub last_build: String,
    #[serde(default)]
    pub adapter_id: String,
    #[serde(default)]
    pub blocked_since: GoTime,
    #[serde(default)]
    pub denied: Vec<Prefix>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub port_acls: Vec<PortAcl>,
    #[serde(default)]
    pub vm_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Names>,
    #[serde(default)]
    pub cut: bool,
    #[serde(default)]
    pub cut_changes: Vec<Change>,
}

impl GuardState {
    /// Reset per-adapter state when the plan moved to a new adapter.
    pub fn for_plan(mut self, p: &Plan) -> Self {
        if !self.adapter_id.eq_ignore_ascii_case(&p.adapter_id) {
            self.drops = DropTracker::default();
            self.blocked_since = GoTime::default();
            self.denied.clear();
            self.port_acls.clear();
            self.cut = false;
            self.cut_changes.clear();
            self.adapter_id = p.adapter_id.clone();
        }
        self.vm_id = p.vm_id.clone();
        self.owner = p.owner.clone();
        self.names = Some(p.names.clone());
        self
    }
}

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Outcome {
    LeftOn,
    LeftOff,
    LeftCut,
    LeftRecheck,
}

#[derive(Clone, Debug, Default)]
struct CutMemo {
    held: bool,
    changes: Vec<Change>,
    recheck: bool,
}

pub type EchoFn = Box<dyn Fn(&Ctx) -> Vec<IpAddr> + Send + Sync>;
pub type LogFn = Box<dyn Fn(&str) + Send + Sync>;

/// guard.go:44 `GuardDeps` + loop state.
pub struct GuardEngine<H: Guarder> {
    pub hv: H,
    pub echo: Option<EchoFn>,
    pub clock: Box<dyn Clock>,
    pub dir: PathBuf,
    pub logf: Option<LogFn>,
    pub interval: Duration,
}

impl<H: Guarder> GuardEngine<H> {
    pub fn new(hv: H, dir: impl Into<PathBuf>) -> Self {
        Self {
            hv,
            echo: None,
            clock: Box::new(SystemClock),
            dir: dir.into(),
            logf: None,
            interval: GUARD_INTERVAL,
        }
    }

    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.clock.now().with_timezone(&chrono::Utc)
    }

    fn log(&self, msg: &str) {
        if let Some(f) = &self.logf {
            f(msg);
        }
    }

    fn load_plan(&self) -> Result<Plan, String> {
        let path = self.dir.join(PLAN_FILE);
        let raw = read_capped(&path, MAX_PLAN_BYTES).map_err(|e| e.to_string())?;
        load_plan(&raw)
    }

    pub fn load_state(&self) -> GuardState {
        let path = self.dir.join(STATE_FILE);
        let Ok(raw) = read_capped(&path, MAX_PLAN_BYTES) else {
            return GuardState::default();
        };
        serde_json::from_slice(&raw).unwrap_or_default()
    }

    fn save_state(&self, gs: &GuardState) -> Result<(), String> {
        let mut text = marshal_indent(gs)?;
        text.push('\n');
        write_atomic(&self.dir.join(STATE_FILE), text.as_bytes(), 0o600)
    }

    fn proof_lock(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        let path = self.dir.join(LOCK_FILE);
        let Ok(raw) = read_capped(&path, MAX_LOCK_BYTES) else {
            return false;
        };
        let s = String::from_utf8_lossy(&raw);
        let taken = chrono::DateTime::parse_from_rfc3339(s.trim())
            .ok()
            .map(|dt| dt.with_timezone(&chrono::Utc));
        proof_lock_valid(taken, now)
    }

    /// guard.go:90 `Boot`.
    pub fn boot_status(&self, ctx: &Ctx) -> Status {
        self.routine(ctx, Mode::Boot, false, None).0
    }

    /// guard.go:115 `Pass`.
    pub fn pass_status(&self, ctx: &Ctx) -> Status {
        self.routine(ctx, Mode::Periodic, false, None).0
    }

    /// guard.go:121 `Run`.
    pub fn run_loop(&self, ctx: &Ctx) -> Result<(), String> {
        let mut cut = CutMemo::default();
        let (_, o) = self.routine(ctx, Mode::Boot, false, Some(&mut cut));
        let mut last = self.now();
        let mut retry = matches!(o, Outcome::LeftOff | Outcome::LeftRecheck);
        cut.recheck = o == Outcome::LeftRecheck;

        loop {
            if ctx.err().is_some() {
                return Ok(());
            }
            if self.clock.sleep(ctx, self.interval).is_err() {
                return Ok(());
            }
            let gap = (self.now() - last).to_std().unwrap_or_default();
            let (_, o) = if gap > RESUME_GAP {
                self.log(&format!(
                    "resume: the clock moved {}s since the last routine ended",
                    gap.as_secs()
                ));
                self.routine(ctx, Mode::Resume, false, Some(&mut cut))
            } else if retry {
                self.routine(ctx, Mode::Resume, true, Some(&mut cut))
            } else {
                self.routine(ctx, Mode::Periodic, false, Some(&mut cut))
            };
            last = self.now();
            retry = matches!(o, Outcome::LeftOff | Outcome::LeftRecheck);
            cut.recheck = o == Outcome::LeftRecheck;
        }
    }

    /// guard.go:222 `routine`.
    fn routine(
        &self,
        ctx: &Ctx,
        mut m: Mode,
        retrying: bool,
        mem: Option<&mut CutMemo>,
    ) -> (Status, Outcome) {
        let recheck_cut =
            m != Mode::Periodic && (!retrying || mem.as_ref().is_some_and(|c| c.recheck));
        let now = self.now();
        let mut st = Status {
            version: STATUS_VERSION,
            written_at: GoTime::at(now.fixed_offset()),
            vm: String::new(),
            network: NET_ABSENT.into(),
            fence: FENCE_UNPROVEN.into(),
            reason: String::new(),
            changes: Some(Vec::new()),
            proved_at: GoTime::default(),
            blocked: None,
            blocked_since: GoTime::default(),
            enhanced_session: String::new(),
            usage: None,
        };

        let mut gs = self.load_state();
        let before_fence_check = if recheck_cut && (gs.cut || mem.as_ref().is_some_and(|c| c.held))
        {
            Outcome::LeftRecheck
        } else {
            Outcome::LeftOff
        };

        let fail_closed = |st: &mut Status, until: &str, plan: Option<&Plan>| {
            let (names, mut vm_id, owner, adapter_id) = match plan {
                Some(p) => {
                    let mut vid = p.vm_id.clone();
                    let mut aid = p.adapter_id.clone();
                    if gs.names.as_ref() == Some(&p.names) && gs.owner == p.owner {
                        if vid.is_empty() {
                            vid = gs.vm_id.clone();
                        }
                        if aid.is_empty() && gs.vm_id.eq_ignore_ascii_case(&vid) {
                            aid = gs.adapter_id.clone();
                        }
                    }
                    (Some(&p.names), vid, p.owner.clone(), aid)
                }
                None => (
                    gs.names.as_ref(),
                    gs.vm_id.clone(),
                    gs.owner.clone(),
                    gs.adapter_id.clone(),
                ),
            };
            st.fence = FENCE_CUT.into();
            st.network = NET_CONNECTED.into();
            let mut owned = String::new();
            if let Some(n) = names
                && is_valid_owner(&owner)
            {
                let known = KnownIds {
                    vm: vm_id.clone(),
                    switch: String::new(),
                    owner: owner.clone(),
                };
                match self.hv.inventory(ctx, n, &known, "") {
                    Ok(inv) => {
                        owned = adopt(&inv.vms, &vm_id, &owner);
                        if inv.vms.is_empty() {
                            st.network = NET_ABSENT.into();
                            return;
                        }
                    }
                    Err(e) => self.log(&format!("list VMs: {e}")),
                }
            }
            if owned.is_empty() {
                st.reason.push_str(
                    " The guard cannot tell which VM belongs to this install. Run Repair or Remove VM.",
                );
                return;
            }
            vm_id = owned;
            if let Err(e) = self.hv.disconnect(ctx, &vm_id, &owner, &adapter_id) {
                self.log(&format!("disconnect failed: {e}"));
                st.reason.push_str(&format!(
                    " The guard could not disconnect the recorded adapter: {e}"
                ));
                return;
            }
            st.network = NET_DISCONNECTED.into();
            st.reason
                .push_str(&format!(" The VM stays off the network until {until}."));
        };

        let p = match self.load_plan() {
            Ok(p) => p,
            Err(e) => {
                st.reason = format!(
                    "Could not read the VM's desired state, so the guard cannot check it: {e}"
                );
                self.log(&st.reason);
                fail_closed(&mut st, "the guard can read it again", None);
                self.finish_status(&st);
                return (st, before_fence_check);
            }
        };
        st.vm = p.names.vm.clone();
        st.proved_at = p.proved_at;

        if p.vm_id.is_empty() || p.adapter_id.is_empty() || p.switch_id.is_empty() {
            st.reason = "The VM is not built yet.".into();
            fail_closed(&mut st, "its desired state names it again", Some(&p));
            self.finish_status(&st);
            return (st, before_fence_check);
        }

        let inv_known = KnownIds {
            vm: p.vm_id.clone(),
            switch: p.switch_id.clone(),
            owner: String::new(),
        };
        let inv_res = self.hv.inventory(ctx, &p.names, &inv_known, "");
        let owned_ok = inv_res
            .as_ref()
            .is_ok_and(|inv| !adopt(&inv.vms, &p.vm_id, &p.owner).is_empty());
        if !owned_ok {
            st.fence = FENCE_CUT.into();
            st.network = if inv_res.as_ref().is_ok_and(|inv| inv.vms.is_empty()) {
                NET_ABSENT.into()
            } else {
                NET_CONNECTED.into()
            };
            st.reason =
                "The guard cannot prove which VM belongs to this install. Run Repair or Remove VM."
                    .into();
            if st.network != NET_ABSENT
                && m != Mode::Periodic
                && !(retrying && self.proof_lock(now))
            {
                if let Err(e) = self.hv.disconnect(ctx, &p.vm_id, &p.owner, &p.adapter_id) {
                    self.log(&format!("disconnect failed: {e}"));
                    st.reason.push_str(&format!(
                        " The guard could not disconnect the recorded adapter: {e}"
                    ));
                } else {
                    st.network = NET_DISCONNECTED.into();
                }
            }
            self.finish_status(&st);
            return (st, before_fence_check);
        }

        gs = gs.for_plan(&p);
        if let Some(cm) = mem.as_deref()
            && cm.held
            && !gs.cut
        {
            gs.cut = true;
            gs.cut_changes = cm.changes.clone();
        }

        let mut connected = true;
        let lock = self.proof_lock(now);
        if lock && retrying {
            m = Mode::Periodic;
        }
        if m != Mode::Periodic {
            match self.hv.disconnect(ctx, &p.vm_id, &p.owner, &p.adapter_id) {
                Ok(()) => connected = false,
                Err(e) => self.log(&format!("disconnect failed: {e}")),
            }
        }

        let prefs_res = load_prefs(&self.dir);
        let prefs = match &prefs_res {
            Ok(pr) => pr.clone(),
            Err(e) => {
                self.log(&format!("prefs: {e}"));
                crate::types::Prefs::default()
            }
        };

        if lock {
            st.reason = decide(
                m,
                &Inputs {
                    proof_lock: true,
                    ..Inputs::default()
                },
            )
            .reason;
            let live_res = self.hv.read_live(ctx, &p.names, &p.vm_id, &p.switch_id);
            if let Ok(ref l) = live_res
                && connected
            {
                connected = any_connected(l);
            }
            st.network = network_state(live_res.as_ref().ok(), connected).into();
            let outcome = if gs.cut {
                st.fence = FENCE_CUT.into();
                st.changes = Some(gs.cut_changes.clone());
                if recheck_cut {
                    Outcome::LeftRecheck
                } else {
                    Outcome::LeftOff
                }
            } else if m == Mode::Periodic && !retrying && connected {
                Outcome::LeftOn
            } else {
                Outcome::LeftOff
            };
            self.finish_state_and_status(&gs, &st, mem);
            return (st, outcome);
        }

        // 1. Refresh own IPs, host network, and current network.
        let mut inp = Inputs {
            keep_off: prefs.keep_off || prefs_res.is_err(),
            ..Inputs::default()
        };
        if let Some(echo) = &self.echo {
            let answers = echo(ctx);
            gs.own_ips.observe(now, &answers);
        }
        inp.own_ips_filled = gs.own_ips.filled;

        let mut dyn_denies = Dynamic::default();
        let h_res = self.hv.read_host_net(ctx, &egress_samples());
        match &h_res {
            Err(e) => self.log(&format!("read host network: {e}")),
            Ok(h) => {
                dyn_denies = Dynamic {
                    host_addrs: host_denies(h, &p.switch_id),
                    on_link: Vec::new(),
                    own_ips: gs.own_ips.prefixes(),
                    tunnels: tunnel_prefixes(h, &p.switch_id, &static_deny()),
                };
                inp.full_tunnel = full_tunnel(h, &p.switch_id).1;
                inp.collision = subnet_collision(h, &p.switch_id, p.subnet).1;
            }
        }
        match self.hv.read_network(ctx) {
            Err(e) => {
                inp.network_why = NETWORK_UNKNOWN.into();
                self.log(&format!("read network: {e}"));
            }
            Ok(cur) => {
                let (ok, why) = network_ok(&cur, &prefs.approved_networks);
                inp.network_ok = ok;
                inp.network_why = why.into();
            }
        }

        // 2. Read live state and refresh dynamic Denies.
        let mut live_res = self.hv.read_live(ctx, &p.names, &p.vm_id, &p.switch_id);
        let (mut not_added, mut not_removed) = (Vec::new(), Vec::new());
        if let (Ok(live), Ok(_)) = (&live_res, &h_res)
            && live.vm_exists
        {
            let (changed, na, nr) = self.refresh_denies(ctx, &p, live, &dyn_denies, &mut gs);
            not_added = na;
            not_removed = nr;
            if changed {
                live_res = self.hv.read_live(ctx, &p.names, &p.vm_id, &p.switch_id);
            }
        }

        // 3. Diff.
        let drift = match (&live_res, &h_res) {
            (Err(e), _) => {
                self.log(&format!("read live state: {e}"));
                vec![Change {
                    field: "reading".into(),
                    want: "the VM's settings".into(),
                    got: e.clone(),
                }]
            }
            (_, Err(e)) => vec![Change {
                field: "reading".into(),
                want: "this PC's routes".into(),
                got: e.clone(),
            }],
            (Ok(live), Ok(_)) => diff(&p, live, &dyn_denies),
        };
        let own_write = if let (Ok(live), Ok(_)) = (&live_res, &h_res) {
            !drift.is_empty()
                && (!not_added.is_empty() || !not_removed.is_empty())
                && diff(
                    &p,
                    &as_if_written(live, &not_added, &not_removed),
                    &dyn_denies,
                )
                .is_empty()
        } else {
            false
        };
        if let Ok(ref live) = live_res {
            connected = any_connected(live);
        }
        inp.changes = drift.clone();
        if p.proved_at.is_zero() {
            inp.changes.push(Change {
                field: "proof".into(),
                want: "proven".into(),
                got: "not proven".into(),
            });
        }
        for c in &inp.changes {
            self.log(&format!(
                "MISMATCH {}: want {}, got {}",
                c.field, c.want, c.got
            ));
        }

        let mut reason = String::new();
        if live_res.is_err() || h_res.is_err() {
            reason = "Could not read the VM's protection or this PC's routes, so the VM stays off the network.".into();
        } else if own_write {
            reason = "Could not update a rule of the VM's protection, so the VM stays off the network. The guard tries again at its next check.".into();
        } else if drift.is_empty() && p.proved_at.is_zero() {
            reason = "The VM's protection has not been proven yet. Run Repair.".into();
        } else if prefs_res.is_err()
            && drift.is_empty()
            && inp.collision.is_empty()
            && inp.full_tunnel.is_empty()
        {
            reason =
                "Could not read your VM settings (prefs.json), so the VM stays off the network."
                    .into();
        }

        let act = decide(m, &inp);
        if recheck_cut && inp.changes.is_empty() {
            gs.cut = false;
            gs.cut_changes.clear();
        }
        if (act.disconnect || gs.cut) && connected {
            match self.hv.disconnect(ctx, &p.vm_id, &p.owner, &p.adapter_id) {
                Ok(()) => connected = false,
                Err(e) => self.log(&format!("disconnect failed: {e}")),
            }
        }

        let mut started = false;
        let mut booted = false;
        let mut after_connect: Vec<Change> = Vec::new();
        let mut start_err: Option<String> = None;
        if m != Mode::Periodic && act.connect && !gs.cut {
            let (c, s, ac, se) = self.connect_and_start(ctx, &p, &dyn_denies, act.start);
            connected = c;
            started = s;
            after_connect = ac;
            start_err = se;
            if let Some(ref e) = start_err {
                reason = format!(
                    "The VM could not be started ({e}), so it stays off the network. The guard tries again at its next check."
                );
            } else if !connected {
                reason =
                    "The VM could not be connected safely, so it stays off the network.".into();
            } else {
                booted = true;
            }
        }
        if !act.reason.is_empty() {
            self.log(&format!("off the network: {}", act.reason));
        }

        let changed_now = !after_connect.is_empty()
            || (live_res.is_ok() && h_res.is_ok() && !drift.is_empty() && !own_write);
        if changed_now {
            gs.cut = true;
            gs.cut_changes = drift.clone();
            gs.cut_changes.extend(after_connect.iter().cloned());
        }
        let check_interrupted =
            gs.cut && recheck_cut && (live_res.is_err() || h_res.is_err() || own_write);

        // 4. Drop counters, usage, and status.
        match self.hv.drop_counters(ctx, &p.vm_id, &p.adapter_id) {
            Err(e) => self.log(&format!("drop counter: {e}")),
            Ok(sample) => {
                gs.drops.add(sample);
                if gs.blocked_since.is_zero() {
                    gs.blocked_since = GoTime::at(now.fixed_offset());
                }
                st.blocked = Some(gs.drops.total);
                st.blocked_since = gs.blocked_since;
            }
        }
        if let Ok(u) = self.hv.usage(ctx, &p.vm_id) {
            st.usage = Some(u);
        }

        let mut live_for_net = live_res.ok();
        if let Some(ref mut live) = live_for_net {
            gs.last_build = live.host_build.clone();
            st.enhanced_session = enhanced_session_label(&p, live.enhanced_session).into();
            if started {
                live.vm_state = "Running".into();
            }
        }

        let mut all_changes = inp.changes.clone();
        all_changes.extend(after_connect.iter().cloned());
        if gs.cut && !changed_now {
            all_changes.extend(gs.cut_changes.iter().cloned());
        }
        st.changes = Some(all_changes);
        st.reason = if !reason.is_empty() && (!connected || start_err.is_some()) {
            reason
        } else {
            act.reason
        };

        st.network = network_state(live_for_net.as_ref(), connected).into();
        let build_changed =
            !p.host_build.is_empty() && !gs.last_build.is_empty() && p.host_build != gs.last_build;

        let outcome = if gs.cut {
            st.fence = FENCE_CUT.into();
            if check_interrupted && !connected {
                Outcome::LeftRecheck
            } else {
                Outcome::LeftCut
            }
        } else if p.proved_at.is_zero() {
            st.fence = FENCE_UNPROVEN.into();
            Outcome::LeftOff
        } else if build_changed {
            st.fence = FENCE_REPROVE.into();
            if connected && (m == Mode::Periodic || booted) {
                Outcome::LeftOn
            } else {
                Outcome::LeftOff
            }
        } else if live_for_net.is_none() || h_res.is_err() || own_write {
            st.fence = FENCE_CUT.into();
            Outcome::LeftOff
        } else {
            st.fence = FENCE_HELD.into();
            if connected && (m == Mode::Periodic || booted) {
                Outcome::LeftOn
            } else {
                Outcome::LeftOff
            }
        };

        self.finish_state_and_status(&gs, &st, mem);
        (st, outcome)
    }

    fn refresh_denies(
        &self,
        ctx: &Ctx,
        p: &Plan,
        live: &LiveState,
        dyn_denies: &Dynamic,
        gs: &mut GuardState,
    ) -> (bool, Vec<Prefix>, Vec<Prefix>) {
        let want_all = p.want_acls(dyn_denies);
        let mut fixed_prefixes: Vec<Prefix> = p.static_deny.iter().map(|x| x.masked()).collect();
        for &a in &p.extra_exits {
            if let Some(pr) = Prefix::new(a, 32) {
                fixed_prefixes.push(pr);
            }
        }
        let want_dyn: Vec<Prefix> = want_all
            .iter()
            .map(|a| a.remote.masked())
            .filter(|r| !fixed_prefixes.contains(r))
            .collect();

        let live_prefixes: Vec<Prefix> = live
            .acls
            .iter()
            .filter(|a| a.action.eq_ignore_ascii_case("Deny"))
            .map(|a| a.remote.masked())
            .collect();

        let to_add: Vec<Prefix> = want_dyn
            .iter()
            .copied()
            .filter(|r| !live_prefixes.contains(r) && !gs.denied.contains(r))
            .collect();
        let to_remove: Vec<Prefix> = gs
            .denied
            .iter()
            .copied()
            .filter(|r| !want_dyn.contains(r))
            .collect();

        let mut changed = false;
        let mut not_added = Vec::new();
        let mut not_removed = Vec::new();

        if !to_add.is_empty() {
            match self.hv.add_port_acls(ctx, p, "Deny", &to_add) {
                Ok(added) => {
                    changed = true;
                    for r in &to_add {
                        if !gs.denied.contains(r) {
                            gs.denied.push(*r);
                        }
                    }
                    gs.port_acls.extend(added);
                }
                Err(e) => {
                    self.log(&format!("add dynamic denies: {e}"));
                    not_added = to_add;
                }
            }
        }
        if !to_remove.is_empty() {
            let rows: Vec<PortAcl> = gs
                .port_acls
                .iter()
                .filter(|a| a.prefix().is_some_and(|pr| to_remove.contains(&pr)))
                .cloned()
                .collect();
            if !rows.is_empty() {
                match self.hv.remove_port_acls(ctx, p, &rows) {
                    Ok(()) => {
                        changed = true;
                        gs.denied.retain(|r| !to_remove.contains(r));
                        gs.port_acls
                            .retain(|a| !a.prefix().is_some_and(|pr| to_remove.contains(&pr)));
                    }
                    Err(e) => {
                        self.log(&format!("remove expired denies: {e}"));
                        not_removed = to_remove;
                    }
                }
            } else {
                gs.denied.retain(|r| !to_remove.contains(r));
            }
        }

        (changed, not_added, not_removed)
    }

    fn connect_and_start(
        &self,
        ctx: &Ctx,
        p: &Plan,
        dyn_denies: &Dynamic,
        do_start: bool,
    ) -> (bool, bool, Vec<Change>, Option<String>) {
        if let Err(e) = self
            .hv
            .connect(ctx, &p.vm_id, &p.switch_id, &p.owner, &p.adapter_id)
        {
            self.log(&format!("connect failed: {e}"));
            return (false, false, Vec::new(), None);
        }
        match self.hv.read_live(ctx, &p.names, &p.vm_id, &p.switch_id) {
            Err(e) => {
                self.log(&format!("read after connect: {e}"));
                let _ = self.hv.disconnect(ctx, &p.vm_id, &p.owner, &p.adapter_id);
                return (false, false, Vec::new(), None);
            }
            Ok(live) => {
                let after = diff(p, &live, dyn_denies);
                if !after.is_empty() {
                    let _ = self.hv.disconnect(ctx, &p.vm_id, &p.owner, &p.adapter_id);
                    return (false, false, after, None);
                }
            }
        }
        if do_start {
            if let Err(e) = self.hv.start(ctx, &p.vm_id, &p.owner) {
                let _ = self.hv.disconnect(ctx, &p.vm_id, &p.owner, &p.adapter_id);
                return (false, false, Vec::new(), Some(e));
            }
            return (true, true, Vec::new(), None);
        }
        (true, false, Vec::new(), None)
    }

    fn finish_status(&self, st: &Status) {
        if let Err(e) = write_status(&self.dir, st.clone()) {
            self.log(&format!("could not write the status: {e}"));
        }
    }

    fn finish_state_and_status(&self, gs: &GuardState, st: &Status, mem: Option<&mut CutMemo>) {
        if let Some(cm) = mem {
            cm.held = gs.cut;
            cm.changes = gs.cut_changes.clone();
        }
        if let Err(e) = self.save_state(gs) {
            self.log(&format!("could not write the state: {e}"));
        }
        self.finish_status(st);
    }
}

impl<H: Guarder> Guard for GuardEngine<H> {
    fn run(&mut self, ctx: &Ctx) -> Result<(), String> {
        self.run_loop(ctx)
    }

    fn boot(&mut self, ctx: &Ctx) -> GuardStatus {
        let st = self.boot_status(ctx);
        GuardStatus {
            network: st.network,
            fence: st.fence,
            reason: st.reason,
        }
    }

    fn pass(&mut self, ctx: &Ctx) -> GuardStatus {
        let st = self.pass_status(ctx);
        GuardStatus {
            network: st.network,
            fence: st.fence,
            reason: st.reason,
        }
    }
}

fn any_connected(live: &LiveState) -> bool {
    live.adapters.iter().any(|a| !a.switch_id.is_empty())
}

fn network_state(live: Option<&LiveState>, connected: bool) -> &'static str {
    let Some(l) = live else {
        return if connected {
            NET_CONNECTED
        } else {
            NET_DISCONNECTED
        };
    };
    if !l.vm_exists {
        return NET_ABSENT;
    }
    if !l.vm_state.eq_ignore_ascii_case("Running") {
        return NET_OFF;
    }
    if connected {
        NET_CONNECTED
    } else {
        NET_DISCONNECTED
    }
}

fn as_if_written(live: &LiveState, not_added: &[Prefix], not_removed: &[Prefix]) -> LiveState {
    let mut copy = live.clone();
    copy.acls
        .retain(|a| !not_removed.contains(&a.remote.masked()));
    for &p in not_added {
        copy.acls.push(Acl {
            action: "Deny".into(),
            direction: "Both".into(),
            remote: p,
        });
    }
    copy
}

/// Write a `proof.lock` timestamp into `dir` (`proof.go`).
pub fn write_proof_lock(dir: &Path, now: chrono::DateTime<chrono::Utc>) -> Result<(), String> {
    let text = format!("{}\n", GoTime::at(now.fixed_offset()).format());
    write_atomic(&dir.join(LOCK_FILE), text.as_bytes(), 0o644)
}
