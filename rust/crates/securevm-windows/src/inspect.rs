//! Command-line entry points for `--vm-setup` (R17), `--vm-remove` (R18),
//! and `--vm-inspect` (R19), ported from Go `vm_setup.go` and `vm_inspect.go`.

use crate::artifacts::own_as_administrators;
use crate::artifacts::{check_created_directory, check_journaled_file, check_journaled_id};
use crate::artifacts::{handle_id, open_file, open_log, remove_journaled, setup_access};
use crate::build::{
    BuildDeps, BuildError, MAX_PARAMS_BYTES, RemoveDeps, build_vm_for, parse_setup_params,
    remove_vm, removed_everything, setup_names_for,
};
use crate::cli::{
    ERR_UNSUPPORTED, VM_EXIT_FAILED, VM_EXIT_OK, VM_EXIT_PARTIAL, VM_EXIT_PROOF_FAILED,
    VM_EXIT_USAGE, interrupt_ctx,
};
use crate::diff::diff;
use crate::engine::{FileMark, file_mark};
use crate::host::{Builder, Reader, WinHost};
use crate::names::{Names, names_for_dir, win_clean};
use crate::proof::{PROOF_FILE, read_proof_doc};
use crate::types::{
    Change, CurrentNetwork, DropSample, Dynamic, HostNet, LiveState, Plan, Usage, egress_samples,
    full_tunnel, host_denies, load_plan, read_capped, read_open, static_deny, subnet_collision,
    tunnel_prefixes,
};
use cashpilot_securevm_core::gojson::marshal_indent;
use cashpilot_securevm_core::types::RemoveResult;
use cashpilot_securevm_core::{Ctx, GoTime};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

/// vm_setup.go:40 `vmSetupTimeout` (4 hours).
pub const VM_SETUP_TIMEOUT: Duration = Duration::from_secs(4 * 3600);
/// vm_inspect.go:20 `vmInspectTimeout` (3 minutes).
pub const VM_INSPECT_TIMEOUT: Duration = Duration::from_secs(3 * 60);

/// vm_setup.go:47,52 log file names.
pub const SETUP_LOG_FILE: &str = "setup.log";
pub const REMOVE_LOG_FILE: &str = "remove.log";
/// The last line of a report in `remove.log`. Without it the report is cut.
pub const REMOVE_REPORT_END: &str = "remove: end of report";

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
            // Go vm_inspect.go:74-77 leaves OnLink and OwnIPs nil (JSON null).
            let hd = host_denies(&h, &p.switch_id);
            let tun = tunnel_prefixes(&h, &p.switch_id, &static_deny());
            let d = Dynamic {
                host_addrs: (!hd.is_empty()).then_some(hd),
                on_link: None,
                own_ips: None,
                tunnels: (!tun.is_empty()).then_some(tun),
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

/// vm_inspect.go:42 `runVMInspectMain` (with 3-minute timeout matching Go).
pub fn run_vm_inspect_main(plan_path: &Path, out: &mut dyn Write, err_out: &mut dyn Write) -> i32 {
    let ctx = Ctx::background().with_timeout(VM_INSPECT_TIMEOUT);
    let host = WinHost::new("");
    run_vm_inspect(&ctx, &host, plan_path, out, err_out)
}

/// vm_setup.go:55 `vmSetupMain` (with 4-hour setup timeout and directory verification).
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
    if let Err(e) = own_as_administrators() {
        let _ = writeln!(err_out, "vm-setup: {e}");
        return VM_EXIT_FAILED;
    }
    let ctx = interrupt_ctx();
    if !params.is_empty() {
        let exe = match std::env::current_exe() {
            Ok(p) => p.display().to_string(),
            Err(e) => {
                let _ = writeln!(err_out, "vm-setup: {e}");
                return VM_EXIT_FAILED;
            }
        };
        let setup_ctx = ctx.with_timeout(VM_SETUP_TIMEOUT);
        return run_vm_setup(
            &setup_ctx,
            params,
            &exe,
            |n| BuildDeps::new(WinHost::new(&n.data_dir), &n.data_dir, n.guard_exe()),
            err_out,
        );
    }
    let n = match names_for_dir(dir) {
        Ok(n) => n,
        Err(e) => {
            let _ = writeln!(err_out, "vm-remove: {e}");
            return VM_EXIT_USAGE;
        }
    };
    if let Err(e) = check_created_directory(Path::new(&n.data_dir)) {
        let _ = writeln!(err_out, "vm-remove: {e}");
        return VM_EXIT_USAGE;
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

/// vm_setup.go:146 `runVMSetupFor` (verifies directory identity, full path ancestry
/// without symlinks/junctions, journaled params file identity, and writes `setup.log`).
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
    let exe = guard.join("CashPilot-guard.exe");
    if setup_access(guard.as_path())
        .and_then(|_| setup_access(params))
        .and_then(|_| setup_access(&exe))
        .is_err()
    {
        let _ = writeln!(
            err_out,
            "vm-setup: the params file and the guard copy must exist without links or junctions, for administrators only"
        );
        return VM_EXIT_USAGE;
    }
    if let Err(e) = check_created_directory(dir) {
        let _ = writeln!(err_out, "vm-setup: {e}");
        return VM_EXIT_USAGE;
    }
    if let Err(e) = check_journaled_file(dir, &exe) {
        let _ = writeln!(err_out, "vm-setup: {e}");
        return VM_EXIT_USAGE;
    }
    // The file that is read is the recorded one.
    let raw = open_file(params, false)
        .map_err(|e| e.to_string())
        .and_then(|f| {
            let id = handle_id(&f).map_err(|e| e.to_string())?;
            check_journaled_id(dir, params, &id)?;
            read_open(&f, MAX_PARAMS_BYTES).map_err(|e| e.to_string())
        });
    let raw = match raw {
        Ok(b) => b,
        Err(e) => {
            let _ = writeln!(err_out, "vm-setup: {e}");
            return VM_EXIT_USAGE;
        }
    };
    // It holds the guest passwords, and nothing reads it again.
    if let Err(e) = remove_journaled(dir, &format!("guard/{file_name}")) {
        let _ = writeln!(err_out, "vm-setup: the params file stays: {e}");
    }
    let sp = match parse_setup_params(&raw) {
        Ok(sp) => sp,
        Err(e) => {
            let _ = writeln!(err_out, "vm-setup: {e}");
            return VM_EXIT_USAGE;
        }
    };
    match setup_names_for(&sp, n.clone()) {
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
    let setup_log_path = dir.join(SETUP_LOG_FILE);
    d.logf = Some(Box::new(move |msg: &str| {
        append_log_line(&setup_log_path, msg);
    }));

    let built = file_mark(&dir.join(PROOF_FILE))
        .map_err(|e| BuildError::Failed(format!("the earlier proof cannot be read: {e}")))
        .and_then(|before| {
            let res = build_vm_for(ctx, &d, &sp, n.clone())?;
            let at = res.plan.as_ref().map(|p| p.proved_at);
            check_saved_proof(dir, before.as_ref(), at).map_err(BuildError::Failed)?;
            Ok(res)
        });
    match built {
        Ok(res) => {
            let line = format!(
                "setup done: network={} fence={}",
                res.status.network, res.status.fence
            );
            append_log_line(&dir.join(SETUP_LOG_FILE), &line);
            let _ = writeln!(err_out, "{line}");
            VM_EXIT_OK
        }
        Err(BuildError::ProofFailed(e)) => {
            let line = format!("setup: built, but the proof did not pass: {e}");
            append_log_line(&dir.join(SETUP_LOG_FILE), &line);
            let _ = writeln!(err_out, "{line}");
            VM_EXIT_PROOF_FAILED
        }
        Err(BuildError::Failed(e)) => {
            let line = format!("setup failed: {e}");
            append_log_line(&dir.join(SETUP_LOG_FILE), &line);
            let _ = writeln!(err_out, "{line}");
            VM_EXIT_FAILED
        }
    }
}

/// Exit code 0 promises that `proof.json` holds the green proof of this run:
/// a file that was not there before, with the time this run proved the VM.
fn check_saved_proof(
    dir: &Path,
    before: Option<&FileMark>,
    proved_at: Option<GoTime>,
) -> Result<(), String> {
    let path = dir.join(PROOF_FILE);
    let new = file_mark(&path)?;
    let doc = read_proof_doc(&path)?;
    if new.as_ref() == before || !doc.green || Some(doc.at) != proved_at {
        return Err("the proof passed, but it could not be saved; run it again".into());
    }
    Ok(())
}

#[test]
fn the_mark_of_an_unfinished_repair_is_never_its_result() {
    use crate::proof::{StepResult, all_mandatory_green_steps, write_proof};
    let dir = crate::artifacts::test_dir();
    let path = dir.path().join(PROOF_FILE);
    let at = |s| GoTime::parse(s).unwrap();
    let (old, new) = (at("2026-12-20T10:00:00Z"), at("2026-12-21T10:00:00Z"));
    let write = |at, steps: &[StepResult], why| write_proof(dir.path(), at, steps, why).unwrap();
    let steps = all_mandatory_green_steps();
    write(old, &steps, None);
    let before = file_mark(&path).unwrap();
    let check = || check_saved_proof(dir.path(), before.as_ref(), Some(new));
    assert!(check().is_err(), "the earlier proof");
    // It is a new file with this run's time, but it is red.
    write(new, &[], Some(crate::build::REPAIR_NOT_FINISHED));
    assert_ne!(file_mark(&path).unwrap(), before);
    assert!(check().is_err(), "the mark");
    write(new, &steps, None);
    check().unwrap();
    // A green proof of another run is not this one's.
    write(old, &steps, None);
    assert!(check().is_err(), "another time");
}

/// vm_setup.go:239 `runVMRemove`: wires `d.finish` to append `remove.log`
/// unless everything is gone. [`VM_EXIT_OK`] says that everything is gone, and
/// [`VM_EXIT_PARTIAL`] that the removal ended without confirming it.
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
    let mut d = mk(&n);
    let log_dir = d.dir.clone();
    if d.finish.is_none() {
        d.finish = Some(Box::new(move |res: &RemoveResult, err: Option<&str>| {
            let path = log_dir.join(REMOVE_LOG_FILE);
            if let Ok(mut f) = open_log(&path) {
                let ts = chrono::Utc::now().format("%Y/%m/%d %H:%M:%S");
                let mut report = format!("{ts} remove:\n").into_bytes();
                write_remove_result(&mut report, res, err);
                let _ = writeln!(report, "{REMOVE_REPORT_END}");
                let _ = f.write_all(&report);
            }
        }));
    }
    let (res, err) = remove_vm(ctx, &d, &n);
    write_remove_result(err_out, &res, err.as_ref().err().map(String::as_str));
    if err.is_err() {
        VM_EXIT_FAILED
    } else if removed_everything(&res) {
        VM_EXIT_OK
    } else {
        VM_EXIT_PARTIAL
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

fn append_log_line(path: &Path, msg: &str) {
    if let Ok(mut f) = open_log(path) {
        let ts = chrono::Utc::now().format("%Y/%m/%d %H:%M:%S");
        let _ = writeln!(f, "{ts} {msg}");
    }
}
