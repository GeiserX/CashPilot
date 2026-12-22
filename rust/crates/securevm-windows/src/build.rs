//! Elevated setup (`--vm-setup`) and removal (`--vm-remove`) engines
//! (`internal/winvm/build.go` and `internal/winvm/remove.go`).

use crate::artifacts::{LEFT_ON_DISK, drop_new_scripts, is_own_folder};
use crate::artifacts::{check_journaled_file, protect_prefs, protect_private};
use crate::artifacts::{
    cleanup_artifacts, finish_artifact_removal, lock_mutation, made, made_acls, unknown_data,
    write_journaled_atomic,
};
use crate::artifacts::{read_artifact_records, read_journaled, remove_journaled};
use crate::artifacts::{remove_vm_folders, write_prefs};
use crate::guard::GuardEngine;
use crate::host::{Builder, KnownIds, adopt, block_firewall_id, matches_recorded_nat, owned_by};
use crate::host::{GuestScript, dash};
use crate::names::{Names, product_names};
use crate::proof::{PROOF_FILE, StepResult, mark_proven, write_proof};
use crate::types::{
    Dynamic, GIB, HostNet, LabOverrides, LiveNat, MAX_PLAN_BYTES, OwnedDisk, PLAN_FILE, PREFS_FILE,
    Plan, PlanOptions, Prefix, Prefs, Status, decode_strict_json, egress_samples, gcs_baseline,
    host_denies, is_win_path, load_plan, new_plan, null_as_empty, pick_subnet, read_capped,
    static_deny, tunnel_prefixes,
};
use cashpilot_securevm_core::goflag::go_quote;
use cashpilot_securevm_core::gojson::marshal_indent;
use cashpilot_securevm_core::types::{RemoveResult, push};
use cashpilot_securevm_core::{Clock, Ctx, GoTime, SystemClock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

/// build.go:34 `SetupParamsVersion`.
pub const SETUP_PARAMS_VERSION: i32 = 1;
/// build.go:37 `maxParamsBytes`.
pub const MAX_PARAMS_BYTES: usize = 64 << 10;
/// Minimum host installed RAM (12 GiB) (`preflight.go`).
pub const MIN_HOST_RAM: u64 = 12 * GIB;

/// build.go:243 `ErrProofFailed`.
pub const ERR_PROOF_FAILED: &str = "the fence proof did not pass";
/// The reason in `proof.json` from the start of a Repair until its own proof.
pub const REPAIR_NOT_FINISHED: &str = "Repair has not finished";
/// build.go:215 `ErrNotOwned`.
pub const ERR_NOT_OWNED: &str = "CashPilotClub could not verify ownership of a host object";

/// build.go:334-338 install stage markers.
pub const INSTALL_STAGE_FILE: &str = "install-stage";
pub const INSTALL_NEEDS_VM: &str = "needs-vm\n";
pub const INSTALL_HAS_VM: &str = "has-vm\n";

/// Hyper-V Administrators well-known SID (`remove.go`).
pub const HV_ADMINS_SID: &str = "S-1-5-32-578";

/// remove.go:44 `guardianCertificatesKept`.
pub const GUARDIAN_CERTIFICATES_KEPT: &str = concat!(
    r#"the vTPM guardian's two certificates, "Shielded VM Signing Certificate (UntrustedGuardian)" and "#,
    r#""Shielded VM Encryption Certificate (UntrustedGuardian)", in Cert:\LocalMachine\Shielded VM Local Certificates. "#,
    "A copy or backup of the VM needs them to start. If you keep no copy, delete both in certlm.msc"
);

static USER_SID_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^S-1-(5-21|12-1)-[0-9]+-[0-9]+-[0-9]+-[0-9]+$").unwrap());
pub static PRODUCT_KEY_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^[A-Z0-9]{5}-[A-Z0-9]{5}-[A-Z0-9]{5}-[A-Z0-9]{5}-[A-Z0-9]{5}$").unwrap()
});
static TIME_ZONE_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Za-z0-9 ._+/()-]{1,64}$").unwrap());

/// build.go:41 `SetupParams`. Accepts `"extraExits": null` as Go emits.
#[derive(Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SetupParams {
    pub version: i32,
    #[serde(default)]
    pub iso: String,
    #[serde(default)]
    pub image_index: i32,
    #[serde(default)]
    pub product_key: String,
    #[serde(default)]
    pub time_zone: String,
    pub admin_password: String,
    pub earner_password: String,
    pub user_sid: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub extra_exits: Vec<IpAddr>,
    #[serde(default)]
    pub approve_network: bool,
    #[serde(default)]
    pub lab: Option<LabOverrides>,
}

/// Leaves out the passwords and the product key.
impl std::fmt::Debug for SetupParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupParams")
            .field("version", &self.version)
            .field("iso", &self.iso)
            .field("image_index", &self.image_index)
            .field("time_zone", &self.time_zone)
            .field("user_sid", &self.user_sid)
            .field("extra_exits", &self.extra_exits)
            .field("approve_network", &self.approve_network)
            .finish_non_exhaustive()
    }
}

/// answer.go:51-60 `checkPassword`: 16..=128 printable ASCII excluding spaces (`0x21..=0x7e`).
pub(crate) fn check_password(account: &str, pw: &str) -> Result<(), String> {
    if !(16..=128).contains(&pw.len()) {
        return Err(format!(
            "the {account} password must have 16 to 128 characters"
        ));
    }
    if pw.chars().any(|c| !('\x21'..='\x7e').contains(&c)) {
        return Err(format!(
            "the {account} password may hold only printable ASCII characters, no spaces"
        ));
    }
    Ok(())
}

/// build.go:69 `ParseSetupParams`.
pub fn parse_setup_params(b: &[u8]) -> Result<SetupParams, String> {
    let sp: SetupParams =
        decode_strict_json(b, MAX_PARAMS_BYTES).map_err(|e| format!("setup params: {e}"))?;
    if sp.version != SETUP_PARAMS_VERSION {
        return Err(format!(
            "setup params version {}, this code reads {SETUP_PARAMS_VERSION}",
            sp.version
        ));
    }
    if !USER_SID_RE.is_match(&sp.user_sid) {
        return Err(format!(
            "setup params: {} is not the SID of one user account",
            go_quote(&sp.user_sid)
        ));
    }
    check_password("cpadmin", &sp.admin_password)?;
    check_password("earner", &sp.earner_password)?;
    if sp.admin_password == sp.earner_password {
        return Err("setup params: the two guest accounts need different passwords".into());
    }
    if !sp.iso.is_empty()
        && (!is_win_path(&sp.iso) || !sp.iso.to_ascii_lowercase().ends_with(".iso"))
    {
        return Err(format!(
            "setup params: {} is not an absolute path to an .iso",
            go_quote(&sp.iso)
        ));
    }
    if !sp.iso.is_empty() && !(1..=32).contains(&sp.image_index) {
        return Err(format!(
            "setup params: image index {} is outside 1..32",
            sp.image_index
        ));
    }
    if !sp.product_key.is_empty() && !PRODUCT_KEY_RE.is_match(&sp.product_key) {
        return Err(
            "setup params: the product key is not five groups of five letters and digits".into(),
        );
    }
    if !sp.time_zone.is_empty() && !TIME_ZONE_RE.is_match(&sp.time_zone) {
        return Err(format!(
            "setup params: {} is not a Windows time zone ID",
            go_quote(&sp.time_zone)
        ));
    }
    Ok(sp)
}

/// build.go:128 `SetupNames`. Product builds refuse `sp.lab`.
pub fn setup_names(sp: &SetupParams) -> Result<(Names, PlanOptions, u64), String> {
    setup_names_for(sp, product_names())
}

/// Instance-aware variant of `setup_names` preserving the multi-instance seam.
pub fn setup_names_for(
    sp: &SetupParams,
    names: Names,
) -> Result<(Names, PlanOptions, u64), String> {
    names.validate()?;
    let o = PlanOptions {
        names: names.clone(),
        extra_exits: sp.extra_exits.clone(),
        ..PlanOptions::default()
    };
    if sp.lab.is_some() {
        return Err(
            "lab settings need a lab build of CashPilot (winvmlab); this build refuses them".into(),
        );
    }
    Ok((names, o, 0))
}

/// build.go:235 `BuildResult`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildResult {
    pub plan: Option<Plan>,
    pub proof: Vec<StepResult>,
    pub status: Status,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BuildError {
    ProofFailed(String),
    Failed(String),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProofFailed(m) | Self::Failed(m) => f.write_str(m),
        }
    }
}

pub type BuildLogFn = Box<dyn Fn(&str) + Send + Sync>;
pub type RemoveFinishFn = Box<dyn Fn(&RemoveResult, Option<&str>) + Send + Sync>;

/// build.go:144 `BuildDeps`.
pub struct BuildDeps<H: Builder> {
    pub hv: H,
    pub clock: Box<dyn Clock>,
    pub dir: PathBuf,
    pub exe: String,
    pub logf: Option<BuildLogFn>,
    /// The app's action that this run answers with a receipt. Empty for none.
    pub action: String,
}

impl<H: Builder> BuildDeps<H> {
    pub fn new(hv: H, dir: impl Into<PathBuf>, exe: impl Into<String>) -> Self {
        Self {
            hv,
            clock: Box::new(SystemClock),
            dir: dir.into(),
            exe: exe.into(),
            logf: None,
            action: String::new(),
        }
    }

    fn log(&self, msg: &str) {
        if let Some(f) = &self.logf {
            f(msg);
        }
    }
}

pub(crate) fn random_hex(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| format!("randomness: {e}"))?;
    Ok(hex::encode(buf))
}

fn random_mac() -> Result<String, String> {
    let mut buf = [0u8; 3];
    getrandom::fill(&mut buf).map_err(|e| format!("randomness: {e}"))?;
    Ok(format!("00155D{}", hex::encode_upper(buf)))
}

/// build.go:340 `savePlanFile`: journals both `desired.json` and `install-stage`.
pub fn save_plan_file(dir: &Path, p: &Plan) -> Result<(), String> {
    let raw = p.marshal()?;
    load_plan(&raw).map_err(|e| format!("the plan would not load again: {e}"))?;
    write_journaled_atomic(dir, PLAN_FILE, &raw, 0o600)?;
    let stage = if p.vm_id.is_empty() {
        INSTALL_NEEDS_VM
    } else {
        INSTALL_HAS_VM
    };
    let stage_path = dir.join(INSTALL_STAGE_FILE);
    if read_capped(&stage_path, 16)
        .ok()
        .is_some_and(|cur| cur == stage.as_bytes())
    {
        return Ok(());
    }
    write_journaled_atomic(dir, INSTALL_STAGE_FILE, stage.as_bytes(), 0o644)
}

/// build.go:268 `Build` — idempotent build/repair + 13-step proof + guard boot.
pub fn build_vm<H: Builder>(
    ctx: &Ctx,
    d: &BuildDeps<H>,
    sp: &SetupParams,
) -> Result<BuildResult, BuildError> {
    build_vm_for(ctx, d, sp, product_names())
}

/// Instance-aware `build_vm` preserving the multi-instance seam.
pub fn build_vm_for<H: Builder>(
    ctx: &Ctx,
    d: &BuildDeps<H>,
    sp: &SetupParams,
    target_names: Names,
) -> Result<BuildResult, BuildError> {
    let (n, mut opts, min_ram) = setup_names_for(sp, target_names).map_err(BuildError::Failed)?;
    let _lock = lock_mutation(ctx, &d.dir).map_err(BuildError::Failed)?;

    let mut prev = match read_capped(&d.dir.join(PLAN_FILE), MAX_PLAN_BYTES) {
        Ok(raw) => {
            let p = load_plan(&raw).map_err(|e| {
                BuildError::Failed(format!(
                    "journal: the earlier desired.json cannot be read, so this install cannot tell its objects apart; remove it by hand or run Remove VM: {e}"
                ))
            })?;
            if p.names != n {
                return Err(BuildError::Failed(format!(
                    "journal: desired.json belongs to {}, not {}",
                    go_quote(&p.names.vm),
                    go_quote(&n.vm)
                )));
            }
            Some(p)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(BuildError::Failed(format!("journal: {e}"))),
    };

    if let Some(p) = &mut prev {
        take_back(ctx, &d.hv, &d.dir, p).map_err(|e| {
            BuildError::Failed(format!(
                "journal: an earlier Setup did not finish, and what it made is still there: {e}"
            ))
        })?;
    }

    let known = prev
        .as_ref()
        .map(|p| KnownIds {
            vm: p.vm_id.clone(),
            switch: p.switch_id.clone(),
            owner: p.owner.clone(),
        })
        .unwrap_or_default();

    d.log("setup: journal");
    let inv =
        d.hv.inventory(ctx, &n, &known, &sp.user_sid)
            .map_err(|e| BuildError::Failed(format!("journal: {e}")))?;

    let mut restart = prev
        .as_ref()
        .filter(|p| {
            inv.task
                .as_ref()
                .is_some_and(|t| owned_by(t, &p.guard_task_id, &p.owner))
        })
        .cloned();
    let result = (|| {
        if inv.enhanced_session {
            return Err(BuildError::Failed(
            "journal: Enhanced Session is on. Turn it off in Hyper-V Settings > Enhanced Session Mode Policy, then run Setup again".into(),
        ));
        }

        // Refuse ALL foreign objects with our names: VMs, switches, NATs, firewall rules, guard task.
        let prev_owner = prev.as_ref().map(|p| p.owner.as_str()).unwrap_or("");
        let prev_vm = prev.as_ref().map(|p| p.vm_id.as_str()).unwrap_or("");
        let prev_sw = prev.as_ref().map(|p| p.switch_id.as_str()).unwrap_or("");
        let prev_task = prev
            .as_ref()
            .map(|p| p.guard_task_id.as_str())
            .unwrap_or("");
        for v in &inv.vms {
            if !owned_by(v, prev_vm, prev_owner) {
                return Err(BuildError::Failed(format!(
                    "journal: {ERR_NOT_OWNED}: VM {}",
                    v.id
                )));
            }
        }
        for s in &inv.switches {
            if !owned_by(s, prev_sw, prev_owner) {
                return Err(BuildError::Failed(format!(
                    "journal: {ERR_NOT_OWNED}: switch {}",
                    s.id
                )));
            }
        }
        if inv.vms.len() > 1 || inv.switches.len() > 1 || inv.nats.len() > 1 {
            return Err(BuildError::Failed(
                "ambiguous VM, switch or NAT inventory".into(),
            ));
        }
        for nat in &inv.nats {
            {
                let owned_nat = prev.as_ref().is_some_and(|p| {
                    matches_recorded_nat(
                        nat,
                        &LiveNat {
                            id: p.nat_id.clone(),
                            name: n.nat.clone(),
                            prefix: p.subnet,
                        },
                    )
                });
                if !owned_nat {
                    return Err(BuildError::Failed(format!(
                        "journal: {ERR_NOT_OWNED}: NAT {}",
                        nat.name
                    )));
                }
            }
        }
        let want_fw = block_firewall_id(&n, prev_owner);
        for r in &inv.firewall {
            if prev_owner.is_empty() || r.owner != prev_owner || r.id != want_fw {
                return Err(BuildError::Failed(format!(
                    "journal: {ERR_NOT_OWNED}: firewall rule {}",
                    r.id
                )));
            }
        }
        if let Some(ref t) = inv.task
            && !owned_by(t, prev_task, prev_owner)
        {
            return Err(BuildError::Failed(format!(
                "journal: {ERR_NOT_OWNED}: scheduled task {}",
                t.id
            )));
        }

        // An earlier proof says nothing about the fence this run changes, from its first
        // change on. The file stays, because the app reads from it that a VM is
        // installed.
        if d.dir
            .join(PROOF_FILE)
            .try_exists()
            .map_err(|e| BuildError::Failed(format!("proof.json: {e}")))?
        {
            let now = GoTime::at(d.clock.now());
            write_proof(&d.dir, now, &[], Some(REPAIR_NOT_FINISHED))
                .map_err(|e| BuildError::Failed(format!("proof.json: {e}")))?;
        }

        // Repair disconnect & recorded adapter verification BEFORE any fence mutation.
        if let Some(ref p) = prev {
            let owned_vm = adopt(&inv.vms, &p.vm_id, &p.owner);
            if !owned_vm.is_empty() {
                d.hv.disconnect(ctx, &owned_vm, &p.owner, &p.adapter_id)
                    .map_err(|e| {
                        BuildError::Failed(format!(
                            "journal: could not take the VM off the network before the Repair: {e}"
                        ))
                    })?;
                let live =
                    d.hv.read_live(ctx, &n, &owned_vm, &p.switch_id)
                        .map_err(|e| BuildError::Failed(format!("journal: {e}")))?;
                if p.adapter_id.is_empty()
                    || live.adapters.len() != 1
                    || !live.adapters[0].id.eq_ignore_ascii_case(&p.adapter_id)
                {
                    return Err(BuildError::Failed(
                    "journal: the recorded VM adapter is missing or the VM has an additional adapter".into(),
                ));
                }
            }
        }

        let cleanup =
            d.hv.clear_proof(ctx, &n, prev_owner)
                .map_err(BuildError::Failed)?;
        if cleanup.unverified_capture || !cleanup.left.is_empty() {
            return Err(BuildError::Failed(format!(
                "verify earlier proof artifacts: {:?}",
                cleanup.left
            )));
        }
        let host =
            d.hv.read_host_net(ctx, &egress_samples())
                .map_err(BuildError::Failed)?;
        let network = d.hv.read_network(ctx).map_err(BuildError::Failed)?;
        if inv.gcs.is_none()
            || network.metered
            || crate::types::normalize_network(&network.id).is_none()
        {
            return Err(BuildError::Failed(
                "unread services, metered or unidentified network".into(),
            ));
        }
        if let (true, why) = crate::types::full_tunnel(&host, prev_sw) {
            return Err(BuildError::Failed(why));
        }
        let mut own = (d.hv.echo())(ctx);
        own.retain(crate::host::public_ip);
        let mut seen = std::collections::BTreeSet::new();
        own.retain(|ip| seen.insert(*ip));
        if own.is_empty() {
            return Err(BuildError::Failed(
                "could not learn the public IPv4 address for its Deny".into(),
            ));
        }

        d.log("setup: host checks");
        let floor = if min_ram > 0 { min_ram } else { MIN_HOST_RAM };
        if inv.installed_ram < floor {
            return Err(BuildError::Failed(format!(
                "host checks: installed RAM {} is below the required minimum {floor}",
                inv.installed_ram
            )));
        }

        // Pick subnet or keep previous.
        let subnet = if let Some(ref p) = prev {
            p.subnet
        } else {
            let mut in_use = host.addrs.clone();
            in_use.extend(
                host.routes
                    .iter()
                    .filter(|r| crate::types::on_link(r) && r.prefix.bits() > 0)
                    .map(|r| r.prefix),
            );
            pick_subnet(&in_use).map_err(|e| BuildError::Failed(format!("journal: {e}")))?
        };
        if let (true, why) = crate::types::subnet_collision(&host, prev_sw, subnet) {
            return Err(BuildError::Failed(why));
        }
        opts.subnet = Some(subnet);
        opts.guest_mac = match &prev {
            Some(p) => p.guest_mac.clone(),
            None => random_mac().map_err(BuildError::Failed)?,
        };
        if let Some(ref p) = prev {
            opts.host_vnic_mac = p.host_vnic_mac.clone();
        }

        let mut plan = new_plan(opts, prev.as_ref())
            .map_err(|e| BuildError::Failed(format!("journal: {e}")))?;
        if plan.owner.is_empty() {
            plan.owner = random_hex(16).map_err(|e| BuildError::Failed(format!("journal: {e}")))?;
        }
        plan.vm_id = adopt(&inv.vms, &plan.vm_id, &plan.owner);
        if plan.vm_id.is_empty() {
            plan.adapter_id.clear();
            plan.port_acls.clear();
            if inv.free_ram < plan.memory_bytes + GIB {
                return Err(BuildError::Failed(
                    "host checks: insufficient free RAM".into(),
                ));
            }
        }
        plan.switch_id = adopt(&inv.switches, &plan.switch_id, &plan.owner);
        if plan.switch_id.is_empty() {
            if !plan.vm_id.is_empty() || d.dir.join("install.json").exists() {
                return Err(BuildError::Failed(
                    "recorded switch missing while its MAC is in use".into(),
                ));
            }
            plan.host_vnic_mac.clear();
            plan.management_adapter_id.clear();
            plan.management_bindings = None;
        }
        plan.host_build = inv.host_build.clone();
        if let Some(ref gcs) = inv.gcs {
            plan.set_gcs_baseline(gcs);
        }
        save_plan_file(&d.dir, &plan).map_err(|e| BuildError::Failed(format!("journal: {e}")))?;

        // Switch
        d.log("setup: switch");
        let now =
            d.hv.inventory(ctx, &n, &KnownIds::default(), "")
                .map_err(BuildError::Failed)?;
        if now.nats.len() > 1
            || now.nats.iter().any(|nat| {
                !matches_recorded_nat(
                    nat,
                    &LiveNat {
                        id: plan.nat_id.clone(),
                        name: n.nat.clone(),
                        prefix: plan.subnet,
                    },
                )
            })
        {
            return Err(BuildError::Failed(
                "foreign NAT appeared during setup".into(),
            ));
        }
        let sw =
            d.hv.ensure_switch(
                ctx,
                &n,
                plan.subnet,
                &plan.owner,
                &plan.host_vnic_mac,
                &plan.switch_id,
                &plan.management_adapter_id,
            )
            .map_err(|e| BuildError::Failed(format!("switch: {e}")))?;
        if !sw.assigned_mac.starts_with("00155D") || sw.vnic_if_index <= 0 {
            return Err(BuildError::Failed("unverified management adapter".into()));
        }
        if plan.switch_id.is_empty() {
            while plan.guest_mac == sw.assigned_mac {
                plan.guest_mac = random_mac().map_err(BuildError::Failed)?;
            }
        }
        plan.switch_id = sw.id;
        plan.management_adapter_id = sw.management_adapter_id;
        plan.host_vnic_mac = sw.assigned_mac;
        save_plan_file(&d.dir, &plan).map_err(|e| BuildError::Failed(format!("switch: {e}")))?;

        // Bindings
        d.log("setup: bindings");
        let bindings =
            d.hv.set_bindings(ctx, &plan, sw.vnic_if_index)
                .map_err(|e| BuildError::Failed(format!("bindings: {e}")))?;
        plan.management_bindings = Some(bindings);
        save_plan_file(&d.dir, &plan).map_err(|e| BuildError::Failed(format!("bindings: {e}")))?;

        // NAT
        d.log("setup: NAT");
        plan.nat_id =
            d.hv.ensure_nat(ctx, &n, plan.subnet, &plan.owner, &plan.nat_id)
                .map_err(|e| BuildError::Failed(format!("NAT: {e}")))?;
        save_plan_file(&d.dir, &plan).map_err(|e| BuildError::Failed(format!("NAT: {e}")))?;

        // Firewall
        d.log("setup: firewall");
        plan.firewall_identity =
            d.hv.ensure_firewall(ctx, &plan, sw.vnic_if_index)
                .map_err(|e| BuildError::Failed(format!("firewall: {e}")))?;
        save_plan_file(&d.dir, &plan).map_err(|e| BuildError::Failed(format!("firewall: {e}")))?;

        // Host neighbour
        d.log("setup: host neighbour");
        d.hv.set_host_neighbor(
            ctx,
            sw.vnic_if_index,
            &plan.switch_id,
            &plan.owner,
            &plan.management_adapter_id,
            plan.guest_ip,
            &plan.guest_mac,
        )
        .map_err(|e| BuildError::Failed(format!("host neighbour: {e}")))?;

        // Guardian
        d.log("setup: guardian");
        let gid =
            d.hv.ensure_guardian(ctx, &plan.owner)
                .map_err(|e| BuildError::Failed(format!("guardian: {e}")))?;
        if !gid.is_empty() {
            plan.created_guardian = true;
            plan.guardian_id = gid;
            save_plan_file(&d.dir, &plan)
                .map_err(|e| BuildError::Failed(format!("guardian: {e}")))?;
        }

        // VM + answer ISO + Windows install
        d.log("setup: VM");
        let created_now = plan.vm_id.is_empty();
        if created_now {
            if sp.iso.is_empty() {
                return Err(BuildError::Failed(
                    "VM: a Windows ISO is required to create a new VM".into(),
                ));
            }
            let answer_iso = d.dir.join("answer.iso");
            let st = install_state(&d.dir, true)
                .map_err(BuildError::Failed)?
                .ok_or_else(|| BuildError::Failed("missing install state".into()))?;
            if answer_iso
                .try_exists()
                .map_err(|e| BuildError::Failed(e.to_string()))?
            {
                check_journaled_file(&d.dir, &answer_iso).map_err(BuildError::Failed)?;
            } else {
                let xml = render_answer_xml(&plan, sp, &st);
                d.hv.write_answer_iso(ctx, &answer_iso.display().to_string(), xml.as_bytes())
                    .map_err(BuildError::Failed)?;
                protect_private(&answer_iso).map_err(BuildError::Failed)?;
                check_journaled_file(&d.dir, &answer_iso).map_err(BuildError::Failed)?;
            }
            let created =
                d.hv.create_vm(ctx, &plan, &sp.iso, &answer_iso.display().to_string())
                    .map_err(|e| BuildError::Failed(format!("VM: {e}")))?;
            plan.vm_id = created.vm_id;
            plan.adapter_id = created.adapter_id;
            plan.disk = Some(created.disk);
            plan.dvds = created.dvds;
            save_plan_file(&d.dir, &plan).map_err(|e| BuildError::Failed(format!("VM: {e}")))?;
        }

        // Integration services
        d.log("setup: integration services");
        d.hv.set_integration(ctx, &plan.vm_id, &plan.owner, &plan.integration)
            .map_err(|e| BuildError::Failed(format!("integration services: {e}")))?;

        // Port ACLs: static + extraExits + current host/tunnel dynamic denies
        d.log("setup: port ACLs");
        let dyn_denies = dynamic(&host, &plan, &own);
        reconcile_acls(ctx, d, &mut plan, &dyn_denies).map_err(BuildError::Failed)?;

        if !plan.admin_grants_tracked {
            plan.pending_admin_sids.append(&mut plan.added_admin_sids);
            plan.admin_grants_tracked = true;
            save_plan_file(&d.dir, &plan).map_err(BuildError::Failed)?;
        }
        if !inv.hyperv_admin {
            plan.added_admin_sids
                .retain(|s| !s.eq_ignore_ascii_case(&sp.user_sid));
            if !plan
                .pending_admin_sids
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&sp.user_sid))
            {
                plan.pending_admin_sids.push(sp.user_sid.clone());
            }
            save_plan_file(&d.dir, &plan).map_err(BuildError::Failed)?;
            if d.hv
                .add_hyperv_admin(ctx, &sp.user_sid)
                .map_err(BuildError::Failed)?
            {
                plan.pending_admin_sids
                    .retain(|s| !s.eq_ignore_ascii_case(&sp.user_sid));
                plan.added_admin_sids.push(sp.user_sid.clone());
                save_plan_file(&d.dir, &plan).map_err(BuildError::Failed)?;
            }
        }
        d.log("setup: Windows install");
        install(ctx, d, &plan, sp).map_err(BuildError::Failed)?;
        d.log("setup: prefs");
        if !d
            .dir
            .join(PREFS_FILE)
            .try_exists()
            .map_err(|e| BuildError::Failed(e.to_string()))?
        {
            let mut prefs = Prefs::default();
            if sp.approve_network {
                let cur = d.hv.read_network(ctx).map_err(BuildError::Failed)?;
                if cur.metered {
                    return Err(BuildError::Failed(
                        "cannot approve a metered network".into(),
                    ));
                }
                prefs
                    .approved_networks
                    .extend(crate::types::normalize_network(&cur.id));
            }
            let text = marshal_indent(&prefs).map_err(BuildError::Failed)? + "\n";
            write_prefs(&d.dir, text.as_bytes(), &sp.user_sid).map_err(BuildError::Failed)?;
        } else {
            protect_prefs(&d.dir, &sp.user_sid).map_err(BuildError::Failed)?;
        }

        // Guard task. Its name is its identity, so the plan has it before the task exists.
        d.log("setup: guard task");
        plan.guard_task_id = n.guard_task.clone();
        save_plan_file(&d.dir, &plan)
            .map_err(|e| BuildError::Failed(format!("guard task: {e}")))?;
        d.hv.register_guard_task(ctx, &n, &d.exe, &plan.owner)
            .map_err(|e| BuildError::Failed(format!("guard task: {e}")))?;
        restart = Some(plan.clone());

        // Proof & verdict (Go 13-step verdict; write proof.json on BOTH pass and fail!)
        d.log("setup: proof");
        let host =
            d.hv.read_host_net(ctx, &egress_samples())
                .map_err(BuildError::Failed)?;
        let dyn_denies = dynamic(&host, &plan, &own);
        let live =
            d.hv.read_live(ctx, &n, &plan.vm_id, &plan.switch_id)
                .map_err(BuildError::Failed)?;
        let drift = crate::diff::diff(&plan, &live, &dyn_denies);
        if !drift.is_empty() {
            return Err(BuildError::Failed(format!(
                "VM did not reach the planned state: {drift:?}"
            )));
        }
        let guard = GuardEngine::new(&d.hv, &d.dir);
        let mut state = guard.load_state().for_plan(&plan);
        state.own_ips.observe(d.clock.now().to_utc(), &own);
        let base = plan.want_acls(&Dynamic::default());
        state.denied = plan
            .want_acls(&dyn_denies)
            .into_iter()
            .filter(|a| !base.contains(a))
            .map(|a| a.remote)
            .collect();
        state.port_acls.clear();
        state.cut = false;
        state.cut_changes.clear();
        guard.save_state(&state).map_err(BuildError::Failed)?;
        let mut steps = Vec::new();
        let run =
            d.hv.run_proof(ctx, &mut plan, &sp.admin_password, &host, &own, &mut steps);
        let now = GoTime::at(d.clock.now());
        let mut proof = match run {
            Err(e) => Err(BuildError::Failed(format!("proof: {e}"))),
            Ok(()) => mark_proven(&mut plan, &steps, now).map_err(BuildError::ProofFailed),
        };
        let mut reason = proof.as_ref().err().map(ToString::to_string);
        // Setup cannot end well without its proof on disk. `restart` still holds
        // the plan here, so the guard routine runs on this way out too.
        if let Err(e) = write_proof(&d.dir, now, &steps, reason.as_deref()) {
            let e = format!("could not write proof.json: {e}");
            return Err(match proof {
                Ok(()) => BuildError::Failed(e),
                Err(BuildError::Failed(p)) => BuildError::Failed(format!("{p}\n{e}")),
                Err(BuildError::ProofFailed(p)) => BuildError::ProofFailed(format!("{p}\n{e}")),
            });
        }
        // The plan says "proven" only once the proof that it names is on disk.
        if proof.is_ok()
            && let Err(e) = save_plan_file(&d.dir, &plan)
        {
            // The guard already refuses this proof, because the plan names another.
            reason = Some(match write_proof(&d.dir, now, &steps, Some(&e)) {
                Ok(()) => e,
                Err(red) => format!("{e}\ncould not write proof.json: {red}"),
            });
            proof = Err(BuildError::Failed(reason.clone().unwrap_or_default()));
        }
        restart = None;
        let status = boot(ctx, d, &plan, reason.as_deref())?;
        proof?;
        Ok(BuildResult {
            plan: Some(plan),
            proof: steps,
            status,
        })
    })();
    if let (Err(e), Some(p)) = (&result, restart) {
        boot(ctx, d, &p, Some(&e.to_string()))?;
    }
    result
}

/// What `CreateVM.ps1` records of a new VM.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MadeVm {
    vm_id: String,
    adapter_id: String,
    disk_id: String,
}

/// Removes what an earlier Setup made for the owner of `p` and could not save in
/// the plan. Only the newest record of a kind can be such an object: this runs
/// before Setup makes the next one. The scripts check each identity and the owner
/// again, and an object that is gone already is no error. A port ACL is not removed
/// here: [`made_acls`] tells whose it is.
fn take_back<H: Builder>(ctx: &Ctx, hv: &H, dir: &Path, p: &mut Plan) -> Result<(), String> {
    let last = |kind| made(dir, &p.owner, kind).map(|mut ids| ids.pop());
    let (disk, vm) = (last("disk")?, last("vm")?);
    let (rule, switch, nat) = (last("firewall")?, last("switch")?, last("nat")?);
    let guardian = last("guardian")?;
    let mut errs = Vec::new();
    let mut check = |what: &str, r: Result<String, String>| match r {
        Ok(kept) if kept.is_empty() => {}
        Ok(why) | Err(why) => errs.push(format!("{what}: {why}")),
    };

    let disk: Option<OwnedDisk> = disk
        .map(|d| serde_json::from_str(&d).map_err(|e| e.to_string()))
        .transpose()?;
    if let Some(disk) = disk
        && p.disk.as_ref() != Some(&disk)
    {
        let vm: Option<MadeVm> = vm
            .map(|v| serde_json::from_str(&v).map_err(|e| e.to_string()))
            .transpose()?;
        let mut q = p.clone();
        (q.vm_id, q.adapter_id) = vm
            .filter(|vm| vm.disk_id == disk.id)
            .map(|vm| (vm.vm_id, vm.adapter_id))
            .unwrap_or_default();
        q.port_acls.clear();
        q.disk = Some(disk);
        let left = hv.remove_vm(ctx, &q.vm_id, &q);
        check("VM", left.map(|l| l.join(", ")));
    }
    if let Some(id) = rule
        && p.firewall_identity != id
    {
        let mut q = p.clone();
        q.firewall_identity = id;
        check("firewall rule", hv.remove_firewall(ctx, &q));
    }
    if let Some(id) = switch
        && !p.switch_id.eq_ignore_ascii_case(&id)
    {
        let mut q = p.clone();
        q.switch_id = id;
        q.management_adapter_id.clear();
        q.host_vnic_mac.clear();
        q.management_bindings = None;
        check("switch", hv.remove_switch(ctx, &q));
    }
    if let Some(id) = nat
        && p.nat_id != id
    {
        check("NAT", hv.remove_nat(ctx, &p.names, p.subnet, &id));
    }
    // Another VM may use the guardian by now, so Remove decides about it.
    if let Some(id) = guardian
        && p.guardian_id.is_empty()
    {
        p.created_guardian = true;
        p.guardian_id = id;
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

fn boot<H: Builder>(
    ctx: &Ctx,
    d: &BuildDeps<H>,
    plan: &Plan,
    previous: Option<&str>,
) -> Result<Status, BuildError> {
    let bg = ctx.without_cancel();
    let mut guard = GuardEngine::new(&d.hv, &d.dir);
    guard.echo = Some(d.hv.echo());
    let status = guard.boot_status(&bg);
    if let Err(e) = d.hv.start_guard_task(&bg, &plan.names, &plan.owner) {
        let mut msg = previous.map(|s| format!("{s}\n")).unwrap_or_default();
        msg.push_str(&format!("the guard task did not start: {e}"));
        if let Err(err) =
            d.hv.disconnect(&bg, &plan.vm_id, &plan.owner, &plan.adapter_id)
        {
            msg.push_str(&format!(
                "\nthe VM could not be taken off the network: {err}"
            ));
        }
        return Err(BuildError::Failed(msg));
    }
    Ok(status)
}

#[cfg(test)]
pub(crate) fn boot_for_test<H: Builder>(
    ctx: &Ctx,
    hv: &H,
    dir: &Path,
    plan: &Plan,
) -> Result<Status, BuildError> {
    boot(ctx, &BuildDeps::new(hv, dir, ""), plan, None)
}

fn dynamic(h: &HostNet, p: &Plan, own: &[IpAddr]) -> Dynamic {
    Dynamic::from_vecs(
        host_denies(h, &p.switch_id),
        vec![],
        own.iter().filter_map(|ip| Prefix::new(*ip, 32)).collect(),
        tunnel_prefixes(h, &p.switch_id, &static_deny()),
    )
}

fn reconcile_acls<H: Builder>(
    ctx: &Ctx,
    d: &BuildDeps<H>,
    p: &mut Plan,
    dynamic: &Dynamic,
) -> Result<(), String> {
    let live = d.hv.read_live(ctx, &p.names, &p.vm_id, &p.switch_id)?;
    if !live.vm_exists
        || live.adapters.len() != 1
        || !live.adapters[0].id.eq_ignore_ascii_case(&p.adapter_id)
        || live
            .acls
            .iter()
            .any(|a| a.action.eq_ignore_ascii_case("Meter"))
    {
        return Err("unverified adapter or Meter ACL".into());
    }
    let state = GuardEngine::new(&d.hv, &d.dir).load_state().for_plan(p);
    let made = made_acls(&d.dir, &p.owner)?;
    let want = p.want_acls(dynamic);
    let mut keep = Vec::new();
    let mut remove = Vec::new();
    for row in live.port_acls.ok_or("unread ACL identities")? {
        let ours = [&p.port_acls, &state.port_acls, &made]
            .iter()
            .any(|rows| rows.contains(&row));
        if row.action != 2 || !ours {
            return Err("unrecorded or changed ACL".into());
        }
        if want.iter().any(|a| Some(a.remote) == row.prefix()) {
            keep.push(row)
        } else {
            remove.push(row)
        }
    }
    let mut add = Vec::new();
    for a in want {
        match keep
            .iter()
            .filter(|r| r.prefix() == Some(a.remote))
            .fold(0, |mask, r| mask | r.direction)
        {
            3 => {}
            0 => add.push(a.remote),
            _ => return Err(format!("one direction missing for {}", a.remote)),
        }
    }
    for batch in add.chunks(32) {
        keep.extend(d.hv.add_port_acls(ctx, p, "Deny", batch)?);
        p.port_acls = keep.iter().chain(&remove).cloned().collect();
        save_plan_file(&d.dir, p)?;
    }
    if !remove.is_empty() {
        d.hv.remove_port_acls(ctx, p, &remove)?
    }
    p.port_acls = keep;
    save_plan_file(&d.dir, p)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallState {
    version: u32,
    admin: String,
    earner: String,
}
fn install_state(dir: &Path, create: bool) -> Result<Option<InstallState>, String> {
    let path = dir.join("install.json");
    if path.try_exists().map_err(|e| e.to_string())? {
        let st: InstallState = serde_json::from_slice(&read_journaled(dir, &path, 4096)?)
            .map_err(|e| e.to_string())?;
        if st.version != 1 {
            return Err("unsupported install state".into());
        }
        check_password("admin", &st.admin)?;
        check_password("earner", &st.earner)?;
        return Ok(Some(st));
    }
    if !create {
        return Ok(None);
    }
    let generate = || random_hex(20).map(|s| format!("Aa9!{s}"));
    let st = InstallState {
        version: 1,
        admin: generate()?,
        earner: generate()?,
    };
    write_journaled_atomic(
        dir,
        "install.json",
        &serde_json::to_vec(&st).map_err(|e| e.to_string())?,
        0o600,
    )?;
    Ok(Some(st))
}

fn render_answer_xml(p: &Plan, sp: &SetupParams, st: &InstallState) -> String {
    let mut xml = include_str!("scripts/answer.xml").to_string();
    for (name, value) in [("ProductKey", &sp.product_key), ("TimeZone", &sp.time_zone)] {
        let marker = format!("{{{{if .{name}}}}}");
        let (before, rest) = xml.split_once(&marker).unwrap();
        let (branch, after) = rest.split_once("{{end}}").unwrap();
        let (yes, no) = branch.split_once("{{else}}").unwrap_or((branch, ""));
        xml = format!("{before}{}{after}", if value.is_empty() { no } else { yes });
    }
    xml = xml
        .replace("{{.ImageIndex}}", &sp.image_index.to_string())
        .replace("{{.PrefixLen}}", &p.subnet.bits().to_string());
    for (key, val) in [
        ("ProductKey", sp.product_key.clone()),
        ("TimeZone", sp.time_zone.clone()),
        (
            "ComputerName",
            p.names.vm.to_ascii_uppercase().chars().take(15).collect(),
        ),
        ("GuestMACDash", dash(&p.guest_mac)),
        ("HostMACDash", dash(&p.host_vnic_mac)),
        ("GuestIP", p.guest_ip.to_string()),
        ("Gateway", p.gateway.to_string()),
        ("AdminPassword", st.admin.clone()),
        ("EarnerPassword", st.earner.clone()),
    ] {
        let escaped = val
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&#34;")
            .replace(char::from(39), "&#39;");
        xml = xml.replace(&format!("{{{{x .{key}}}}}"), &escaped);
    }
    xml
}

fn install<H: Builder>(
    ctx: &Ctx,
    d: &BuildDeps<H>,
    p: &Plan,
    sp: &SetupParams,
) -> Result<(), String> {
    let st = install_state(&d.dir, false)?;
    let live = d.hv.read_live(ctx, &p.names, &p.vm_id, &p.switch_id)?;
    if live.vm_state != "Running" {
        if st.is_some() && live.dvds > 0 {
            d.hv.boot_keys(ctx, &p.vm_id, &p.owner)?
        } else {
            d.hv.start(ctx, &p.vm_id, &p.owner)?
        }
    }
    let creds: Vec<_> = st
        .iter()
        .map(|s| &s.admin)
        .chain([&sp.admin_password])
        .collect();
    let deadline = d.clock.now() + chrono::Duration::hours(2);
    loop {
        if creds.iter().any(|pw| {
            d.hv.guest(ctx, p, pw, GuestScript::Ping, json!({}))
                .is_ok_and(|v| v["ok"] == true)
        }) {
            break;
        }
        if d.clock.now() >= deadline {
            return Err("Windows did not finish installing within two hours".into());
        }
        d.clock
            .sleep(ctx, Duration::from_secs(30))
            .map_err(|e| e.to_string())?;
    }
    if st.is_some() {
        let arg = json!({
            "admin": sp.admin_password,
            "earner": sp.earner_password,
            "guestMac": dash(&p.guest_mac),
            "hostMac": dash(&p.host_vnic_mac),
            "gateway": p.gateway
        });
        let mut out = Err("first session unavailable".to_string());
        for pw in creds {
            out =
                d.hv.guest(ctx, p, pw, GuestScript::FirstSession, arg.clone());
            if out.is_ok() {
                break;
            }
        }
        let v = out?;
        if v["ok"] != true || !v["pantherLeft"].as_array().is_some_and(Vec::is_empty) {
            return Err("guest still holds answer file copies".into());
        }
    }
    if d.hv.read_live(ctx, &p.names, &p.vm_id, &p.switch_id)?.dvds > 0 {
        d.hv.eject_dvds(ctx, &p.vm_id, &p.owner, &p.dvds)?
    }
    remove_journaled(&d.dir, "answer.iso")?;
    remove_journaled(&d.dir, "install.json")
}

/// remove.go:21 `RemoveDeps`.
pub struct RemoveDeps<H: Builder> {
    pub hv: H,
    pub dir: PathBuf,
    pub logf: Option<BuildLogFn>,
    pub finish: Option<RemoveFinishFn>,
    /// The app's action that this run answers with a receipt. Empty for none.
    pub action: String,
}

impl<H: Builder> RemoveDeps<H> {
    pub fn new(hv: H, dir: impl Into<PathBuf>) -> Self {
        Self {
            hv,
            dir: dir.into(),
            logf: None,
            finish: None,
            action: String::new(),
        }
    }

    fn log(&self, msg: &str) {
        if let Some(f) = &self.logf {
            f(msg);
        }
    }
}

/// remove.go:54 `Remove`: guarded by `lock_mutation`, strict `owned_by`,
/// journal-verified file cleanup, preserves unverified plans, reports unknown leftovers.
pub fn remove_vm<H: Builder>(
    ctx: &Ctx,
    d: &RemoveDeps<H>,
    n: &Names,
) -> (RemoveResult, Result<(), String>) {
    let mut res = RemoveResult::default();
    let _lock = match lock_mutation(ctx, &d.dir) {
        Ok(l) => l,
        Err(e) => return (res, Err(e)),
    };
    let plan_path = d.dir.join(PLAN_FILE);

    // The plan is gone after a complete removal, and only it names the owner.
    let owner = read_capped(&plan_path, MAX_PLAN_BYTES)
        .ok()
        .and_then(|raw| load_plan(&raw).ok())
        .map(|p| p.owner)
        .unwrap_or_default();
    let (res, ret) = remove_vm_locked(ctx, d, n, &plan_path, &mut res);
    let mut unknown = unknown_data(&d.dir);
    // The bootstrap that runs this role goes when the role ends. A second one
    // is a leftover.
    if unknown.iter().filter(|l| BOOTSTRAP_RE.is_match(l)).count() == 1 {
        unknown.retain(|l| !BOOTSTRAP_RE.is_match(l));
    }
    for left in unknown {
        let path = left.strip_suffix(LEFT_ON_DISK);
        match path.filter(|p| is_own_folder(&d.dir, Path::new(p), &owner)) {
            Some(p) => push(&mut res.kept, format!("{p}{OWN_FOLDER_KEPT}")),
            None => push(&mut res.left, left),
        }
    }
    call_finish(d, res, ret.as_ref().err().map(String::as_str));
    (res.clone(), ret)
}

fn remove_vm_locked<'a, H: Builder>(
    ctx: &Ctx,
    d: &RemoveDeps<H>,
    n: &Names,
    plan_path: &Path,
    res: &'a mut RemoveResult,
) -> (&'a mut RemoveResult, Result<(), String>) {
    let mut p = match read_capped(plan_path, MAX_PLAN_BYTES) {
        Ok(raw) => match load_plan(&raw) {
            Ok(p) => p,
            Err(e) => {
                let err = format!("desired.json cannot be read, so nothing was removed: {e}");
                return (res, Err(err));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Listing the host stages scripts here. This Remove touches nothing
            // else, so it deletes the ones it wrote, and only those.
            let before = read_artifact_records(&d.dir);
            let listed = (|| {
                let inv = d.hv.inventory(ctx, n, &KnownIds::default(), "")?;
                for item in list_inventory(&inv, n) {
                    push(&mut res.left, item);
                }
                if res.left.is_none() {
                    push(
                        &mut res.left,
                        "(no desired.json, so this install cannot confirm that everything it made is gone)",
                    );
                }
                for item in d.hv.clear_proof(ctx, n, "")?.left {
                    push(&mut res.left, item);
                }
                Ok(())
            })();
            if let Ok(before) = before {
                drop_new_scripts(&d.dir, &before.unwrap_or_default());
            }
            return (res, listed);
        }
        Err(e) => {
            let err = format!("desired.json cannot be read, so nothing was removed: {e}");
            return (res, Err(err));
        }
    };

    if p.names != *n {
        let err = format!(
            "desired.json belongs to {}, not {}",
            go_quote(&p.names.vm),
            go_quote(&n.vm)
        );
        return (res, Err(err));
    }

    let mut errs: Vec<String> = Vec::new();
    if let Err(e) = take_back(ctx, &d.hv, &d.dir, &mut p) {
        d.log(&format!("remove: unfinished Setup: {e}"));
        errs.push(format!("what an unfinished Setup made: {e}"));
    }

    let known = KnownIds {
        vm: p.vm_id.clone(),
        switch: p.switch_id.clone(),
        owner: p.owner.clone(),
    };
    let inv = match d.hv.inventory(ctx, n, &known, "") {
        Ok(inv) => inv,
        Err(err) => return (res, Err(err)),
    };

    let mut fail = |what: &str, err: String| {
        d.log(&format!("remove: {what}: {err}"));
        errs.push(format!("{what}: {err}"));
    };

    for sid in p.added_admin_sids.iter().chain(p.pending_admin_sids.iter()) {
        push(
            &mut res.kept,
            format!(
                "the Hyper-V Administrators grant for {sid}. To remove it, run Remove-LocalGroupMember -SID {HV_ADMINS_SID} -Member {sid} in elevated PowerShell"
            ),
        );
    }

    let mut p_work = p.clone();
    let vm_id = adopt(&inv.vms, &p.vm_id, &p.owner);
    if !vm_id.is_empty() {
        let live = match d.hv.read_live(ctx, n, &vm_id, &p.switch_id) {
            Ok(l) => l,
            Err(err) => return (res, Err(err)),
        };
        let gs = GuardEngine::new(&d.hv, &d.dir).load_state().for_plan(&p);
        let mut recorded = p.port_acls.clone();
        recorded.extend(gs.port_acls);
        match made_acls(&d.dir, &p.owner) {
            Ok(rows) => recorded.extend(rows),
            Err(err) => return (res, Err(err)),
        }
        let adapter_ok = !p.adapter_id.is_empty()
            && live.adapters.len() == 1
            && live.adapters[0].id.eq_ignore_ascii_case(&p.adapter_id);
        let acls_ok = live
            .port_acls
            .as_ref()
            .is_some_and(|acls| live.ext_acls == 0 && acls.iter().all(|a| recorded.contains(a)));
        if !adapter_ok || !acls_ok {
            push(
                &mut res.left,
                format!("the VM {vm_id} because it has an unverified adapter or port ACL"),
            );
            return (res, Ok(()));
        }
        p_work.port_acls = live.port_acls.unwrap_or_default();
    }

    // 1. Guard task first (strict owned_by: empty guard_task_id never matches).
    if let Some(ref t) = inv.task {
        if owned_by(t, &p.guard_task_id, &p.owner) {
            if let Err(e) = d.hv.unregister_guard_task(ctx, n, &p.owner) {
                fail("guard task", e);
                return (res, Err(errs.join("\n")));
            }
            push(&mut res.removed, format!("the guard task {}", t.id));
        } else {
            push(
                &mut res.left,
                format!("the scheduled task {} (not made by this install)", t.id),
            );
        }
    }

    // 2. Proof artifacts.
    let unverified_capture;
    match d.hv.clear_proof(ctx, n, &p.owner) {
        Ok(proof) => {
            unverified_capture = proof.unverified_capture;
            for c in proof.cleared {
                push(&mut res.removed, c);
            }
            for l in proof.left {
                push(&mut res.left, l);
            }
        }
        Err(e) => {
            unverified_capture = true;
            fail("what an earlier proof left", e)
        }
    }

    // 3. VM + disk.
    let mut our_vm = String::new();
    let mut disk_left = false;
    for v in &inv.vms {
        if vm_id.is_empty() || !v.id.eq_ignore_ascii_case(&vm_id) {
            push(
                &mut res.left,
                format!("the VM {} (not made by this install)", v.id),
            );
            continue;
        }
        match d.hv.remove_vm(ctx, &v.id, &p_work) {
            Err(e) => {
                fail("VM", e);
                return (res, Err(errs.join("\n")));
            }
            Ok(left) => {
                disk_left |= !left.is_empty();
                our_vm = v.id.clone();
                push(&mut res.removed, format!("the VM {}", v.id));
                for f in left {
                    push(
                        &mut res.left,
                        format!("{f} (disk ownership or use prevented deletion)"),
                    );
                }
            }
        }
    }
    if inv.vms.is_empty() && p.disk.is_some() && !p.owner.is_empty() {
        match d.hv.remove_vm(ctx, "", &p_work) {
            Err(e) => fail("VM disk", e),
            Ok(left) => {
                disk_left |= !left.is_empty();
                for f in left {
                    push(
                        &mut res.left,
                        format!("{f} (disk ownership or use prevented deletion)"),
                    );
                }
            }
        }
    }

    // 4. Switch (strict adopt: empty switch_id never matches!).
    let mut keep_network = false;
    let sw_id = adopt(&inv.switches, &p.switch_id, &p.owner);
    for s in &inv.switches {
        if sw_id.is_empty() || !s.id.eq_ignore_ascii_case(&sw_id) {
            if !p.switch_id.is_empty() && s.id.eq_ignore_ascii_case(&p.switch_id) {
                keep_network = true;
            }
            push(
                &mut res.left,
                format!("the switch {} (not made by this install)", s.id),
            );
            continue;
        }
        let others: Vec<&str> = s
            .ports
            .iter()
            .filter(|vm| !vm.eq_ignore_ascii_case(&our_vm))
            .map(String::as_str)
            .collect();
        if !others.is_empty() {
            keep_network = true;
            push(
                &mut res.kept,
                format!(
                    "the switch {}, its address and its neighbour entry: another VM ({}) has an adapter on it",
                    s.id,
                    others.join(", ")
                ),
            );
            continue;
        }
        let mut sw_plan = p_work.clone();
        sw_plan.switch_id = s.id.clone();
        match d.hv.remove_switch(ctx, &sw_plan) {
            Err(e) => {
                keep_network = true;
                fail("switch", e);
            }
            Ok(kept) if !kept.is_empty() => {
                keep_network = true;
                push(&mut res.kept, format!("the switch {} because {kept}", s.id));
            }
            Ok(_) => {
                push(
                    &mut res.removed,
                    format!(
                        "the switch {} with its host vNIC, address and neighbour entry",
                        s.id
                    ),
                );
            }
        }
    }

    // 5. NAT.
    let recorded_nat = LiveNat {
        id: p.nat_id.clone(),
        name: n.nat.clone(),
        prefix: p.subnet,
    };
    for x in &inv.nats {
        if !x.name.eq_ignore_ascii_case(&n.nat) {
            continue;
        }
        if !matches_recorded_nat(x, &recorded_nat) {
            push(
                &mut res.left,
                format!(
                    "the NAT {} on {} (ownership could not be verified)",
                    x.name, x.prefix
                ),
            );
            continue;
        }
        if keep_network {
            push(
                &mut res.kept,
                format!("the NAT {} because the switch remains", x.name),
            );
            continue;
        }
        match d.hv.remove_nat(ctx, n, p.subnet, &p.nat_id) {
            Err(e) => fail("NAT", e),
            Ok(kept) if !kept.is_empty() => {
                keep_network = true;
                push(&mut res.kept, format!("the NAT {} because {kept}", x.name));
            }
            Ok(_) => push(&mut res.removed, format!("the NAT {}", x.name)),
        }
    }

    // 6. Firewall.
    let mut mine = 0usize;
    let want_fw_id = block_firewall_id(n, &p.owner);
    for r in &inv.firewall {
        if !p.owner.is_empty() && r.owner == p.owner && r.id == want_fw_id {
            mine += 1;
        } else {
            push(
                &mut res.left,
                format!("the firewall rule {} (not made by this install)", r.id),
            );
        }
    }
    if mine > 0 && keep_network {
        push(
            &mut res.kept,
            "the firewall rule, because the switch or the NAT remains",
        );
    } else if mine > 0 {
        match d.hv.remove_firewall(ctx, &p_work) {
            Err(e) => fail("firewall", e),
            Ok(kept) if !kept.is_empty() => push(&mut res.left, kept),
            Ok(_) => push(
                &mut res.removed,
                format!("{mine} firewall rule(s) in {}", n.firewall_group),
            ),
        }
    }

    // 7. Guardian.
    if inv.guardian && (p.guardian_id.is_empty() || inv.guardian_id != p.guardian_id) {
        push(
            &mut res.left,
            "the vTPM guardian (ownership could not be verified)",
        );
    } else if inv.guardian {
        let others: Vec<&str> = inv
            .guardian_vms
            .iter()
            .filter(|id| !id.eq_ignore_ascii_case(&our_vm))
            .map(String::as_str)
            .collect();
        if !others.is_empty() {
            push(
                &mut res.kept,
                format!(
                    "the vTPM guardian: other VMs use it ({})",
                    others.join(", ")
                ),
            );
        } else if let Err(e) = d.hv.remove_guardian(ctx, &p.guardian_id) {
            fail("guardian", e);
        } else {
            push(&mut res.removed, "the vTPM guardian");
            push(&mut res.kept, GUARDIAN_CERTIFICATES_KEPT);
        }
    }

    if !errs.is_empty() {
        return (
            res,
            Err(format!(
                "Remove VM did not finish; run it again: {}",
                errs.join("\n")
            )),
        );
    }

    // 8. Ownerless plan keeps all files on disk (`remove.go:286`).
    if p.owner.is_empty() {
        return (res, Ok(()));
    }

    // 9. Journal-verified artifact cleanup (`remove.go:289-312`).
    let (cleaned, clean_errs) = cleanup_artifacts(&d.dir, unverified_capture);
    for path in cleaned {
        push(&mut res.removed, path);
    }
    for e in clean_errs {
        d.log(&format!("remove: artifact: {e}"));
        errs.push(format!("artifact: {e}"));
    }
    if !errs.is_empty() {
        return (
            res,
            Err(format!(
                "Remove VM did not finish; run it again: {}",
                errs.join("\n")
            )),
        );
    }
    if keep_network || disk_left || unverified_capture {
        return (res, Ok(()));
    }
    // The next install has another owner and could not tell these folders from
    // foreign ones.
    match remove_vm_folders(&d.dir, &p.owner) {
        Ok((gone, all)) => {
            for name in gone {
                push(&mut res.removed, name);
            }
            if !all {
                return (res, Ok(()));
            }
        }
        Err(e) => {
            let e = format!("Remove VM did not finish; run it again: VM folder: {e}");
            return (res, Err(e));
        }
    }
    match finish_artifact_removal(&d.dir) {
        Ok(true) => {
            push(&mut res.removed, PLAN_FILE);
            (res, Ok(()))
        }
        Ok(false) => (res, Ok(())),
        Err(e) => (res, Err(e)),
    }
}

/// How the stub in [`crate::elevate`] names the bootstrap in the guard folder,
/// as [`unknown_data`] lists it.
static BOOTSTRAP_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"[\\/]guard[\\/]\.[0-9a-f]{32}\.remove\.ps1 \(left on disk\)$").unwrap()
});

/// After a folder that a removal leaves, or the record in it. Its own program and
/// script still run there, and it holds nothing else that is not listed.
const OWN_FOLDER_KEPT: &str = " (a folder of this install or its record, which stays)";

/// Whether a removal without an error confirmed that everything this install
/// made is gone: it deleted its own plan, left nothing, and kept only what the
/// user removes by hand and its own folders.
pub(crate) fn removed_everything(res: &RemoveResult) -> bool {
    let list = |l: &Option<Vec<String>>| l.clone().unwrap_or_default();
    list(&res.removed).iter().any(|r| r == PLAN_FILE)
        && list(&res.left).is_empty()
        && list(&res.kept).iter().all(|k| {
            k == GUARDIAN_CERTIFICATES_KEPT
                || k.ends_with(OWN_FOLDER_KEPT)
                || k.starts_with("the Hyper-V Administrators grant for ")
        })
}

fn call_finish<H: Builder>(d: &RemoveDeps<H>, res: &RemoveResult, err: Option<&str>) {
    if let Some(ref f) = d.finish
        && (err.is_some() || !removed_everything(res))
    {
        f(res, err);
    }
}

/// remove.go:347 `listInventory`.
pub fn list_inventory(inv: &crate::host::Inventory, n: &Names) -> Vec<String> {
    let mut out = Vec::new();
    for v in &inv.vms {
        out.push(format!("the VM {}", v.id));
    }
    for s in &inv.switches {
        out.push(format!("the switch {}", s.id));
    }
    for x in &inv.nats {
        if x.name == n.nat {
            out.push(format!("the NAT {} on {}", x.name, x.prefix));
        }
    }
    for r in &inv.firewall {
        out.push(format!("the firewall rule {}", r.id));
    }
    if let Some(ref t) = inv.task {
        out.push(format!("the scheduled task {}", t.id));
    }
    out.sort();
    if !out.is_empty() {
        out.push("(no desired.json, so this install cannot tell which of these it made)".into());
    }
    out
}

impl<H: Builder + ?Sized> crate::host::Reader for &H {
    fn read_live(
        &self,
        ctx: &Ctx,
        n: &Names,
        vm_id: &str,
        switch_id: &str,
    ) -> Result<crate::types::LiveState, String> {
        (**self).read_live(ctx, n, vm_id, switch_id)
    }
    fn read_host_net(
        &self,
        ctx: &Ctx,
        samples: &[IpAddr],
    ) -> Result<crate::types::HostNet, String> {
        (**self).read_host_net(ctx, samples)
    }
    fn read_network(&self, ctx: &Ctx) -> Result<crate::types::CurrentNetwork, String> {
        (**self).read_network(ctx)
    }
    fn drop_counters(
        &self,
        ctx: &Ctx,
        vm_id: &str,
        adapter_id: &str,
    ) -> Result<crate::types::DropSample, String> {
        (**self).drop_counters(ctx, vm_id, adapter_id)
    }
    fn usage(&self, ctx: &Ctx, vm_id: &str) -> Result<crate::types::Usage, String> {
        (**self).usage(ctx, vm_id)
    }
    fn inventory(
        &self,
        ctx: &Ctx,
        n: &Names,
        known: &KnownIds,
        user_sid: &str,
    ) -> Result<crate::host::Inventory, String> {
        (**self).inventory(ctx, n, known, user_sid)
    }
}

impl<H: Builder + ?Sized> crate::host::Guarder for &H {
    fn disconnect(
        &self,
        ctx: &Ctx,
        vm_id: &str,
        owner: &str,
        adapter_id: &str,
    ) -> Result<(), String> {
        (**self).disconnect(ctx, vm_id, owner, adapter_id)
    }
    fn connect(
        &self,
        ctx: &Ctx,
        vm_id: &str,
        switch_id: &str,
        owner: &str,
        adapter_id: &str,
    ) -> Result<(), String> {
        (**self).connect(ctx, vm_id, switch_id, owner, adapter_id)
    }
    fn start(&self, ctx: &Ctx, vm_id: &str, owner: &str) -> Result<(), String> {
        (**self).start(ctx, vm_id, owner)
    }
    fn add_port_acls(
        &self,
        ctx: &Ctx,
        p: &Plan,
        action: &str,
        prefixes: &[Prefix],
    ) -> Result<Vec<crate::types::PortAcl>, String> {
        (**self).add_port_acls(ctx, p, action, prefixes)
    }
    fn remove_port_acls(
        &self,
        ctx: &Ctx,
        p: &Plan,
        rows: &[crate::types::PortAcl],
    ) -> Result<(), String> {
        (**self).remove_port_acls(ctx, p, rows)
    }
}

impl<H: Builder + ?Sized> Builder for &H {
    fn ensure_switch(
        &self,
        ctx: &Ctx,
        n: &Names,
        sub: Prefix,
        owner: &str,
        vnic_mac: &str,
        switch_id: &str,
        management_id: &str,
    ) -> Result<crate::host::SwitchCreated, String> {
        (**self).ensure_switch(ctx, n, sub, owner, vnic_mac, switch_id, management_id)
    }
    fn ensure_nat(
        &self,
        ctx: &Ctx,
        n: &Names,
        sub: Prefix,
        owner: &str,
        known_id: &str,
    ) -> Result<String, String> {
        (**self).ensure_nat(ctx, n, sub, owner, known_id)
    }
    fn create_vm(
        &self,
        ctx: &Ctx,
        p: &Plan,
        iso: &str,
        answer_iso: &str,
    ) -> Result<crate::host::VmCreated, String> {
        (**self).create_vm(ctx, p, iso, answer_iso)
    }
    fn set_integration(
        &self,
        ctx: &Ctx,
        vm_id: &str,
        owner: &str,
        want: &std::collections::BTreeMap<String, bool>,
    ) -> Result<(), String> {
        (**self).set_integration(ctx, vm_id, owner, want)
    }
    fn set_bindings(
        &self,
        ctx: &Ctx,
        p: &Plan,
        vnic_if_index: i32,
    ) -> Result<std::collections::BTreeMap<String, bool>, String> {
        (**self).set_bindings(ctx, p, vnic_if_index)
    }
    fn ensure_firewall(&self, ctx: &Ctx, p: &Plan, vnic_if_index: i32) -> Result<String, String> {
        (**self).ensure_firewall(ctx, p, vnic_if_index)
    }
    fn set_host_neighbor(
        &self,
        ctx: &Ctx,
        vnic_if_index: i32,
        switch_id: &str,
        owner: &str,
        management_id: &str,
        ip: IpAddr,
        mac: &str,
    ) -> Result<(), String> {
        (**self).set_host_neighbor(ctx, vnic_if_index, switch_id, owner, management_id, ip, mac)
    }
    fn ensure_guardian(&self, ctx: &Ctx, owner: &str) -> Result<String, String> {
        (**self).ensure_guardian(ctx, owner)
    }
    fn add_hyperv_admin(&self, ctx: &Ctx, sid: &str) -> Result<bool, String> {
        (**self).add_hyperv_admin(ctx, sid)
    }
    fn write_answer_iso(&self, ctx: &Ctx, path: &str, xml: &[u8]) -> Result<(), String> {
        (**self).write_answer_iso(ctx, path, xml)
    }
    fn boot_keys(&self, ctx: &Ctx, vm_id: &str, owner: &str) -> Result<(), String> {
        (**self).boot_keys(ctx, vm_id, owner)
    }
    fn eject_dvds(
        &self,
        ctx: &Ctx,
        vm_id: &str,
        owner: &str,
        dvds: &[crate::types::OwnedDvd],
    ) -> Result<(), String> {
        (**self).eject_dvds(ctx, vm_id, owner, dvds)
    }
    fn register_guard_task(
        &self,
        ctx: &Ctx,
        n: &Names,
        exe: &str,
        owner: &str,
    ) -> Result<(), String> {
        (**self).register_guard_task(ctx, n, exe, owner)
    }
    fn start_guard_task(&self, ctx: &Ctx, n: &Names, owner: &str) -> Result<(), String> {
        (**self).start_guard_task(ctx, n, owner)
    }
    fn guest(
        &self,
        ctx: &Ctx,
        p: &Plan,
        password: &str,
        script: GuestScript,
        arg: Value,
    ) -> Result<Value, String> {
        (**self).guest(ctx, p, password, script, arg)
    }
    fn echo(&self) -> crate::guard::EchoFn {
        (**self).echo()
    }
    fn run_proof(
        &self,
        ctx: &Ctx,
        p: &mut Plan,
        password: &str,
        h: &HostNet,
        own: &[IpAddr],
        steps: &mut Vec<StepResult>,
    ) -> Result<(), String> {
        (**self).run_proof(ctx, p, password, h, own, steps)
    }
    fn unregister_guard_task(&self, ctx: &Ctx, n: &Names, owner: &str) -> Result<(), String> {
        (**self).unregister_guard_task(ctx, n, owner)
    }
    fn remove_vm(&self, ctx: &Ctx, vm_id: &str, p: &Plan) -> Result<Vec<String>, String> {
        (**self).remove_vm(ctx, vm_id, p)
    }
    fn remove_switch(&self, ctx: &Ctx, p: &Plan) -> Result<String, String> {
        (**self).remove_switch(ctx, p)
    }
    fn remove_nat(&self, ctx: &Ctx, n: &Names, sub: Prefix, id: &str) -> Result<String, String> {
        (**self).remove_nat(ctx, n, sub, id)
    }
    fn remove_firewall(&self, ctx: &Ctx, p: &Plan) -> Result<String, String> {
        (**self).remove_firewall(ctx, p)
    }
    fn remove_guardian(&self, ctx: &Ctx, id: &str) -> Result<(), String> {
        (**self).remove_guardian(ctx, id)
    }
    fn clear_proof(
        &self,
        ctx: &Ctx,
        n: &Names,
        owner: &str,
    ) -> Result<crate::host::ProofCleanup, String> {
        (**self).clear_proof(ctx, n, owner)
    }
}

pub fn normalize_gcs_keys(keys: &[String]) -> Vec<String> {
    gcs_baseline(keys)
}
