//! Command-line entry points for `--vm-setup` (R17), `--vm-remove` (R18),
//! and `--vm-inspect` (R19), ported from Go `vm_setup.go` and `vm_inspect.go`.

use crate::build::{
    BuildDeps, BuildError, MAX_PARAMS_BYTES, RemoveDeps, build_vm, parse_setup_params, remove_vm,
    setup_names,
};
use crate::cli::{
    ERR_UNSUPPORTED, VM_EXIT_FAILED, VM_EXIT_OK, VM_EXIT_PROOF_FAILED, VM_EXIT_USAGE,
};
use crate::diff::diff;
use crate::host::{Builder, Reader, WinHost};
use crate::names::{Names, names_for_dir, win_clean};
use crate::types::{
    Change, CurrentNetwork, DropSample, Dynamic, HostNet, LiveState, Plan, Usage, egress_samples,
    full_tunnel, host_denies, load_plan, read_capped, static_deny, subnet_collision,
    tunnel_prefixes,
};
use cashpilot_securevm_core::Ctx;
use cashpilot_securevm_core::gojson::marshal_indent;
use cashpilot_securevm_core::types::RemoveResult;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::LazyLock;

/// vm_setup.go:47,52 log file names.
pub const SETUP_LOG_FILE: &str = "setup.log";
pub const REMOVE_LOG_FILE: &str = "remove.log";

/// vm_setup.go:144 `setupParamsName`.
static SETUP_PARAMS_NAME: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^\.setup-params\.[0-9a-f]{32}\.json$").unwrap());

/// vm_inspect.go:25 `vmInspectReport`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmInspectReport {
    pub vm: String,
    pub vm_id: String,
    pub live: Option<LiveState>,
    pub host_net: Option<HostNet>,
    pub network: Option<CurrentNetwork>,
    pub drops: Option<DropSample>,
    pub usage: Option<Usage>,
    pub dynamic: Option<Dynamic>,
    pub changes: Option<Vec<Change>>,
    pub full_tunnel: String,
    pub collision: String,
    pub notes: Vec<String>,
    pub errors: BTreeMap<String, String>,
}

/// vm_inspect.go:118 `loadPlanFile` (64 KiB cap + strict `LoadPlan`).
pub fn load_inspect_plan(path: &Path) -> Result<Plan, String> {
    let raw = read_capped(path, 64 << 10).map_err(|e| e.to_string())?;
    load_plan(&raw)
}

/// vm_inspect.go:52 `runVMInspect`.
/// Exit codes: 0 when every reading worked, 1 when one failed (report still printed),
/// 2 when the plan could not be read or lacks IDs.
pub fn run_vm_inspect(
    ctx: &Ctx,
    r: &dyn Reader,
    plan_path: &Path,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> i32 {
    let p = match load_inspect_plan(plan_path) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(err_out, "vm-inspect: {e}");
            return VM_EXIT_USAGE;
        }
    };
    if p.vm_id.is_empty() || p.adapter_id.is_empty() || p.switch_id.is_empty() {
        let _ = writeln!(
            err_out,
            "vm-inspect: the plan has no VM, adapter or switch ID yet"
        );
        return VM_EXIT_USAGE;
    }

    let mut rep = VmInspectReport {
        vm: p.names.vm.clone(),
        vm_id: p.vm_id.clone(),
        errors: BTreeMap::new(),
        ..VmInspectReport::default()
    };

    match r.read_live(ctx, &p.names, &p.vm_id, &p.switch_id) {
        Ok(l) => rep.live = Some(l),
        Err(e) => {
            rep.errors.insert("live".into(), e);
        }
    }
    match r.read_host_net(ctx, &egress_samples()) {
        Ok(h) => {
            let d = Dynamic {
                host_addrs: host_denies(&h, &p.switch_id),
                on_link: Vec::new(),
                own_ips: Vec::new(),
                tunnels: tunnel_prefixes(&h, &p.switch_id, &static_deny()),
            };
            rep.full_tunnel = full_tunnel(&h, &p.switch_id).1;
            rep.collision = subnet_collision(&h, &p.switch_id, p.subnet).1;
            rep.dynamic = Some(d);
            rep.host_net = Some(h);
        }
        Err(e) => {
            rep.errors.insert("hostNet".into(), e);
        }
    }
    match r.read_network(ctx) {
        Ok(n) => rep.network = Some(n),
        Err(e) => {
            rep.errors.insert("network".into(), e);
        }
    }
    match r.drop_counters(ctx, &p.vm_id, &p.adapter_id) {
        Ok(s) => rep.drops = Some(s),
        Err(e) => {
            rep.errors.insert("drops".into(), e);
        }
    }
    match r.usage(ctx, &p.vm_id) {
        Ok(u) => rep.usage = Some(u),
        Err(e) => {
            rep.errors.insert("usage".into(), e);
        }
    }

    if let (Some(live), Some(dyn_denies)) = (&rep.live, &rep.dynamic) {
        rep.changes = Some(diff(&p, live, dyn_denies));
    }
    rep.notes = vec![
        "The own public IPs are not asked here, so their Deny rows show as extra ACL rows.".into(),
    ];

    match marshal_indent(&rep) {
        Ok(json) => {
            if let Err(e) = writeln!(out, "{json}") {
                let _ = writeln!(err_out, "vm-inspect: {e}");
                return VM_EXIT_FAILED;
            }
        }
        Err(e) => {
            let _ = writeln!(err_out, "vm-inspect: {e}");
            return VM_EXIT_FAILED;
        }
    }

    if !rep.errors.is_empty() {
        return VM_EXIT_FAILED;
    }
    VM_EXIT_OK
}

/// vm_inspect.go:42 `runVMInspectMain`.
pub fn run_vm_inspect_main(plan_path: &Path, out: &mut dyn Write, err_out: &mut dyn Write) -> i32 {
    let ctx = Ctx::background();
    let host = WinHost::new("");
    run_vm_inspect(&ctx, &host, plan_path, out, err_out)
}

/// vm_setup.go:55 `vmSetupMain`.
pub fn vm_setup_main(
    params: &str,
    dir: &str,
    parse_err: Option<&str>,
    on_windows: bool,
    err_out: &mut dyn Write,
) -> i32 {
    if parse_err.is_some() || (params.is_empty() == dir.is_empty()) {
        let _ = writeln!(
            err_out,
            "vm-setup: give exactly one of --vm-setup <params.json> or --vm-remove <data folder>"
        );
        return VM_EXIT_USAGE;
    }
    if !on_windows {
        let _ = writeln!(err_out, "vm-setup: {ERR_UNSUPPORTED}");
        return VM_EXIT_USAGE;
    }
    let ctx = Ctx::background();
    if !params.is_empty() {
        let exe = match std::env::current_exe() {
            Ok(p) => p.display().to_string(),
            Err(e) => {
                let _ = writeln!(err_out, "vm-setup: {e}");
                return VM_EXIT_FAILED;
            }
        };
        return run_vm_setup(
            &ctx,
            params,
            &exe,
            |n| BuildDeps::new(WinHost::new(&n.data_dir), &n.data_dir, n.guard_exe()),
            err_out,
        );
    }
    run_vm_remove(
        &ctx,
        dir,
        |n| RemoveDeps::new(WinHost::new(&n.data_dir), &n.data_dir),
        err_out,
    )
}

/// vm_setup.go:130 `runVMSetup`.
pub fn run_vm_setup<H: Builder>(
    ctx: &Ctx,
    params: &str,
    exe: &str,
    mk: impl FnOnce(&Names) -> BuildDeps<H>,
    err_out: &mut dyn Write,
) -> i32 {
    let clean_exe = win_clean(exe);
    let parent_dir = clean_exe
        .rsplit_once('\\')
        .and_then(|(g, _)| g.rsplit_once('\\'))
        .map(|(d, _)| d)
        .unwrap_or("");
    let Ok(n) = names_for_dir(parent_dir) else {
        let _ = writeln!(
            err_out,
            "vm-setup: run the guard copy from the Secure VM data folder"
        );
        return VM_EXIT_USAGE;
    };
    if !clean_exe.eq_ignore_ascii_case(&n.guard_exe()) {
        let _ = writeln!(
            err_out,
            "vm-setup: run the guard copy from the Secure VM data folder"
        );
        return VM_EXIT_USAGE;
    }
    let dir = Path::new(&n.data_dir);
    run_vm_setup_for(ctx, Path::new(params), &n, dir, mk, err_out)
}

/// vm_setup.go:146 `runVMSetupFor` (testable on every OS with a tempdir `dir`).
pub fn run_vm_setup_for<H: Builder>(
    ctx: &Ctx,
    params: &Path,
    n: &Names,
    dir: &Path,
    mk: impl FnOnce(&Names) -> BuildDeps<H>,
    err_out: &mut dyn Write,
) -> i32 {
    let guard = dir.join("guard");
    let file_name = params.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let parent_ok = params.parent().is_some_and(|p| {
        p == guard
            || p.to_string_lossy()
                .eq_ignore_ascii_case(&guard.to_string_lossy())
    });
    if !parent_ok || !SETUP_PARAMS_NAME.is_match(file_name) {
        let _ = writeln!(
            err_out,
            "vm-setup: the params file must be the bootstrap's temporary copy in {}",
            guard.display()
        );
        return VM_EXIT_USAGE;
    }
    let meta = match std::fs::symlink_metadata(params) {
        Ok(m) => m,
        Err(_) => {
            let _ = writeln!(
                err_out,
                "vm-setup: the params path must exist without links or junctions"
            );
            return VM_EXIT_USAGE;
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        let _ = writeln!(
            err_out,
            "vm-setup: the params path must exist without links or junctions"
        );
        return VM_EXIT_USAGE;
    }
    let raw = match read_capped(params, MAX_PARAMS_BYTES) {
        Ok(b) => b,
        Err(e) => {
            let _ = writeln!(err_out, "vm-setup: {e}");
            return VM_EXIT_USAGE;
        }
    };
    let sp = match parse_setup_params(&raw) {
        Ok(sp) => sp,
        Err(e) => {
            let _ = writeln!(err_out, "vm-setup: {e}");
            return VM_EXIT_USAGE;
        }
    };
    match setup_names(&sp) {
        Ok((names, _, _)) if names == *n => {}
        _ => {
            let _ = writeln!(
                err_out,
                "vm-setup: the params do not identify this Secure VM instance"
            );
            return VM_EXIT_USAGE;
        }
    }

    let mut d = mk(n);
    d.dir = dir.to_path_buf();
    d.exe = n.guard_exe();

    match build_vm(ctx, &d, &sp) {
        Ok(res) => {
            let _ = writeln!(
                err_out,
                "setup done: network={} fence={}",
                res.status.network, res.status.fence
            );
            VM_EXIT_OK
        }
        Err(BuildError::ProofFailed(e)) => {
            let _ = writeln!(err_out, "setup: built, but the proof did not pass: {e}");
            VM_EXIT_PROOF_FAILED
        }
        Err(BuildError::Failed(e)) => {
            let _ = writeln!(err_out, "setup failed: {e}");
            VM_EXIT_FAILED
        }
    }
}

/// vm_setup.go:239 `runVMRemove`.
pub fn run_vm_remove<H: Builder>(
    ctx: &Ctx,
    dir: &str,
    mk: impl FnOnce(&Names) -> RemoveDeps<H>,
    err_out: &mut dyn Write,
) -> i32 {
    let n = match names_for_dir(dir) {
        Ok(n) => n,
        Err(e) => {
            let _ = writeln!(err_out, "vm-remove: {e}");
            return VM_EXIT_USAGE;
        }
    };
    let d = mk(&n);
    let (res, err) = remove_vm(ctx, &d, &n);
    write_remove_result(err_out, &res, err.as_ref().err().map(String::as_str));
    if err.is_err() {
        VM_EXIT_FAILED
    } else {
        VM_EXIT_OK
    }
}

/// vm_setup.go:272 `writeRemoveResult`.
pub fn write_remove_result(w: &mut dyn Write, res: &RemoveResult, err: Option<&str>) {
    if let Some(ref removed) = res.removed {
        for x in removed {
            let _ = writeln!(w, "removed: {x}");
        }
    }
    if let Some(ref kept) = res.kept {
        for x in kept {
            let _ = writeln!(w, "kept: {x}");
        }
    }
    if let Some(ref left) = res.left {
        for x in left {
            let _ = writeln!(w, "left: {x}");
        }
    }
    if let Some(e) = err {
        let _ = writeln!(w, "vm-remove: {e}");
    }
}
