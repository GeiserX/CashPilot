//! The Windows Secure VM engine (B19f):
//! - Instance-keyed Hyper-V names (`internal/winvm/names.go`), default = `CashPilot-VM`
//! - Artifact file-identity journal, directory verification, and mutation lock (`artifacts.rs`)
//! - Guest passwords in the OS keychain (K08)
//! - `--vm-earner-password` (R20)
//! - `--vm-guard` SYSTEM guard engine (R16)
//! - `--vm-setup` and `--vm-remove` elevated roles (R17, R18)
//! - `--vm-inspect` read-only diagnostics role (R19)
//! - App-side `WinVmEngine` implementing `desktop-app`'s `SecureVmEngine` (R01–R11)
#![deny(unsafe_code)]

pub mod artifacts;
pub mod build;
mod capture;
pub mod cli;
pub mod diff;
pub mod elevate;
pub mod engine;
pub mod guard;
pub mod host;
pub mod inspect;
pub mod names;
pub mod passwords;
pub mod proof;
mod runner;
pub mod types;

pub use artifacts::{
    ARTIFACT_LOG_NAME, DIR_MARKER_FILE, DIR_MARKER_PREFIX, MutationLock, artifact_id,
    check_created_directory, check_journaled_file, cleanup_artifacts, finish_artifact_removal,
    lock_mutation, own_as_administrators, read_artifact_records, record_artifact,
    rotate_journaled_log, unknown_data, verify_no_links, write_journaled_atomic,
};
pub use build::{
    BuildDeps, BuildError, BuildResult, ERR_NOT_OWNED, ERR_PROOF_FAILED,
    GUARDIAN_CERTIFICATES_KEPT, MIN_HOST_RAM, RemoveDeps, SETUP_PARAMS_VERSION, SetupParams,
    build_vm, build_vm_for, parse_setup_params, remove_vm, save_plan_file, setup_names,
    setup_names_for,
};
pub use cli::{
    ERR_UNSUPPORTED, Guard, GuardStatus, VM_EXIT_FAILED, VM_EXIT_OK, VM_EXIT_PROOF_FAILED,
    VM_EXIT_USAGE, run_vm_guard, run_vm_guard_main, vm_earner_password_main, vm_guard_main,
};
pub use diff::{
    Action, Inputs, Mode, PROOF_LOCK_TTL, decide, diff, enhanced_session_label, fold_both,
    proof_lock_valid,
};
pub use engine::{HostVerdict, Media, WinVmEngine, windows_cost};
pub use guard::{
    GUARD_INTERVAL, GuardEngine, GuardState, RESUME_GAP, UNDO_TIMEOUT, read_proof_lock,
    write_proof_lock,
};
pub use host::{
    Builder, Guarder, Inventory, KnownIds, OwnedObject, ProofCleanup, Reader, SwitchCreated,
    VmCreated, WimImage, WinHost, adopt, block_firewall_id, default_echo, is_valid_edition,
    matches_recorded_nat, owned_by, pick_image,
};
pub use inspect::{
    VM_INSPECT_TIMEOUT, VM_SETUP_TIMEOUT, VmInspectReport, load_inspect_plan, run_vm_inspect,
    run_vm_inspect_main, run_vm_remove, run_vm_setup, run_vm_setup_for, vm_setup_main,
    write_remove_result,
};
pub use names::{Names, guard_dir, instance_names, lab_names, names_for_dir, product_names};
pub use passwords::{SecureVmPasswords, keyring_user};
pub use proof::{
    Evidence, MANDATORY_STEPS, OPTIONAL_STEPS, PROOF_DOC_VERSION, PROOF_FILE, ProofDoc, StepResult,
    all_mandatory_green_steps, mark_proven, read_proof_doc, verdict, write_proof,
};
pub use types::{
    Acl, Change, CurrentNetwork, DropSample, DropTracker, Dynamic, Egress, EsPolicy, HostNet,
    IfClass, Interface, LiveAdapter, LiveNat, LiveRule, LiveState, Neighbor, NetworkId, OwnIps,
    OwnedDisk, OwnedDvd, PLAN_FILE, PLAN_VERSION, PREFS_FILE, Plan, PlanOptions, PortAcl, Prefix,
    Prefs, Route, STATE_FILE, STATUS_FILE, STATUS_VERSION, Status, Usage, bindings_off, classify,
    default_integration, egress_samples, full_tunnel, gcs_baseline, host_denies, load_plan,
    load_prefs, network_ok, new_plan, normalize_mac, null_as_empty, parse_prefs, parse_status,
    pick_subnet, port_acl_digest, read_status, static_deny, subnet_collision, tunnel_prefixes,
    write_status,
};

/// The product entry for `--vm-earner-password`: Go's `vmEarnerPasswordMain`
/// with the OS keychain and the default instance.
pub fn vm_earner_password_product(bad_args: bool) -> i32 {
    let kc = cashpilot_desktop_app::traits::keychain::OsKeychainEngine;
    let id = cashpilot_securevm_core::InstanceId::DEFAULT;
    vm_earner_password_main(
        bad_args,
        cfg!(windows),
        || SecureVmPasswords::new(&kc, &id).get(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}
