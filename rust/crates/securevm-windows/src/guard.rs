//! The Windows Secure VM SYSTEM guard engine (`internal/winvm/guard.go`).
//!
//! Runs Boot, Resume, and Periodic passes against a [`Guarder`], refreshes
//! dynamic Denies (host addresses, own public IPs, tunnel routes), compares
//! against `desired.json` via [`crate::diff::diff`], cuts off the VM on any
//! fence change, tracks drop counters, and writes `state.json` and `status.json`.

use crate::artifacts::{made, parse_acls, settle, write_journaled_atomic};
use crate::cli::{Guard, GuardStatus};
use crate::diff::{
    Inputs, Mode, decide, diff, enhanced_session_label, fold_both, proof_lock_valid,
};
use crate::host::{Guarder, KnownIds, adopt};
use crate::names::{Names, names_for_dir};
use crate::proof::{PROOF_FILE, read_proof_doc};
use crate::types::{
    Acl, Change, DropTracker, Dynamic, FENCE_CUT, FENCE_HELD, FENCE_REPROVE, FENCE_UNPROVEN,
    LOCK_FILE, LiveState, MAX_PLAN_BYTES, NET_ABSENT, NET_CONNECTED, NET_DISCONNECTED, NET_OFF,
    NETWORK_UNKNOWN, OwnIps, PLAN_FILE, Plan, PortAcl, Prefix, STATE_FILE, STATUS_VERSION, Status,
    decode_strict_json, egress_samples, full_tunnel, host_denies, is_valid_owner, load_plan,
    load_prefs, network_ok, null_as_empty, read_capped, static_deny, subnet_collision,
    tunnel_prefixes, write_status,
};
use cashpilot_securevm_core::gojson::marshal_indent;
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
/// guard.go:604 `undoTimeout`.
pub const UNDO_TIMEOUT: Duration = Duration::from_secs(120);

/// guard.go:59 `GuardState` persisted in `dir\state.json`.
/// Tolerates Go `null` slices on read so a Go-written state file never resets.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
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
    #[serde(default, deserialize_with = "null_as_empty")]
    pub denied: Vec<Prefix>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_as_empty"
    )]
    pub port_acls: Vec<PortAcl>,
    #[serde(default)]
    pub vm_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Names>,
    #[serde(default)]
    pub cut: bool,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub cut_changes: Vec<Change>,
}

impl GuardState {
    /// guard.go:819 `forPlan`: a new adapter starts the counter and the guard's
    /// own Deny list again; a cut HOLDS across adapter changes.
    pub fn for_plan(mut self, p: &Plan) -> Self {
        if !self.adapter_id.eq_ignore_ascii_case(&p.adapter_id) {
            self = Self {
                own_ips: self.own_ips,
                last_build: self.last_build,
                adapter_id: p.adapter_id.clone(),
                cut: self.cut,
                cut_changes: self.cut_changes,
                ..Self::default()
            };
        }
        self.vm_id = p.vm_id.clone();
        self.owner = p.owner.clone();
        self.names = Some(p.names.clone());
        self
    }
}

/// guard.go:853 `proofLockFile`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ProofLockFile {
    taken_at: GoTime,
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
        let p = load_plan(&raw)?;
        if let Ok(expected) = names_for_dir(&self.dir.to_string_lossy())
            && p.names != expected
        {
            return Err(format!(
                "plan belongs to {}, not {}",
                p.names.vm, expected.vm
            ));
        }
        Ok(p)
    }

    pub fn load_state(&self) -> GuardState {
        let path = self.dir.join(STATE_FILE);
        let Ok(raw) = read_capped(&path, MAX_PLAN_BYTES) else {
            return GuardState::default();
        };
        match decode_strict_json::<GuardState>(&raw, MAX_PLAN_BYTES) {
            Ok(gs) => gs,
            Err(e) => {
                self.log(&format!("state: starting fresh: {e}"));
                GuardState::default()
            }
        }
    }

    pub(crate) fn save_state(&self, gs: &GuardState) -> Result<(), String> {
        let mut text = marshal_indent(gs)?;
        text.push('\n');
        write_journaled_atomic(&self.dir, STATE_FILE, text.as_bytes(), 0o600)
    }

    fn proof_lock(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        match read_proof_lock(&self.dir) {
            Ok(taken) => proof_lock_valid(taken.0.map(|t| t.with_timezone(&chrono::Utc)), now),
            Err(_) => false,
        }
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
                && !vm_id.is_empty()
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
            Ok(mut p) => {
                // Without the green proof of the same run nothing is proven.
                let saved = read_proof_doc(&self.dir.join(PROOF_FILE));
                if !saved.is_ok_and(|d| d.green && d.at == p.proved_at) {
                    p.proved_at = GoTime::default();
                }
                p
            }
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
            let proving = self.proof_lock(now);
            let cut = if m == Mode::Periodic {
                // Nothing shows that the VM is still ours and still fenced.
                inv_res.is_err() && !proving
            } else {
                !(retrying && proving)
            };
            if st.network != NET_ABSENT && cut {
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
                dyn_denies = Dynamic::from_vecs(
                    host_denies(h, &p.switch_id),
                    Vec::new(),
                    gs.own_ips.prefixes(),
                    tunnel_prefixes(h, &p.switch_id, &static_deny()),
                );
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

        // 2. Read live state and refresh dynamic Denies (guard.go:668-758).
        // The rows on record from before this reading. The live ones go into the state,
        // so once that is saved, nothing needs these records any more.
        let mut made = made(&self.dir, &p.owner, "acl")
            .and_then(|ids| parse_acls(&ids).map(|rows| (ids, rows)))
            .unwrap_or_else(|e| {
                self.log(&format!("journal: {e}"));
                Default::default()
            });
        let mut live_res = self.hv.read_live(ctx, &p.names, &p.vm_id, &p.switch_id);
        match live_res.as_ref().map(|l| &l.port_acls) {
            Ok(Some(rows)) => {
                for row in rows {
                    if made.1.contains(row)
                        && !p.port_acls.contains(row)
                        && !gs.port_acls.contains(row)
                    {
                        gs.port_acls.push(row.clone());
                    }
                }
            }
            _ => made.0.clear(),
        }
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
                    "The VM could not be started ({}), so it stays off the network. The guard tries again at its next check.",
                    short_err(e)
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
        let mut live_host_build = String::new();
        if let Some(ref mut live) = live_for_net {
            gs.last_build = live.host_build.clone();
            live_host_build = live.host_build.clone();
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

        // guard.go:515-545 exact reason and fence precedence.
        st.reason = if !reason.is_empty() && (!connected || start_err.is_some()) {
            reason
        } else {
            act.reason
        };
        if check_interrupted && !connected {
            // Keep current reading or write failure while cut holds.
        } else if gs.cut && !connected {
            st.reason = cut_reason(&gs.cut_changes);
        } else if gs.cut {
            // Cut holds but Disconnect failed: VM is still on the network.
            st.reason = "The VM's protection changed, but the guard could not take the VM off the network. It tries again at its next check.".into();
        }
        if st.reason.is_empty() && !connected && live_for_net.as_ref().is_some_and(|l| l.vm_exists)
        {
            st.reason = "The VM is off the network. The guard checks its protection again and connects it at its next check.".into();
        }

        if gs.cut
            || live_for_net.is_none()
            || h_res.is_err()
            || !drift.is_empty()
            || !after_connect.is_empty()
        {
            st.fence = FENCE_CUT.into();
        } else if p.proved_at.is_zero() {
            st.fence = FENCE_UNPROVEN.into();
        } else if live_host_build != p.host_build {
            st.fence = FENCE_REPROVE.into();
            if st.reason.is_empty() {
                st.reason = "Windows was updated since the VM's protection was proven. Run Repair to prove it again.".into();
            }
        } else {
            st.fence = FENCE_HELD.into();
        }

        st.network = network_state(live_for_net.as_ref(), connected).into();
        let outcome = if check_interrupted {
            Outcome::LeftRecheck
        } else if gs.cut {
            Outcome::LeftCut
        } else if connected && (m == Mode::Periodic || booted) {
            Outcome::LeftOn
        } else {
            Outcome::LeftOff
        };

        if self.finish_state_and_status(&gs, &st, mem)
            && let Err(e) = settle(&self.dir, &made.0)
        {
            self.log(&format!("journal: {e}"));
        }
        (st, outcome)
    }

    /// guard.go:668-758 `refreshDenies`:
    /// - Refuses mutation if recorded adapter is missing/extra or `live.port_acls` is unread.
    /// - Requires `Both` directions for `in_place`; folds live Deny rows.
    /// - Adds before remove; if add fails, retains all old denies (`not_removed = remove`).
    /// - Intersects live `PortAcl` with recorded `p.port_acls` / `gs.port_acls` before removing.
    fn refresh_denies(
        &self,
        ctx: &Ctx,
        p: &Plan,
        live: &LiveState,
        dyn_denies: &Dynamic,
        gs: &mut GuardState,
    ) -> (bool, Vec<Prefix>, Vec<Prefix>) {
        let adapter_ok = !p.adapter_id.is_empty()
            && live.adapters.len() == 1
            && live.adapters[0].id.eq_ignore_ascii_case(&p.adapter_id);
        let Some(ref live_port_acls) = live.port_acls else {
            return (false, Vec::new(), Vec::new());
        };
        if !adapter_ok {
            return (false, Vec::new(), Vec::new());
        }

        let base: Vec<Prefix> = p
            .want_acls(&Dynamic::default())
            .into_iter()
            .map(|a| a.remote)
            .collect();
        let owned: Vec<Prefix> = p
            .want_acls(dyn_denies)
            .into_iter()
            .map(|a| a.remote)
            .filter(|r| !base.contains(r))
            .collect();

        let live_deny_rows: Vec<Acl> = live
            .acls
            .iter()
            .filter(|a| a.action.eq_ignore_ascii_case("Deny"))
            .map(|a| Acl {
                action: "Deny".into(),
                direction: a.direction.clone(),
                remote: a.remote.masked(),
            })
            .collect();

        let mut in_place: Vec<Prefix> = Vec::new();
        let mut present: Vec<Prefix> = Vec::new();
        for a in fold_both(&live_deny_rows) {
            if !present.contains(&a.remote) {
                present.push(a.remote);
            }
            if a.direction == "Both" && !in_place.contains(&a.remote) {
                in_place.push(a.remote);
            }
        }

        let to_add: Vec<Prefix> = owned
            .iter()
            .copied()
            .filter(|q| !in_place.contains(q) && !gs.denied.contains(q))
            .collect();
        let to_remove: Vec<Prefix> = gs
            .denied
            .iter()
            .copied()
            .filter(|q| present.contains(q) && !owned.contains(q) && !base.contains(q))
            .collect();

        let mut changed = false;
        let mut not_added = Vec::new();
        let mut not_removed = Vec::new();

        for batch in to_add.chunks(32) {
            match self.hv.add_port_acls(ctx, p, "Deny", batch) {
                Ok(added) => {
                    gs.port_acls.extend(added);
                    for &q in batch {
                        if !in_place.contains(&q) {
                            in_place.push(q);
                        }
                    }
                    self.log(&format!("added Deny {batch:?}"));
                }
                Err(e) => {
                    self.log(&format!("add Deny {batch:?} failed: {e}"));
                    not_added.extend_from_slice(batch);
                }
            }
            changed = true;
        }

        if !to_remove.is_empty() {
            if !not_added.is_empty() {
                // Retain old protection when adding replacements failed.
                not_removed = to_remove;
            } else {
                let rows: Vec<PortAcl> = live_port_acls
                    .iter()
                    .filter(|a| {
                        a.prefix().is_some_and(|pr| to_remove.contains(&pr))
                            && (p.port_acls.contains(a) || gs.port_acls.contains(a))
                    })
                    .cloned()
                    .collect();
                if let Err(e) = self.hv.remove_port_acls(ctx, p, &rows) {
                    self.log(&format!("remove Deny {to_remove:?} failed: {e}"));
                    not_removed = to_remove;
                } else {
                    gs.port_acls
                        .retain(|a| !a.prefix().is_some_and(|pr| to_remove.contains(&pr)));
                    self.log(&format!("checked expired Deny {to_remove:?}"));
                }
                changed = true;
            }
        }

        let mut next_denied: Vec<Prefix> = owned
            .into_iter()
            .filter(|q| in_place.contains(q) || gs.denied.contains(q))
            .collect();
        for &q in &not_removed {
            if !next_denied.contains(&q) {
                next_denied.push(q);
            }
        }
        gs.denied = next_denied;
        (changed, not_added, not_removed)
    }

    /// guard.go:611-661 `connect`: bounded uncancelled rollback even on connect error,
    /// verifies post-connect attachment, avoids starting an already-running VM.
    fn connect_and_start(
        &self,
        ctx: &Ctx,
        p: &Plan,
        dyn_denies: &Dynamic,
        do_start: bool,
    ) -> (bool, bool, Vec<Change>, Option<String>) {
        let off = || -> bool {
            let uctx = ctx.without_cancel().with_timeout(UNDO_TIMEOUT);
            if let Err(e) = self.hv.disconnect(&uctx, &p.vm_id, &p.owner, &p.adapter_id) {
                self.log(&format!("disconnect failed: {e}"));
                true // Assume still connected when cleanup fails!
            } else {
                false
            }
        };

        if let Err(e) = self
            .hv
            .connect(ctx, &p.vm_id, &p.switch_id, &p.owner, &p.adapter_id)
        {
            self.log(&format!("connect failed: {e}"));
            return (off(), false, Vec::new(), None);
        }

        let live = match self.hv.read_live(ctx, &p.names, &p.vm_id, &p.switch_id) {
            Err(e) => {
                self.log(&format!("read live state after connect: {e}"));
                return (off(), false, Vec::new(), None);
            }
            Ok(l) => l,
        };

        let after = diff(p, &live, dyn_denies);
        if !after.is_empty() {
            for c in &after {
                self.log(&format!(
                    "MISMATCH after connect {}: want {}, got {}",
                    c.field, c.want, c.got
                ));
            }
            return (off(), false, after, None);
        }

        // Verify the adapter actually attached to the planned switch.
        if live.adapters.len() == 1 && live.adapters[0].switch_id.is_empty() {
            self.log("the adapter did not attach to the planned switch");
            let _ = off();
            return (false, false, Vec::new(), None);
        }

        self.log("connected: the fence matches the proven one");
        if do_start && !live.vm_state.eq_ignore_ascii_case("Running") {
            if let Err(e) = self.hv.start(ctx, &p.vm_id, &p.owner) {
                self.log(&format!("start failed: {e}"));
                return (off(), false, Vec::new(), Some(e));
            }
            self.log("started the VM");
            return (true, true, Vec::new(), None);
        }
        (true, false, Vec::new(), None)
    }

    fn finish_status(&self, st: &Status) {
        if let Err(e) = write_status(&self.dir, st.clone()) {
            self.log(&format!("could not write the status: {e}"));
        }
    }

    /// Whether the state was saved.
    fn finish_state_and_status(
        &self,
        gs: &GuardState,
        st: &Status,
        mem: Option<&mut CutMemo>,
    ) -> bool {
        if let Some(cm) = mem {
            cm.held = gs.cut;
            cm.changes = gs.cut_changes.clone();
        }
        let saved = self.save_state(gs);
        if let Err(e) = &saved {
            self.log(&format!("could not write the state: {e}"));
        }
        self.finish_status(st);
        saved.is_ok()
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

fn short_err(err: &str) -> String {
    let first = err.trim().lines().next().unwrap_or("");
    if first.len() > 200 {
        // A localized error can have a multi-byte character across the limit.
        format!("{}...", &first[..first.floor_char_boundary(200)])
    } else {
        first.to_owned()
    }
}

fn cut_reason(cs: &[Change]) -> String {
    let why = decide(
        Mode::Periodic,
        &Inputs {
            changes: cs.to_vec(),
            ..Inputs::default()
        },
    )
    .reason;
    let base = if why.is_empty() {
        "Your VM is cut off from the internet because its protection changed.".to_owned()
    } else {
        why
    };
    format!("{base} Run Repair to check the protection and restore it.")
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
            direction: "Inbound".into(),
            remote: p,
        });
        copy.acls.push(Acl {
            action: "Deny".into(),
            direction: "Outbound".into(),
            remote: p,
        });
    }
    copy
}

/// guard.go:859 `WriteProofLock`: writes JSON `{"takenAt":...}` to `dir\proof.lock`.
pub fn write_proof_lock(dir: &Path, now: chrono::DateTime<chrono::Utc>) -> Result<(), String> {
    let doc = ProofLockFile {
        taken_at: GoTime::at(now.fixed_offset()),
    };
    let mut text = serde_json::to_string(&doc).map_err(|e| e.to_string())?;
    text.push('\n');
    write_journaled_atomic(dir, LOCK_FILE, text.as_bytes(), 0o600)
}

/// guard.go:869 `ReadProofLock`: strictly decodes Go's `{"takenAt":...}` lock file.
pub fn read_proof_lock(dir: &Path) -> Result<GoTime, String> {
    let raw = read_capped(&dir.join(LOCK_FILE), MAX_LOCK_BYTES).map_err(|e| e.to_string())?;
    let doc: ProofLockFile =
        decode_strict_json(&raw, MAX_LOCK_BYTES).map_err(|e| format!("proof lock: {e}"))?;
    Ok(doc.taken_at)
}
