//! Go `9aeb83bc` parity tests and Blocker 1–8 regression tests for
//! `securevm-windows` (DESKTOP.md rows R16–R19, plus `WinVmEngine` R01/R03/R09–R11).

use cashpilot_desktop_app::securevm::{Placement, SecureVmBindings, SecureVmEngine};
use cashpilot_desktop_app::traits::FakeKeychain;
use cashpilot_desktop_app::traits::keychain::{Keychain, KeychainError};
use cashpilot_desktop_runtime::keychain::Secret;
use cashpilot_securevm_core::types::{FENCE_UNKNOWN, NET_UNKNOWN};
use cashpilot_securevm_core::{Clock, Ctx, CtxError, FakeClock, GoTime, InstanceId};
use cashpilot_securevm_windows::artifacts::{
    check_created_directory, check_journaled_file, lock_mutation, record_artifact,
};
use cashpilot_securevm_windows::build::{
    BuildDeps, RemoveDeps, SETUP_PARAMS_VERSION, SetupParams, build_vm, parse_setup_params,
    remove_vm, save_plan_file,
};
use cashpilot_securevm_windows::cli::{
    VM_EXIT_FAILED, VM_EXIT_OK, VM_EXIT_PARTIAL, VM_EXIT_PROOF_FAILED, VM_EXIT_USAGE, run_vm_guard,
};
use cashpilot_securevm_windows::diff::{Inputs, Mode, decide, diff, enhanced_session_label};
use cashpilot_securevm_windows::elevate::{RoleError, RoleLauncher, SecureVmStub, action_from_env};
use cashpilot_securevm_windows::engine::{HostVerdict, Roles, WinVmEngine};
use cashpilot_securevm_windows::guard::{GuardEngine, read_proof_lock, write_proof_lock};
use cashpilot_securevm_windows::host::{
    Builder, Guarder, GuestScript, Inventory, KnownIds, OwnedObject, ProofCleanup, Reader,
    SwitchCreated, VmCreated, WimImage, adopt, block_firewall_id, default_echo, owned_by,
    pick_image,
};
use cashpilot_securevm_windows::inspect::{
    RECEIPT_FILE, REMOVE_LOG_FILE, Receipt, SETUP_LOG_FILE, VM_INSPECT_TIMEOUT, VM_SETUP_TIMEOUT,
    VmInspectReport, run_vm_inspect, run_vm_remove, run_vm_setup, run_vm_setup_for, vm_setup_main,
};
use cashpilot_securevm_windows::names::{Names, instance_names, product_names};
use cashpilot_securevm_windows::passwords::SecureVmPasswords;
use cashpilot_securevm_windows::proof::{
    PROOF_FILE, StepResult, all_mandatory_green_steps, read_proof_doc, verdict, write_proof,
};
use cashpilot_securevm_windows::types::{
    Acl, CurrentNetwork, DropSample, DropTracker, Dynamic, Egress, EsPolicy, FENCE_CUT, FENCE_HELD,
    FENCE_REPROVE, FENCE_UNPROVEN, HostNet, Interface, LiveAdapter, LiveNat, LiveRule, LiveState,
    NET_CONNECTED, NET_DISCONNECTED, NETWORK_METERED, NETWORK_UNAPPROVED, Neighbor, NetworkId,
    OwnIps, OwnedDisk, PLAN_FILE, PREFS_FILE, Plan, PlanOptions, PortAcl, Prefix, Prefs, Route,
    STATUS_FILE, Usage, egress_samples, full_tunnel, host_denies, load_plan, load_prefs,
    network_ok, new_plan, normalize_mac, parse_prefs, parse_status, pick_subnet, read_status,
    subnet_collision,
};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Duration;

const TEST_VM_ID: &str = "11111111-2222-3333-4444-555555555555";
const TEST_ADAPTER_ID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const TEST_SWITCH_ID: &str = "99999999-8888-7777-6666-555555555555";
const TEST_OWNER: &str = "0123456789abcdef0123456789abcdef";
const TEST_USER_SID: &str = "S-1-5-21-1000-2000-3000-1001";

/// 16+ printable ASCII chars with no spaces (Go `answer.go:51-60`).
fn synthetic_pw(tag: &str) -> String {
    format!("TestOnly-{tag}-9999-Pw!")
}

fn synthetic_key() -> String {
    ["AAAAA", "BBBBB", "CCCCC", "DDDDD", "EEEEE"].join("-")
}

fn sample_plan() -> Plan {
    let opts = PlanOptions {
        names: product_names(),
        guest_memory: 0,
        subnet: Some(Prefix::must("172.31.250.0/29")),
        host_vnic_mac: "00-15-5D-AA-BB-CC".into(),
        guest_mac: "00-15-5D-11-22-33".into(),
        enhanced_session: Some(EsPolicy::Off),
        extra_exits: Vec::new(),
    };
    let mut p = new_plan(opts, None).unwrap();
    p.vm_id = TEST_VM_ID.into();
    p.adapter_id = TEST_ADAPTER_ID.into();
    p.switch_id = TEST_SWITCH_ID.into();
    p.owner = TEST_OWNER.into();
    p.guard_task_id = p.names.guard_task.clone();
    p.nat_id = "nat-id-1".into();
    p.firewall_identity = "a".repeat(64);
    p.host_build = "26100.2033".into();
    p.proved_at = GoTime::parse("2026-12-20T10:00:00Z").unwrap();
    p
}

fn clean_host_net() -> HostNet {
    let eth = Interface {
        if_index: 5,
        if_type: 6,
        hardware_interface: true,
        connector_present: true,
        description: "Ethernet".into(),
        ..Interface::default()
    };
    let ours = Interface {
        if_index: 12,
        if_type: 6,
        component_id: "vms_mp".into(),
        vm_switch_id: TEST_SWITCH_ID.into(),
        switch_type: "Internal".into(),
        description: "vEthernet (CashPilot-VM)".into(),
        ..Interface::default()
    };
    let egress = egress_samples()
        .into_iter()
        .map(|dest| Egress { dest, if_index: 5 })
        .collect();
    HostNet {
        interfaces: vec![eth, ours],
        routes: vec![Route {
            prefix: Prefix::must("192.168.1.0/24"),
            if_index: 5,
            next_hop: None,
            metric: 10,
        }],
        egress,
        addrs: vec![
            Prefix::must("192.168.1.50/24"),
            Prefix::must("172.31.250.1/29"),
        ],
    }
}

fn clean_live(p: &Plan, dyn_d: &Dynamic, connected: bool) -> LiveState {
    LiveState {
        vm_exists: true,
        vm_state: "Running".into(),
        adapters: vec![LiveAdapter {
            id: p.adapter_id.clone(),
            switch_id: if connected {
                p.switch_id.clone()
            } else {
                String::new()
            },
            mac: p.guest_mac.clone(),
        }],
        acls: p.want_acls(dyn_d),
        port_acls: Some(p.port_acls.clone()),
        ext_acls: 0,
        dhcp_guard: true,
        router_guard: true,
        mac_spoofing: false,
        static_mac: p.guest_mac.clone(),
        proc_count: 2,
        proc_max: 75,
        proc_weight: 50,
        expose_virt: false,
        memory_bytes: p.memory_bytes,
        dynamic_memory: false,
        checkpoints: "Disabled".into(),
        auto_start: "Nothing".into(),
        integration: p.integration.clone(),
        dvds: 0,
        disks: 1,
        passthrough: Vec::new(),
        switch_type: "Internal".into(),
        switch_ports: if connected { 1 } else { 0 },
        management_dhcp: false,
        management_adapter_id: p.management_adapter_id.clone(),
        vnic_if_index: 12,
        vnic_mac: p.host_vnic_mac.clone(),
        bindings: p.bindings_off.iter().map(|c| (c.clone(), false)).collect(),
        protocols_on: vec!["ms_tcpip".into()],
        nats: vec![LiveNat {
            id: p.nat_id.clone(),
            name: p.names.nat.clone(),
            prefix: p.subnet,
        }],
        firewall: vec![LiveRule {
            identity: p.firewall_identity.clone(),
            direction: "Inbound".into(),
            action: "Block".into(),
            enabled: true,
            if_index: 12,
        }],
        host_neighbor: Some(Neighbor {
            ip: p.guest_ip,
            mac: p.guest_mac.clone(),
            state: "Permanent".into(),
        }),
        enhanced_session: false,
        gcs: Some(p.gcs_baseline.clone()),
        host_build: p.host_build.clone(),
    }
}

struct FakeHvState {
    live: Result<LiveState, String>,
    host_net: Result<HostNet, String>,
    network: Result<CurrentNetwork, String>,
    drops: Result<DropSample, String>,
    usage: Result<Usage, String>,
    inventory: Result<Inventory, String>,
    proof_steps: Vec<StepResult>,
    events: Vec<&'static str>,
    runner_error: bool,
    /// What the proof finds at this path, before it takes the path over.
    proof_file: Option<std::path::PathBuf>,
    proof_before: Vec<u8>,
    /// The proof file, and whether it was green at each disconnect.
    saved_proof: Option<std::path::PathBuf>,
    green_at_disconnect: Vec<bool>,
    fail_remove_vm: Option<String>,
    capture: bool,
    disk_left: Vec<String>,
    removed_rows: Vec<PortAcl>,
    add_calls: usize,
    #[cfg(unix)]
    answer_mode: u32,
    fail_connect: Option<String>,
    fail_starts: Vec<String>,
    fail_disconnect: Option<String>,
    fail_add_acls: Option<String>,
    fail_start_guard_task: Option<String>,
    disconnects: usize,
    connects: usize,
    starts: usize,
    answer_isos_written: usize,
    boot_keys_called: usize,
    remove_acl_calls: usize,
    unregistered_task: bool,
    removed_vm: bool,
    removed_switch: bool,
    removed_nat: bool,
    removed_firewall: bool,
    /// The data folder, for the record that a script writes when it makes an object.
    journal: Option<std::path::PathBuf>,
    /// The object after whose creation nothing can be saved in the plan.
    unsaved: Option<&'static str>,
    /// An ACL batch that fails after its rows were made.
    fail_after_acls: bool,
    /// What was removed by its exact identity.
    taken_back: Vec<String>,
}
impl FakeHvState {
    fn made(&mut self, kind: &'static str, owner: &str, id: &str) {
        let Some(dir) = &self.journal else { return };
        append_record(dir, &format!("made\\{owner}\\{kind}"), id);
        if self.unsaved.take_if(|k| *k == kind).is_some() {
            swap_file(dir, PLAN_FILE);
        }
    }
}
/// A record as the scripts write it.
fn append_record(dir: &std::path::Path, path: &str, id: &str) {
    use std::io::Write;
    let root = cashpilot_securevm_windows::artifact_id(dir).unwrap();
    let line = serde_json::json!({"root":root,"path":path,"id":id});
    let log = dir.join(cashpilot_securevm_windows::ARTIFACT_LOG_NAME);
    let mut log = std::fs::OpenOptions::new().append(true).open(log).unwrap();
    writeln!(log, "{line}").unwrap();
}
/// Puts a file without a record in place of `name`, which then cannot be written.
/// The second call puts the first file back.
fn swap_file(dir: &std::path::Path, name: &str) {
    let (file, kept) = (dir.join(name), dir.join("kept"));
    if kept.exists() {
        std::fs::rename(&kept, &file).unwrap();
    } else {
        std::fs::rename(&file, &kept).unwrap();
        std::fs::copy(&kept, &file).unwrap();
    }
}

struct FakeHv(Mutex<FakeHvState>);

impl FakeHv {
    fn clean(p: &Plan, own_ip: IpAddr) -> Self {
        let h = clean_host_net();
        let dyn_d = Dynamic::from_vecs(
            host_denies(&h, &p.switch_id),
            Vec::new(),
            vec![Prefix::new(own_ip, 32).unwrap()],
            Vec::new(),
        );
        let live = clean_live(p, &dyn_d, true);
        let inv = Inventory {
            vms: vec![OwnedObject {
                id: p.vm_id.clone(),
                owner: p.owner.clone(),
                ports: Vec::new(),
            }],
            switches: vec![OwnedObject {
                id: p.switch_id.clone(),
                owner: p.owner.clone(),
                ports: vec![p.vm_id.clone()],
            }],
            nats: vec![LiveNat {
                id: p.nat_id.clone(),
                name: p.names.nat.clone(),
                prefix: p.subnet,
            }],
            firewall: vec![OwnedObject {
                id: block_firewall_id(&p.names, &p.owner),
                owner: p.owner.clone(),
                ports: Vec::new(),
            }],
            task: Some(OwnedObject {
                id: p.guard_task_id.clone(),
                owner: p.owner.clone(),
                ports: Vec::new(),
            }),
            host_build: p.host_build.clone(),
            installed_ram: 16 << 30,
            free_ram: 9 << 30,
            gcs: Some(vec![]),
            ..Inventory::default()
        };
        Self(Mutex::new(FakeHvState {
            live: Ok(live),
            host_net: Ok(h),
            network: Ok(CurrentNetwork {
                id: NetworkId {
                    gateway_mac: "AA-BB-CC-DD-EE-01".into(),
                    profile_id: "{11111111-1111-1111-1111-111111111111}".into(),
                },
                metered: false,
            }),
            drops: Ok(DropSample {
                out: 5,
                in_drops: 2,
                source: "wmi".into(),
            }),
            usage: Ok(Usage {
                cpu_percent: 4,
                memory_bytes: p.memory_bytes,
                uptime_seconds: 120,
                disk_bytes: 1024,
                bytes_sent: Some(4096),
            }),
            inventory: Ok(inv),
            proof_steps: all_mandatory_green_steps(),
            events: vec![],
            runner_error: false,
            proof_file: None,
            proof_before: vec![],
            saved_proof: None,
            green_at_disconnect: vec![],
            fail_remove_vm: None,
            capture: false,
            disk_left: vec![],
            removed_rows: vec![],
            add_calls: 0,
            #[cfg(unix)]
            answer_mode: 0,
            fail_connect: None,
            fail_starts: vec![],
            fail_disconnect: None,
            fail_add_acls: None,
            fail_start_guard_task: None,
            disconnects: 0,
            connects: 0,
            starts: 0,
            answer_isos_written: 0,
            boot_keys_called: 0,
            remove_acl_calls: 0,
            unregistered_task: false,
            removed_vm: false,
            removed_switch: false,
            removed_nat: false,
            removed_firewall: false,
            journal: None,
            unsaved: None,
            fail_after_acls: false,
            taken_back: vec![],
        }))
    }
}

impl Reader for FakeHv {
    fn read_live(&self, _: &Ctx, _: &Names, _: &str, _: &str) -> Result<LiveState, String> {
        self.0.lock().unwrap().live.clone()
    }
    fn read_host_net(&self, _: &Ctx, _: &[IpAddr]) -> Result<HostNet, String> {
        self.0.lock().unwrap().host_net.clone()
    }
    fn read_network(&self, _: &Ctx) -> Result<CurrentNetwork, String> {
        self.0.lock().unwrap().network.clone()
    }
    fn drop_counters(&self, _: &Ctx, _: &str, _: &str) -> Result<DropSample, String> {
        self.0.lock().unwrap().drops.clone()
    }
    fn usage(&self, _: &Ctx, _: &str) -> Result<Usage, String> {
        self.0.lock().unwrap().usage.clone()
    }
    fn inventory(&self, _: &Ctx, _: &Names, _: &KnownIds, _: &str) -> Result<Inventory, String> {
        self.0.lock().unwrap().inventory.clone()
    }
}

impl Guarder for FakeHv {
    fn disconnect(&self, _: &Ctx, _: &str, _: &str, _: &str) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.events.push("disconnect");
        s.disconnects += 1;
        if let Some(path) = &s.saved_proof {
            let green = read_proof_doc(path).unwrap().green;
            s.green_at_disconnect.push(green);
        }
        if let Some(ref e) = s.fail_disconnect {
            return Err(e.clone());
        }
        if let Ok(ref mut l) = s.live {
            if let Some(a) = l.adapters.first_mut() {
                a.switch_id.clear();
            }
            l.switch_ports = 0;
        }
        Ok(())
    }
    fn connect(&self, _: &Ctx, _: &str, sw: &str, _: &str, _: &str) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.connects += 1;
        if let Some(ref e) = s.fail_connect {
            return Err(e.clone());
        }
        if let Ok(ref mut l) = s.live {
            if let Some(a) = l.adapters.first_mut() {
                a.switch_id = sw.to_owned();
            }
            l.switch_ports = 1;
        }
        Ok(())
    }
    fn start(&self, _: &Ctx, _: &str, _: &str) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.starts += 1;
        if let Some(e) = s.fail_starts.pop() {
            return Err(e);
        }
        if let Ok(ref mut l) = s.live {
            l.vm_state = "Running".into();
        }
        Ok(())
    }
    fn add_port_acls(
        &self,
        _: &Ctx,
        p: &Plan,
        action: &str,
        ps: &[Prefix],
    ) -> Result<Vec<PortAcl>, String> {
        let mut s = self.0.lock().unwrap();
        s.add_calls += 1;
        if let Some(ref e) = s.fail_add_acls {
            return Err(e.clone());
        }
        let rows: Vec<PortAcl> = ps
            .iter()
            .flat_map(|pr| [1, 2].map(|direction| (pr, direction)))
            .enumerate()
            .map(|(i, (pr, direction))| PortAcl {
                id: format!("acl-{i}"),
                name: format!("{}-{i}", p.owner),
                direction,
                action: 2,
                applicability: 2,
                acl_type: if pr.is_v4() { 2 } else { 3 },
                local: String::new(),
                local_bits: 0,
                remote: pr.addr().to_string(),
                remote_bits: pr.bits(),
            })
            .collect();
        if let Ok(ref mut l) = s.live {
            for &pr in ps {
                l.acls.retain(|a| a.remote != pr);
                l.acls.push(Acl {
                    action: action.to_owned(),
                    direction: "Both".into(),
                    remote: pr,
                });
            }
            if let Some(ref mut pa) = l.port_acls {
                pa.extend(rows.iter().cloned());
            }
        }
        s.made("acl", &p.owner, &serde_json::to_string(&rows).unwrap());
        if std::mem::take(&mut s.fail_after_acls) {
            return Err("the batch failed".into());
        }
        Ok(rows)
    }
    fn remove_port_acls(&self, _: &Ctx, _: &Plan, rows: &[PortAcl]) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.removed_rows.extend_from_slice(rows);
        s.remove_acl_calls += 1;
        if let Ok(ref mut l) = s.live {
            for r in rows {
                if let Some(pr) = r.prefix() {
                    l.acls.retain(|a| a.remote.masked() != pr);
                }
            }
        }
        Ok(())
    }
}

impl Builder for FakeHv {
    fn ensure_switch(
        &self,
        _: &Ctx,
        _: &Names,
        _: Prefix,
        owner: &str,
        _: &str,
        id: &str,
        _: &str,
    ) -> Result<SwitchCreated, String> {
        let mut s = self.0.lock().unwrap();
        if id.is_empty() {
            s.inventory.as_mut().unwrap().switches = vec![OwnedObject {
                id: TEST_SWITCH_ID.into(),
                owner: owner.into(),
                ..Default::default()
            }];
            s.made("switch", owner, TEST_SWITCH_ID);
        }
        Ok(SwitchCreated {
            id: TEST_SWITCH_ID.into(),
            management_adapter_id: "mgmt-1".into(),
            assigned_mac: "00155DAABBCC".into(),
            vnic_if_index: 12,
        })
    }
    fn ensure_nat(
        &self,
        _: &Ctx,
        n: &Names,
        prefix: Prefix,
        owner: &str,
        id: &str,
    ) -> Result<String, String> {
        let mut s = self.0.lock().unwrap();
        if id.is_empty() {
            s.inventory.as_mut().unwrap().nats = vec![LiveNat {
                id: "nat-id-1".into(),
                name: n.nat.clone(),
                prefix,
            }];
            s.made("nat", owner, "nat-id-1");
        }
        Ok("nat-id-1".into())
    }
    fn create_vm(
        &self,
        _: &Ctx,
        plan: &Plan,
        iso: &str,
        answer: &str,
    ) -> Result<VmCreated, String> {
        let mut s = self.0.lock().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            s.answer_mode = std::fs::metadata(answer).unwrap().permissions().mode() & 0o777;
        }
        let mut p = plan.clone();
        p.vm_id = TEST_VM_ID.into();
        p.adapter_id = TEST_ADAPTER_ID.into();
        let mut live = clean_live(&p, &Dynamic::default(), false);
        live.acls.clear();
        live.vm_state = "Off".into();
        live.dvds = 2;
        s.live = Ok(live);
        s.inventory.as_mut().unwrap().vms = vec![OwnedObject {
            id: p.vm_id,
            owner: p.owner,
            ..Default::default()
        }];
        let disk = OwnedDisk {
            path: r"C:\ProgramData\CashPilot\vm\disk.vhdx".into(),
            id: "0".repeat(48),
            folder_id: String::new(),
        };
        let vm =
            serde_json::json!({"vmId":TEST_VM_ID,"adapterId":TEST_ADAPTER_ID,"diskId":disk.id});
        let record = serde_json::to_string(&disk).unwrap();
        s.made("disk", &plan.owner, &record);
        s.made("vm", &plan.owner, &vm.to_string());
        Ok(VmCreated {
            vm_id: TEST_VM_ID.into(),
            adapter_id: TEST_ADAPTER_ID.into(),
            disk,
            dvds: [iso, answer]
                .into_iter()
                .enumerate()
                .map(|(i, path)| cashpilot_securevm_windows::OwnedDvd {
                    id: i.to_string(),
                    path: path.into(),
                })
                .collect(),
        })
    }
    fn set_integration(
        &self,
        _: &Ctx,
        _: &str,
        _: &str,
        _: &BTreeMap<String, bool>,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_bindings(&self, _: &Ctx, p: &Plan, _: i32) -> Result<BTreeMap<String, bool>, String> {
        self.0
            .lock()
            .unwrap()
            .live
            .as_mut()
            .unwrap()
            .management_adapter_id = p.management_adapter_id.clone();
        Ok(p.bindings_off.iter().map(|c| (c.clone(), false)).collect())
    }
    fn ensure_firewall(&self, _: &Ctx, p: &Plan, _: i32) -> Result<String, String> {
        let mut s = self.0.lock().unwrap();
        if p.firewall_identity.is_empty() {
            s.inventory.as_mut().unwrap().firewall = vec![OwnedObject {
                id: block_firewall_id(&p.names, &p.owner),
                owner: p.owner.clone(),
                ..Default::default()
            }];
            s.made("firewall", &p.owner, &"a".repeat(64));
        }
        Ok("a".repeat(64))
    }
    fn set_host_neighbor(
        &self,
        _: &Ctx,
        _: i32,
        _: &str,
        _: &str,
        _: &str,
        _: IpAddr,
        _: &str,
    ) -> Result<(), String> {
        Ok(())
    }
    fn ensure_guardian(&self, _: &Ctx, owner: &str) -> Result<String, String> {
        let mut s = self.0.lock().unwrap();
        if s.journal.is_some() {
            let inv = s.inventory.as_mut().unwrap();
            inv.guardian_id = "b".repeat(64);
            if std::mem::replace(&mut inv.guardian, true) {
                return Ok(String::new());
            }
        }
        s.made("guardian", owner, &"b".repeat(64));
        Ok("b".repeat(64))
    }
    fn add_hyperv_admin(&self, _: &Ctx, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    fn write_answer_iso(&self, _: &Ctx, path: &str, xml: &[u8]) -> Result<(), String> {
        let xml = std::str::from_utf8(xml).unwrap();
        assert!(
            !xml.contains("{{")
                && xml.contains("cpadmin")
                && xml.contains("/IMAGE/INDEX")
                && !xml.contains(&synthetic_pw("admin"))
        );
        let root = std::path::Path::new(path).parent().unwrap();
        std::fs::write(path, b"ISO").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        record_artifact(root, "answer.iso")?;
        self.0.lock().unwrap().answer_isos_written += 1;
        Ok(())
    }
    fn boot_keys(&self, _: &Ctx, _: &str, _: &str) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.events.push("boot keys");
        s.live.as_mut().unwrap().vm_state = "Running".into();
        s.boot_keys_called += 1;
        Ok(())
    }
    fn eject_dvds(
        &self,
        _: &Ctx,
        _: &str,
        _: &str,
        dvds: &[cashpilot_securevm_windows::OwnedDvd],
    ) -> Result<(), String> {
        assert_eq!(dvds.len(), 2);
        let mut s = self.0.lock().unwrap();
        s.live.as_mut().unwrap().dvds = 0;
        s.events.push("eject");
        Ok(())
    }
    fn register_guard_task(&self, _: &Ctx, _: &Names, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn start_guard_task(&self, ctx: &Ctx, _: &Names, _: &str) -> Result<(), String> {
        assert!(ctx.err().is_none());
        let mut s = self.0.lock().unwrap();
        s.events.push("task");
        if let Some(e) = s.fail_start_guard_task.clone() {
            s.fail_disconnect = Some("rollback failed".into());
            return Err(e);
        }
        Ok(())
    }
    fn guest(
        &self,
        _: &Ctx,
        _: &Plan,
        _: &str,
        script: GuestScript,
        _: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.0.lock().unwrap().events.push(match script {
            GuestScript::Ping => "ping",
            GuestScript::FirstSession => "provision",
            _ => panic!(),
        });
        Ok(serde_json::json!({"ok":true,"pantherLeft":[]}))
    }
    fn echo(&self) -> cashpilot_securevm_windows::guard::EchoFn {
        Box::new(|_| vec!["203.0.113.10".parse().unwrap()])
    }
    fn run_proof(
        &self,
        ctx: &Ctx,
        _: &mut Plan,
        _: &str,
        _: &HostNet,
        _: &[IpAddr],
        steps: &mut Vec<StepResult>,
    ) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.events.push("proof");
        steps.extend(s.proof_steps.clone());
        if let Some(path) = s.proof_file.take() {
            s.proof_before = std::fs::read(&path).unwrap_or_default();
            let _ = std::fs::remove_file(&path);
            std::fs::create_dir(&path).unwrap();
        }
        if s.runner_error {
            ctx.cancel();
            return Err("proof interrupted".into());
        }
        Ok(())
    }
    fn unregister_guard_task(&self, _: &Ctx, _: &Names, _: &str) -> Result<(), String> {
        self.0.lock().unwrap().unregistered_task = true;
        Ok(())
    }
    fn remove_vm(&self, _: &Ctx, vm: &str, p: &Plan) -> Result<Vec<String>, String> {
        let mut s = self.0.lock().unwrap();
        if s.journal.is_some() {
            let disk = p.disk.as_ref().map(|d| d.id.as_str()).unwrap_or_default();
            let what = format!("vm {vm} {} {disk}", p.adapter_id);
            s.taken_back.push(what);
            s.inventory.as_mut().unwrap().vms.retain(|v| v.id != vm);
        }
        if let Some(e) = &s.fail_remove_vm {
            return Err(e.clone());
        }
        s.removed_vm = true;
        Ok(s.disk_left.clone())
    }
    fn remove_switch(&self, _: &Ctx, p: &Plan) -> Result<String, String> {
        let mut s = self.0.lock().unwrap();
        s.removed_switch = true;
        if s.journal.is_some() {
            s.taken_back.push(format!("switch {}", p.switch_id));
            s.inventory.as_mut().unwrap().switches.clear();
        }
        Ok(String::new())
    }
    fn remove_nat(&self, _: &Ctx, _: &Names, _: Prefix, id: &str) -> Result<String, String> {
        let mut s = self.0.lock().unwrap();
        s.removed_nat = true;
        if s.journal.is_some() {
            s.taken_back.push(format!("nat {id}"));
            s.inventory.as_mut().unwrap().nats.clear();
        }
        Ok(String::new())
    }
    fn remove_firewall(&self, _: &Ctx, p: &Plan) -> Result<String, String> {
        let mut s = self.0.lock().unwrap();
        s.removed_firewall = true;
        if s.journal.is_some() {
            s.taken_back
                .push(format!("firewall {}", p.firewall_identity));
            s.inventory.as_mut().unwrap().firewall.clear();
        }
        Ok(String::new())
    }
    fn remove_guardian(&self, _: &Ctx, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn clear_proof(&self, _: &Ctx, _: &Names, _: &str) -> Result<ProofCleanup, String> {
        let active = self.0.lock().unwrap().capture;
        Ok(ProofCleanup {
            unverified_capture: active,
            left: if active {
                vec!["running pktmon session".into()]
            } else {
                vec![]
            },
            ..Default::default()
        })
    }
}

#[test]
fn plan_validation_and_subnet_pick_match_go() {
    let p = sample_plan();
    let raw = p.marshal().unwrap();
    let loaded = load_plan(&raw).unwrap();
    assert_eq!(loaded, p);
    assert_eq!(loaded.gateway.to_string(), "172.31.250.1");
    assert_eq!(loaded.guest_ip.to_string(), "172.31.250.2");

    let next = pick_subnet(&[Prefix::must("172.31.250.0/29")]).unwrap();
    assert_eq!(next.to_string(), "172.31.250.8/29");

    assert_eq!(normalize_mac("00:15:5d:0a:0b:0c").unwrap(), "00155D0A0B0C");
    assert!(normalize_mac("000000000000").is_err());
    assert!(normalize_mac("01:00:5e:00:00:01").is_err());
}

#[test]
fn diff_and_decide_match_go_vectors() {
    let p = sample_plan();
    let h = clean_host_net();
    let dyn_d = Dynamic::from_vecs(
        host_denies(&h, &p.switch_id),
        Vec::new(),
        vec![Prefix::must("203.0.113.10/32")],
        Vec::new(),
    );
    let mut live = clean_live(&p, &dyn_d, true);
    assert!(diff(&p, &live, &dyn_d).is_empty());
    assert_eq!(enhanced_session_label(&p, false), "off");

    live.dhcp_guard = false;
    let changes = diff(&p, &live, &dyn_d);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].field, "dhcpGuard");
    let act = decide(
        Mode::Periodic,
        &Inputs {
            changes,
            network_ok: true,
            own_ips_filled: true,
            ..Inputs::default()
        },
    );
    assert!(act.disconnect);
    assert!(!act.connect);
    assert_eq!(
        act.reason,
        "Your VM is cut off from the internet because its protection changed (dhcpGuard)."
    );
}

#[test]
fn networks_ownips_drops_and_prefs_match_go() {
    let net = CurrentNetwork {
        id: NetworkId {
            gateway_mac: "aa:bb:cc:dd:ee:01".into(),
            profile_id: "11111111-1111-1111-1111-111111111111".into(),
        },
        metered: false,
    };
    let approved = vec![NetworkId {
        gateway_mac: "AA-BB-CC-DD-EE-01".into(),
        profile_id: "{11111111-1111-1111-1111-111111111111}".into(),
    }];
    assert_eq!(network_ok(&net, &approved), (true, ""));
    let mut metered = net.clone();
    metered.metered = true;
    assert_eq!(network_ok(&metered, &approved), (false, NETWORK_METERED));
    assert_eq!(network_ok(&net, &[]), (false, NETWORK_UNAPPROVED));

    let mut h = clean_host_net();
    assert!(!full_tunnel(&h, TEST_SWITCH_ID).0);
    assert!(!subnet_collision(&h, TEST_SWITCH_ID, Prefix::must("172.31.250.0/29")).0);
    h.addrs.push(Prefix::must("172.31.250.5/29"));
    assert!(subnet_collision(&h, TEST_SWITCH_ID, Prefix::must("172.31.250.0/29")).0);

    let mut own = OwnIps::default();
    let t0 = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    own.observe(t0, &["203.0.113.5".parse().unwrap()]);
    assert!(own.filled);
    let t1 = t0 + chrono::Duration::hours(25);
    own.observe(t1, &["198.51.100.7".parse().unwrap()]);
    assert_eq!(
        own.active(),
        vec!["198.51.100.7".parse::<IpAddr>().unwrap()]
    );

    let mut dt = DropTracker::default();
    assert_eq!(
        dt.add(DropSample {
            out: 10,
            in_drops: 5,
            source: "wmi".into()
        }),
        0
    );
    assert_eq!(
        dt.add(DropSample {
            out: 14,
            in_drops: 7,
            source: "wmi".into()
        }),
        6
    );
    assert_eq!(
        dt.add(DropSample {
            out: 2,
            in_drops: 1,
            source: "wmi".into()
        }),
        3
    );
    assert_eq!(
        dt.add(DropSample {
            out: 100,
            in_drops: 0,
            source: "pdh".into()
        }),
        0
    );
    assert_eq!(dt.total, 9);

    assert!(parse_prefs(br#"{"keepOff":true,"uploadLimitMbps":500}"#).is_ok());
    assert!(parse_prefs(br#"{"uploadLimitMbps":100001}"#).is_err());
    assert!(parse_prefs(br#"{"unknown":1}"#).is_err());
}

#[test]
fn b1_timeouts_and_echo_respect_cancellation() {
    assert_eq!(VM_INSPECT_TIMEOUT, Duration::from_secs(180));
    assert_eq!(VM_SETUP_TIMEOUT, Duration::from_secs(4 * 3600));
    let ctx = Ctx::background();
    ctx.cancel();
    assert!(default_echo(&ctx).is_empty());
}

/// A temporary folder whose new files have the owner that the roles require.
fn test_dir() -> tempfile::TempDir {
    cashpilot_securevm_windows::own_as_administrators().unwrap();
    tempfile::tempdir().unwrap()
}

/// Makes `dir` a folder as the bootstrap leaves it: with the record of its
/// identity, and on Windows for SYSTEM and Administrators only.
fn private_folder(dir: &std::path::Path, prefix: &str) -> std::io::Result<()> {
    use cashpilot_securevm_windows::{DIR_MARKER_FILE, artifact_id};
    std::fs::create_dir_all(dir)?;
    #[cfg(windows)]
    {
        // The whole descriptor, so no entry of the temporary folder stays.
        let script = "$ErrorActionPreference = 'Stop'\n\
             $acl = New-Object Security.AccessControl.DirectorySecurity\n\
             $acl.SetSecurityDescriptorSddlForm('O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)')\n\
             [IO.Directory]::SetAccessControl($env:CPD_TEST_FOLDER, $acl)";
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("CPD_TEST_FOLDER", dir)
            .env_remove("PSModulePath")
            .output()?;
        assert!(out.status.success(), "{out:?}");
    }
    let id = artifact_id(dir).map_err(std::io::Error::other)?;
    std::fs::write(dir.join(DIR_MARKER_FILE), format!("{prefix}{id}"))
}

/// The data folder.
fn provision_directory(dir: &std::path::Path) -> std::io::Result<()> {
    private_folder(dir, cashpilot_securevm_windows::DIR_MARKER_PREFIX)
}

/// The guard folder in it.
fn guard_folder(dir: &std::path::Path) -> std::path::PathBuf {
    let guard = dir.join("guard");
    private_folder(&guard, "cashpilot-guard:").unwrap();
    guard
}

/// The guard copy that the bootstrap puts in place before it starts setup.
fn guard_copy(dir: &std::path::Path) {
    std::fs::write(dir.join("guard/CashPilot-guard.exe"), b"exe").unwrap();
    record_artifact(dir, "guard/CashPilot-guard.exe").unwrap();
}

#[test]
fn b2_directory_identity_symlink_journal_and_mutation_lock() {
    let dir = test_dir();
    // Unprovisioned directory must be rejected.
    assert!(check_created_directory(dir.path()).is_err());

    provision_directory(dir.path()).unwrap();
    assert!(check_created_directory(dir.path()).is_ok());

    // Unjournaled file must be rejected by check_journaled_file.
    let guard_dir = guard_folder(dir.path());
    let f = guard_dir.join(".setup-params.0123456789abcdef0123456789abcdef.json");
    std::fs::write(&f, b"{}").unwrap();
    assert!(check_journaled_file(dir.path(), &f).is_err());

    // Recording in journal makes it pass.
    record_artifact(
        dir.path(),
        "guard/.setup-params.0123456789abcdef0123456789abcdef.json",
    )
    .unwrap();
    assert!(check_journaled_file(dir.path(), &f).is_ok());

    // Symlinked parent is rejected by verify_no_links (Unix).
    #[cfg(unix)]
    {
        let real_parent = dir.path().join("real");
        std::fs::create_dir_all(&real_parent).unwrap();
        let target = real_parent.join("file.json");
        std::fs::write(&target, b"{}").unwrap();
        let link_parent = dir.path().join("link_parent");
        std::os::unix::fs::symlink(&real_parent, &link_parent).unwrap();
        assert!(
            cashpilot_securevm_windows::verify_no_links(&link_parent.join("file.json")).is_err()
        );
    }

    // Mutation lock prevents a second concurrent acquisition until released.
    let ctx = Ctx::background();
    let lock1 = lock_mutation(&ctx, dir.path()).unwrap();
    let short_ctx = Ctx::background().with_timeout(Duration::from_millis(60));
    let other = test_dir();
    assert!(
        std::thread::spawn(move || lock_mutation(&short_ctx, other.path()).is_err())
            .join()
            .unwrap()
    );
    drop(lock1);
    assert!(lock_mutation(&ctx, dir.path()).is_ok());
}

#[test]
fn b3_empty_id_never_owns_and_block_in_firewall_id() {
    let obj = OwnedObject {
        id: TEST_SWITCH_ID.into(),
        owner: TEST_OWNER.into(),
        ports: Vec::new(),
    };
    // Empty recorded ID must NEVER match even if owner tag matches!
    assert!(!owned_by(&obj, "", TEST_OWNER));
    assert_eq!(adopt(std::slice::from_ref(&obj), "", TEST_OWNER), "");
    assert!(owned_by(&obj, TEST_SWITCH_ID, TEST_OWNER));
    assert_eq!(adopt(&[obj], TEST_SWITCH_ID, TEST_OWNER), TEST_SWITCH_ID);

    // Go hyperv_build_ps.go:345 uses "-block-in-".
    assert_eq!(
        block_firewall_id(&product_names(), TEST_OWNER),
        format!("CashPilotVM-block-in-{TEST_OWNER}")
    );

    // Interrupted plan with empty switch_id and empty guard_task_id must leave both untouched!
    let dir = test_dir();
    let mut p = sample_plan();
    p.vm_id.clear();
    p.adapter_id.clear();
    p.switch_id.clear();
    p.guard_task_id.clear();
    p.host_vnic_mac.clear();
    p.proved_at = GoTime::ZERO;
    save_plan_file(dir.path(), &p).unwrap();

    let hv = FakeHv::clean(&sample_plan(), "203.0.113.10".parse().unwrap());
    hv.0.lock().unwrap().inventory.as_mut().unwrap().vms.clear();
    let (res, err) = remove_vm(
        &Ctx::background(),
        &RemoveDeps::new(&hv, dir.path()),
        &product_names(),
    );
    assert!(err.is_ok());
    assert!(!hv.0.lock().unwrap().removed_switch);
    assert!(!hv.0.lock().unwrap().unregistered_task);
    let left = res.left.unwrap_or_default();
    assert!(
        left.iter()
            .any(|s| s.contains("switch") && s.contains("not made by this install"))
    );
    assert!(
        left.iter()
            .any(|s| s.contains("scheduled task") && s.contains("not made by this install"))
    );
}

#[test]
fn b4_remove_preserves_unjournaled_plan_and_writes_remove_log() {
    let dir = test_dir();
    let p = sample_plan();
    // Write desired.json WITHOUT journaling it -> remove_vm must NOT delete it!
    std::fs::write(dir.path().join(PLAN_FILE), p.marshal().unwrap()).unwrap();
    std::fs::write(dir.path().join("stray.txt"), b"hello").unwrap();

    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    let mut out = Vec::new();
    let rc = run_vm_remove(
        &Ctx::background(),
        r"C:\ProgramData\CashPilot",
        |_| RemoveDeps::new(&hv, dir.path()),
        &mut out,
    );
    assert_eq!(rc, VM_EXIT_PARTIAL);
    // Unjournaled desired.json MUST remain on disk, and remove.log is written!
    assert!(dir.path().join(PLAN_FILE).exists());
    assert!(dir.path().join(REMOVE_LOG_FILE).exists());
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("stray.txt (left on disk)"), "{text}");
}

#[test]
fn b5_incomplete_or_wrong_kind_proof_exits_3_and_writes_failed_proof() {
    // Only 2 steps with wrong outcomes must fail verdict (Go requires 13 mandatory IDs).
    let bad_steps = vec![
        StepResult {
            id: "lan-tcp".into(),
            kind: "green".into(),
            outcome: "held".into(),
            ..StepResult::default()
        },
        StepResult {
            id: "egress".into(),
            kind: "function".into(),
            outcome: "stayed-green".into(),
            ..StepResult::default()
        },
    ];
    assert!(!verdict(&bad_steps).0);
    assert!(verdict(&all_mandatory_green_steps()).0);

    let dir = test_dir();
    provision_directory(dir.path()).unwrap();
    let guard_dir = guard_folder(dir.path());
    let params_path = guard_dir.join(".setup-params.0123456789abcdef0123456789abcdef.json");
    let sp = SetupParams {
        version: SETUP_PARAMS_VERSION,
        iso: r"C:\ISO\Win11.iso".into(),
        image_index: 6,
        product_key: synthetic_key(),
        time_zone: "UTC".into(),
        admin_password: synthetic_pw("admin"),
        earner_password: synthetic_pw("earner"),
        user_sid: TEST_USER_SID.into(),
        extra_exits: Vec::new(),
        approve_network: true,
        lab: None,
    };
    std::fs::write(&params_path, serde_json::to_vec(&sp).unwrap()).unwrap();
    record_artifact(
        dir.path(),
        "guard/.setup-params.0123456789abcdef0123456789abcdef.json",
    )
    .unwrap();

    let p = sample_plan();
    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    hv.0.lock().unwrap().inventory = Ok(Inventory {
        host_build: "26100.2033".into(),
        installed_ram: 16 << 30,
        free_ram: 9 << 30,
        gcs: Some(vec![]),
        ..Inventory::default()
    });
    hv.0.lock().unwrap().proof_steps = bad_steps;
    guard_copy(dir.path());

    let mut err = Vec::new();
    let rc = run_vm_setup_for(
        &Ctx::background(),
        &params_path,
        &product_names(),
        dir.path(),
        |n| BuildDeps::new(&hv, dir.path(), n.guard_exe()),
        &mut err,
    );
    assert_eq!(
        rc,
        VM_EXIT_PROOF_FAILED,
        "{}",
        String::from_utf8_lossy(&err)
    );
    assert!(
        hv.0.lock()
            .unwrap()
            .events
            .ends_with(&["proof", "disconnect", "task"])
    );
    assert!(!params_path.exists(), "the passwords stay on disk");
    // Failed proof.json MUST be written with version=1, green=false, reason non-empty!
    let doc = read_proof_doc(&dir.path().join(PROOF_FILE)).unwrap();
    assert_eq!(doc.version, 1);
    assert!(!doc.green);
    assert!(!doc.reason.is_empty());
    assert!(dir.path().join(SETUP_LOG_FILE).exists());

    // StartGuardTask failure must disconnect VM and return error!
    let dir2 = test_dir();
    provision_directory(dir2.path()).unwrap();
    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    hv.0.lock().unwrap().inventory = Ok(Inventory {
        host_build: p.host_build.clone(),
        installed_ram: 16 << 30,
        free_ram: 9 << 30,
        gcs: Some(vec![]),
        ..Default::default()
    });
    hv.0.lock().unwrap().proof_steps = all_mandatory_green_steps();
    hv.0.lock().unwrap().fail_start_guard_task = Some("task scheduler down".into());
    let prev_disc = hv.0.lock().unwrap().disconnects;
    let res = build_vm(
        &Ctx::background(),
        &BuildDeps::new(&hv, dir2.path(), product_names().guard_exe()),
        &sp,
    );
    let err = res.unwrap_err().to_string();
    assert!(
        err.contains("task scheduler down") && err.contains("rollback failed"),
        "{err}"
    );
    assert!(hv.0.lock().unwrap().disconnects > prev_disc);
    assert!(
        hv.0.lock()
            .unwrap()
            .events
            .ends_with(&["task", "disconnect"])
    );
    let dir3 = test_dir();
    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    hv.0.lock().unwrap().inventory = Ok(Inventory {
        host_build: p.host_build.clone(),
        installed_ram: 16 << 30,
        free_ram: 9 << 30,
        gcs: Some(vec![]),
        ..Default::default()
    });
    hv.0.lock().unwrap().runner_error = true;
    let result = build_vm(
        &Ctx::background(),
        &BuildDeps::new(&hv, dir3.path(), product_names().guard_exe()),
        &sp,
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("proof interrupted")
    );
    assert!(
        hv.0.lock()
            .unwrap()
            .events
            .ends_with(&["proof", "disconnect", "task"])
    );
    assert!(!read_proof_doc(&dir3.path().join(PROOF_FILE)).unwrap().green);
}

#[test]
fn a_repair_turns_the_old_proof_red_and_needs_the_new_one_on_disk() {
    let sp = SetupParams {
        version: SETUP_PARAMS_VERSION,
        admin_password: synthetic_pw("admin"),
        earner_password: synthetic_pw("earner"),
        user_sid: TEST_USER_SID.into(),
        ..SetupParams::default()
    };
    let p = sample_plan();
    for green in [true, false] {
        let dir = test_dir();
        let file = dir.path().join(PROOF_FILE);
        save_plan_file(dir.path(), &p).unwrap();
        let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
        let deps = BuildDeps::new(&hv, dir.path(), product_names().guard_exe());
        // A first run writes the proof that the second one finds.
        build_vm(&Ctx::background(), &deps, &sp).unwrap();
        assert!(read_proof_doc(&file).unwrap().green);
        {
            let mut s = hv.0.lock().unwrap();
            s.proof_file = Some(file.clone());
            s.events.clear();
            if !green {
                s.proof_steps.clear();
            }
        }
        let err = build_vm(&Ctx::background(), &deps, &sp).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("could not write proof.json"), "{text}");
        assert_eq!(
            matches!(
                err,
                cashpilot_securevm_windows::build::BuildError::ProofFailed(_)
            ),
            !green,
            "{text}"
        );
        let s = hv.0.lock().unwrap();
        let before: serde_json::Value = serde_json::from_slice(&s.proof_before).unwrap();
        assert_eq!(before["green"], false);
        assert_eq!(before["reason"], "Repair has not finished");
        // The plan that the guard reads does not say "proven" either.
        let raw = std::fs::read(dir.path().join(PLAN_FILE)).unwrap();
        assert!(load_plan(&raw).unwrap().proved_at.is_zero());
        // The guard routine still ran, and its task started.
        let after = s.events.iter().rposition(|e| *e == "proof").unwrap();
        assert!(s.events[after..].contains(&"disconnect"));
        assert!(s.events[after..].contains(&"task"));
    }
}

#[test]
fn a_proof_whose_plan_cannot_be_saved_turns_red() {
    let sp = SetupParams {
        version: SETUP_PARAMS_VERSION,
        admin_password: synthetic_pw("admin"),
        earner_password: synthetic_pw("earner"),
        user_sid: TEST_USER_SID.into(),
        ..SetupParams::default()
    };
    let p = sample_plan();
    let dir = test_dir();
    save_plan_file(dir.path(), &p).unwrap();
    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    // During the proof the plan's path is taken over.
    hv.0.lock().unwrap().proof_file = Some(dir.path().join(PLAN_FILE));
    let deps = BuildDeps::new(&hv, dir.path(), product_names().guard_exe());
    build_vm(&Ctx::background(), &deps, &sp).unwrap_err();
    let doc = read_proof_doc(&dir.path().join(PROOF_FILE)).unwrap();
    assert!(!doc.green && doc.reason.contains(PLAN_FILE), "{doc:?}");
}

#[test]
fn a_repair_calls_the_old_proof_red_before_it_changes_the_pc() {
    let sp = SetupParams {
        version: SETUP_PARAMS_VERSION,
        admin_password: synthetic_pw("admin"),
        earner_password: synthetic_pw("earner"),
        user_sid: TEST_USER_SID.into(),
        ..SetupParams::default()
    };
    let p = sample_plan();
    let dir = test_dir();
    let file = dir.path().join(PROOF_FILE);
    save_plan_file(dir.path(), &p).unwrap();
    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    let deps = BuildDeps::new(&hv, dir.path(), product_names().guard_exe());
    build_vm(&Ctx::background(), &deps, &sp).unwrap();
    assert!(read_proof_doc(&file).unwrap().green);
    hv.0.lock().unwrap().saved_proof = Some(file.clone());
    build_vm(&Ctx::background(), &deps, &sp).unwrap();
    {
        let mut s = hv.0.lock().unwrap();
        assert_eq!(s.green_at_disconnect.first(), Some(&false));
        s.events.clear();
    }
    // A proof that cannot be called red stops the repair before any change.
    let raw = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    std::fs::write(dir.path().join("other"), raw).unwrap();
    std::fs::rename(dir.path().join("other"), &file).unwrap();
    let e = build_vm(&Ctx::background(), &deps, &sp).unwrap_err();
    assert!(e.to_string().contains("proof.json"), "{e}");
    // Only the guard ran, as after every repair that failed.
    assert_eq!(hv.0.lock().unwrap().events, ["disconnect", "task"]);
    assert!(read_proof_doc(&file).unwrap().green);
}

/// Saves the green proof that `p` names.
fn save_proof(dir: &std::path::Path, p: &Plan) {
    write_proof(dir, p.proved_at, &all_mandatory_green_steps(), None).unwrap();
}

#[test]
fn a_plan_without_its_own_green_proof_is_not_proven() {
    let ctx = Ctx::background();
    let p = sample_plan();
    let own_ip: IpAddr = "203.0.113.10".parse().unwrap();
    for case in ["its own", "none", "red", "another run's", "cut"] {
        let dir = test_dir();
        let d = dir.path();
        save_plan_file(d, &p).unwrap();
        save_proof(d, &p);
        let at = GoTime::parse("2026-12-20T10:00:01Z").unwrap();
        let steps = all_mandatory_green_steps();
        match case {
            "none" => std::fs::remove_file(d.join(PROOF_FILE)).unwrap(),
            "red" => write_proof(d, p.proved_at, &steps, Some("not saved")).unwrap(),
            "another run's" => write_proof(d, at, &steps, None).unwrap(),
            "cut" => std::fs::write(d.join(PROOF_FILE), "{").unwrap(),
            _ => {}
        }
        let network = serde_json::json!({"approvedNetworks": [{
            "gatewayMac": "AA-BB-CC-DD-EE-01",
            "profileId": "{11111111-1111-1111-1111-111111111111}"}]});
        std::fs::write(d.join(PREFS_FILE), network.to_string()).unwrap();
        let hv = FakeHv::clean(&p, own_ip);
        let mut guard = GuardEngine::new(&hv, d);
        guard.echo = Some(Box::new(move |_| vec![own_ip]));
        let st = guard.boot_status(&ctx);
        let held = case == "its own";
        assert_eq!(st.fence == FENCE_HELD, held, "{case}: {st:?}");
        assert_eq!(st.network == NET_CONNECTED, held, "{case}: {st:?}");
        assert_eq!(st.proved_at.is_zero(), !held, "{case}");
        assert_eq!(hv.0.lock().unwrap().connects, usize::from(held), "{case}");
    }
}

#[test]
fn a_periodic_pass_that_cannot_list_the_vms_takes_ours_off_the_network() {
    let ctx = Ctx::background();
    let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    for proving in [false, true] {
        let dir = test_dir();
        let p = sample_plan();
        save_plan_file(dir.path(), &p).unwrap();
        if proving {
            write_proof_lock(dir.path(), now).unwrap();
        }
        let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
        hv.0.lock().unwrap().inventory = Err("the service does not answer".into());
        let mut guard = GuardEngine::new(&hv, dir.path());
        guard.clock = Box::new(FakeClock::at(now.fixed_offset()));
        guard.pass_status(&ctx);
        assert_eq!(hv.0.lock().unwrap().disconnects, usize::from(!proving));
    }
}

#[test]
fn b6_setup_repair_disconnects_checks_foreign_nats_and_preserves_prefs() {
    // Go emits `"extraExits": null` and requires 16..=128 printable ASCII no spaces.
    let pw_a = synthetic_pw("admin");
    let pw_e = synthetic_pw("earner");
    let json_null = format!(
        r#"{{"version":1,"iso":"C:\\ISO\\Win11.iso","imageIndex":6,"productKey":"{}","timeZone":"UTC","adminPassword":"{pw_a}","earnerPassword":"{pw_e}","userSid":"{TEST_USER_SID}","extraExits":null,"approveNetwork":true,"lab":null}}"#,
        synthetic_key()
    );
    let sp = parse_setup_params(json_null.as_bytes()).unwrap();
    assert!(sp.extra_exits.is_empty());

    // Windows accepts a curly quote in a folder name. It refuses these.
    let iso = |to: &str| parse_setup_params(json_null.replace("Win11", to).as_bytes());
    assert_eq!(
        iso("O\u{2019}Brien").unwrap().iso,
        "C:\\ISO\\O\u{2019}Brien.iso"
    );
    assert!(iso(&"a".repeat(229)).is_ok());
    for bad in ["a\\u0007", "a\\u007f", "a\\u0085", &"a".repeat(230)] {
        assert!(iso(bad).is_err(), "{bad}");
    }

    // 15-char password or password with space must be rejected (`answer.go:51-60`).
    let bad_short = json_null.replace(&pw_a, "Short1234567890");
    assert!(parse_setup_params(bad_short.as_bytes()).is_err());
    let bad_space = json_null.replace(&pw_a, "Has Space 12345678");
    assert!(parse_setup_params(bad_space.as_bytes()).is_err());

    for issue in ["free", "installed", "network", "metered"] {
        let dir = test_dir();
        let hv = FakeHv::clean(&sample_plan(), "203.0.113.10".parse().unwrap());
        {
            let mut s = hv.0.lock().unwrap();
            s.inventory = Ok(Inventory {
                installed_ram: 16 << 30,
                free_ram: 9 << 30,
                gcs: Some(vec![]),
                ..Default::default()
            });
            match issue {
                "free" => s.inventory.as_mut().unwrap().free_ram = 1,
                "installed" => s.inventory.as_mut().unwrap().installed_ram = 0,
                "network" => s.host_net = Err("unread".into()),
                _ => s.network.as_mut().unwrap().metered = true,
            }
        }
        assert!(
            build_vm(
                &Ctx::background(),
                &BuildDeps::new(&hv, dir.path(), product_names().guard_exe()),
                &sp
            )
            .is_err()
        );
        assert!(!dir.path().join(PLAN_FILE).exists());
    }
    // Repair preserves existing prefs.json (keepOff, uploadLimitMbps, prior approvedNetworks).
    let dir = test_dir();
    let p = sample_plan();
    save_plan_file(dir.path(), &p).unwrap();
    let existing_prefs = Prefs {
        keep_off: true,
        approved_networks: vec![NetworkId {
            gateway_mac: "10-22-33-44-55-66".into(),
            profile_id: "{22222222-2222-2222-2222-222222222222}".into(),
        }],
        upload_limit_mbps: 50,
    };
    std::fs::write(
        dir.path().join(PREFS_FILE),
        serde_json::to_vec(&existing_prefs).unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    let mode = |set: Option<u32>| {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.path().join(PREFS_FILE);
        if let Some(m) = set {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
        }
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777
    };
    #[cfg(unix)]
    mode(Some(0o600));

    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    let res = build_vm(
        &Ctx::background(),
        &BuildDeps::new(&hv, dir.path(), product_names().guard_exe()),
        &sp,
    );
    assert!(res.is_ok(), "repair failed: {:?}", res.err());
    // Repair disconnected existing VM before changing fence.
    assert!(hv.0.lock().unwrap().disconnects >= 1);
    // It also sets the access to prefs.json again.
    #[cfg(unix)]
    assert_eq!(mode(None), 0o644);
    let after_prefs = load_prefs(dir.path()).unwrap();
    assert!(after_prefs.keep_off);
    assert_eq!(after_prefs.upload_limit_mbps, 50);
    assert_eq!(after_prefs.approved_networks.len(), 1);

    // Foreign NAT with our name stops build before changing anything.
    let dir2 = test_dir();
    hv.0.lock().unwrap().inventory = Ok(Inventory {
        nats: vec![LiveNat {
            id: "foreign-nat".into(),
            name: product_names().nat,
            prefix: Prefix::must("172.31.250.0/29"),
        }],
        ..Inventory::default()
    });
    assert!(
        build_vm(
            &Ctx::background(),
            &BuildDeps::new(&hv, dir2.path(), product_names().guard_exe()),
            &sp,
        )
        .is_err()
    );
}

#[test]
fn b7_connect_failure_runs_disconnect_and_keeps_connected_if_cleanup_fails() {
    let dir = test_dir();
    let p = sample_plan();
    save_plan_file(dir.path(), &p).unwrap();
    let prefs = Prefs {
        keep_off: false,
        approved_networks: vec![NetworkId {
            gateway_mac: "AA-BB-CC-DD-EE-01".into(),
            profile_id: "{11111111-1111-1111-1111-111111111111}".into(),
        }],
        upload_limit_mbps: 0,
    };
    std::fs::write(
        dir.path().join(PREFS_FILE),
        serde_json::to_vec(&prefs).unwrap(),
    )
    .unwrap();

    let own_ip: IpAddr = "203.0.113.10".parse().unwrap();
    let hv = FakeHv::clean(&p, own_ip);
    hv.0.lock().unwrap().fail_connect = Some("switch error".into());
    hv.0.lock().unwrap().fail_disconnect = Some("disconnect error".into());

    let mut guard = GuardEngine::new(&hv, dir.path());
    let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    guard.clock = Box::new(FakeClock::at(now.fixed_offset()));
    guard.echo = Some(Box::new(move |_| vec![own_ip]));

    let st = guard.boot_status(&Ctx::background());
    // Cleanup disconnect was attempted after connect failed, and because cleanup failed,
    // guard MUST assume connected (never report disconnected)!
    assert!(hv.0.lock().unwrap().disconnects >= 2);
    assert_eq!(st.network, NET_CONNECTED);
}

/// Ends the guard's loop after a number of waits.
struct CountedClock(FakeClock, std::sync::atomic::AtomicUsize);
impl Clock for CountedClock {
    fn now(&self) -> chrono::DateTime<chrono::FixedOffset> {
        self.0.now()
    }
    fn sleep(&self, ctx: &Ctx, d: Duration) -> Result<(), CtxError> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.1.fetch_sub(1, SeqCst) == 1 {
            ctx.cancel();
        }
        self.0.sleep(ctx, d)
    }
}

#[test]
fn a_localized_start_error_is_cut_and_the_guard_goes_on() {
    let dir = test_dir();
    let p = sample_plan();
    save_plan_file(dir.path(), &p).unwrap();
    save_proof(dir.path(), &p);
    let prefs = Prefs {
        approved_networks: vec![NetworkId {
            gateway_mac: "AA-BB-CC-DD-EE-01".into(),
            profile_id: "{11111111-1111-1111-1111-111111111111}".into(),
        }],
        ..Prefs::default()
    };
    std::fs::write(
        dir.path().join(PREFS_FILE),
        serde_json::to_vec(&prefs).unwrap(),
    )
    .unwrap();
    let own_ip: IpAddr = "203.0.113.10".parse().unwrap();
    let hv = FakeHv::clean(&p, own_ip);
    let head = "x".repeat(199);
    {
        let mut s = hv.0.lock().unwrap();
        s.live.as_mut().unwrap().vm_state = "Off".into();
        // Byte 200 is the second byte of the é.
        s.fail_starts = vec![format!("{head}\u{e9} detail\nmore"); 2];
    }
    let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let mut guard = GuardEngine::new(&hv, dir.path());
    guard.clock = Box::new(CountedClock(FakeClock::at(now.fixed_offset()), 2.into()));
    guard.echo = Some(Box::new(move |_| vec![own_ip]));

    let st = guard.boot_status(&Ctx::background());
    assert!(st.reason.contains(&format!("({head}...)")), "{}", st.reason);
    // The loop's Boot fails the same way, and its next pass starts the VM.
    guard.run_loop(&Ctx::background()).unwrap();
    assert_eq!(hv.0.lock().unwrap().starts, 3);
    let st = read_status(&dir.path().join(STATUS_FILE)).unwrap();
    assert_eq!(
        (st.network.as_str(), st.fence.as_str()),
        (NET_CONNECTED, FENCE_HELD)
    );
}

#[test]
fn b8_refresh_denies_retains_old_on_add_failure_and_checks_adapter() {
    let dir = test_dir();
    let p = sample_plan();
    save_plan_file(dir.path(), &p).unwrap();
    let prefs = Prefs {
        keep_off: false,
        approved_networks: vec![NetworkId {
            gateway_mac: "AA-BB-CC-DD-EE-01".into(),
            profile_id: "{11111111-1111-1111-1111-111111111111}".into(),
        }],
        upload_limit_mbps: 0,
    };
    std::fs::write(
        dir.path().join(PREFS_FILE),
        serde_json::to_vec(&prefs).unwrap(),
    )
    .unwrap();

    let old_ip: IpAddr = "203.0.113.10".parse().unwrap();
    let new_ip: IpAddr = "198.51.100.20".parse().unwrap();
    let hv = FakeHv::clean(&p, old_ip);
    let mut guard = GuardEngine::new(&hv, dir.path());
    let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    guard.clock = Box::new(FakeClock::at(now.fixed_offset()));
    guard.echo = Some(Box::new(move |_| vec![old_ip]));

    // Seed state with old_ip denied.
    let _ = guard.pass_status(&Ctx::background());

    // Now advance 25h so old_ip expires and new_ip should replace it,
    // but make add_port_acls fail -> remove_port_acls MUST NOT be called!
    let later = now + chrono::Duration::hours(25);
    guard.clock = Box::new(FakeClock::at(later.fixed_offset()));
    guard.echo = Some(Box::new(move |_| vec![new_ip]));
    hv.0.lock().unwrap().fail_add_acls = Some("acl write error".into());
    let before_adds = hv.0.lock().unwrap().add_calls;
    let before_removes = hv.0.lock().unwrap().remove_acl_calls;
    let _ = guard.pass_status(&Ctx::background());
    assert_eq!(hv.0.lock().unwrap().remove_acl_calls, before_removes);
    assert!(hv.0.lock().unwrap().add_calls > before_adds);
}

#[test]
fn r16_vm_guard_boot_pass_cut_reprove_and_json_proof_lock() {
    let dir = test_dir();
    let p = sample_plan();
    save_plan_file(dir.path(), &p).unwrap();
    save_proof(dir.path(), &p);

    let prefs = Prefs {
        keep_off: false,
        approved_networks: vec![NetworkId {
            gateway_mac: "AA-BB-CC-DD-EE-01".into(),
            profile_id: "{11111111-1111-1111-1111-111111111111}".into(),
        }],
        upload_limit_mbps: 0,
    };
    std::fs::write(
        dir.path().join(PREFS_FILE),
        serde_json::to_vec(&prefs).unwrap(),
    )
    .unwrap();

    let own_ip: IpAddr = "203.0.113.10".parse().unwrap();
    let hv = FakeHv::clean(&p, own_ip);
    let mut guard = GuardEngine::new(&hv, dir.path());
    let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    guard.clock = Box::new(FakeClock::at(now.fixed_offset()));
    guard.echo = Some(Box::new(move |_| vec![own_ip]));

    let ctx = Ctx::background();
    let logs = std::cell::RefCell::new(Vec::new());
    let rc = run_vm_guard(&ctx, &mut guard, "boot", &|s| {
        logs.borrow_mut().push(s.to_owned());
    });
    assert_eq!(rc, 0);
    let st = read_status(&dir.path().join(STATUS_FILE)).unwrap();
    assert_eq!(st.network, NET_CONNECTED);
    assert_eq!(st.fence, FENCE_HELD);

    // Proof lock is JSON `{"takenAt":...}` matching Go guard.go:853.
    write_proof_lock(dir.path(), now).unwrap();
    let lock_raw = std::fs::read_to_string(dir.path().join("proof.lock")).unwrap();
    assert!(lock_raw.contains(r#""takenAt""#), "{lock_raw}");
    assert!(read_proof_lock(dir.path()).is_ok());
    let st_lock = guard.pass_status(&ctx);
    assert_eq!(st_lock.reason, "The fence proof is running.");
    std::fs::remove_file(dir.path().join("proof.lock")).unwrap();

    // Host Windows build change triggers FENCE_REPROVE.
    hv.0.lock().unwrap().live.as_mut().unwrap().host_build = "26100.9999".into();
    let st_reprove = guard.pass_status(&ctx);
    assert_eq!(st_reprove.fence, FENCE_REPROVE);

    // Tampering with live fence cuts the VM off.
    hv.0.lock().unwrap().live.as_mut().unwrap().dhcp_guard = false;
    let st_cut = guard.pass_status(&ctx);
    assert_eq!(st_cut.fence, FENCE_CUT);
    assert_eq!(st_cut.network, NET_DISCONNECTED);

    // Status strict parser accepts v1 and read-only future versions.
    let raw = std::fs::read(dir.path().join(STATUS_FILE)).unwrap();
    assert!(parse_status(&raw).is_ok());
    assert!(parse_status(br#"{"version":1,"network":"off","fence":"held","bogus":1}"#).is_err());
    let ro =
        parse_status(br#"{"version":99,"network":"future","fence":"future","extra":1}"#).unwrap();
    assert!(ro.read_only());
}

#[test]
fn r17_vm_setup_params_and_exit_codes() {
    let dir = test_dir();
    provision_directory(dir.path()).unwrap();
    let guard_dir = guard_folder(dir.path());
    let params_path = guard_dir.join(".setup-params.0123456789abcdef0123456789abcdef.json");

    let sp = SetupParams {
        version: SETUP_PARAMS_VERSION,
        iso: r"C:\ISO\Win11.iso".into(),
        image_index: 6,
        product_key: synthetic_key(),
        time_zone: "UTC".into(),
        admin_password: synthetic_pw("admin"),
        earner_password: synthetic_pw("earner"),
        user_sid: TEST_USER_SID.into(),
        extra_exits: Vec::new(),
        approve_network: true,
        lab: None,
    };
    let raw = serde_json::to_vec(&sp).unwrap();
    assert_eq!(parse_setup_params(&raw).unwrap(), sp);
    std::fs::write(&params_path, &raw).unwrap();
    record_artifact(
        dir.path(),
        "guard/.setup-params.0123456789abcdef0123456789abcdef.json",
    )
    .unwrap();

    let mut err = Vec::new();
    assert_eq!(vm_setup_main("a", "", None, false, &mut err), VM_EXIT_USAGE);

    let mut err = Vec::new();
    let ctx = Ctx::background();
    let p = sample_plan();
    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    assert_eq!(
        run_vm_setup(
            &ctx,
            &params_path.display().to_string(),
            r"C:\Users\me\CashPilot.exe",
            |n| BuildDeps::new(&hv, dir.path(), n.guard_exe()),
            &mut err,
        ),
        VM_EXIT_USAGE
    );

    hv.0.lock().unwrap().inventory = Ok(Inventory {
        host_build: "26100.2033".into(),
        installed_ram: 16 << 30,
        free_ram: 9 << 30,
        gcs: Some(vec!["{11111111-1111-1111-1111-111111111111}".into()]),
        ..Inventory::default()
    });
    // Without the recorded guard copy, setup changes nothing.
    let exe = guard_dir.join("CashPilot-guard.exe");
    for case in ["absent", "unrecorded"] {
        if case == "unrecorded" {
            std::fs::write(&exe, b"other").unwrap();
        }
        let rc = run_vm_setup_for(
            &ctx,
            &params_path,
            &product_names(),
            dir.path(),
            |n| BuildDeps::new(&hv, dir.path(), n.guard_exe()),
            &mut Vec::new(),
        );
        assert_eq!(rc, VM_EXIT_USAGE, "{case}");
        assert!(params_path.exists() && !dir.path().join(PLAN_FILE).exists());
    }
    guard_copy(dir.path());
    let mut err = Vec::new();
    let rc = run_vm_setup_for(
        &ctx,
        &params_path,
        &product_names(),
        dir.path(),
        |n| BuildDeps::new(&hv, dir.path(), n.guard_exe()),
        &mut err,
    );
    assert_eq!(rc, VM_EXIT_OK, "stderr: {}", String::from_utf8_lossy(&err));
    assert!(!params_path.exists(), "the passwords stay on disk");
    assert!(dir.path().join(PLAN_FILE).exists());
    assert!(hv.0.lock().unwrap().answer_isos_written >= 1);
    // The answer ISO was private before the VM got it.
    #[cfg(unix)]
    assert_eq!(hv.0.lock().unwrap().answer_mode, 0o600);
    assert!(hv.0.lock().unwrap().boot_keys_called >= 1);
    assert!(hv.0.lock().unwrap().events.starts_with(&[
        "boot keys",
        "ping",
        "provision",
        "eject",
        "proof"
    ]));
    assert!(!dir.path().join("answer.iso").exists() && !dir.path().join("install.json").exists());
}

#[test]
fn r18_vm_remove_removes_owned_and_leaves_foreign() {
    let dir = test_dir();
    let mut p = sample_plan();
    p.added_admin_sids = vec![TEST_USER_SID.into()];
    save_plan_file(dir.path(), &p).unwrap();

    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    hv.0.lock()
        .unwrap()
        .inventory
        .as_mut()
        .unwrap()
        .firewall
        .push(OwnedObject {
            id: "foreign-rule".into(),
            owner: "other".into(),
            ports: Vec::new(),
        });

    let ctx = Ctx::background();
    let mut out = Vec::new();
    let rc = run_vm_remove(
        &ctx,
        r"C:\ProgramData\CashPilot",
        |_| RemoveDeps::new(&hv, dir.path()),
        &mut out,
    );
    assert_eq!(rc, VM_EXIT_PARTIAL);
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("removed: the guard task"), "{text}");
    assert!(text.contains("removed: the VM"), "{text}");
    assert!(text.contains("removed: the switch"), "{text}");
    assert!(text.contains("removed: the NAT"), "{text}");
    assert!(
        text.contains("left: the firewall rule foreign-rule (not made by this install)"),
        "{text}"
    );
    assert!(
        text.contains("kept: the Hyper-V Administrators grant"),
        "{text}"
    );
    // Journaled plan was cleanly removed by identity!
    assert!(!dir.path().join(PLAN_FILE).exists());
}

#[test]
fn r19_vm_inspect_json_matches_go_shape_and_exit_codes() {
    let dir = test_dir();
    let p = sample_plan();
    let plan_path = dir.path().join(PLAN_FILE);
    save_plan_file(dir.path(), &p).unwrap();

    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    let ctx = Ctx::background();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let rc = run_vm_inspect(&ctx, &hv, &plan_path, &mut out, &mut err);
    assert_eq!(rc, VM_EXIT_OK, "stderr: {}", String::from_utf8_lossy(&err));
    // Verify exact Go JSON field names (`OwnIPs`, `OnLink` null).
    let raw_json = String::from_utf8(out.clone()).unwrap();
    assert!(raw_json.contains(r#""OwnIPs": null"#), "{raw_json}");
    assert!(raw_json.contains(r#""OnLink": null"#), "{raw_json}");

    let rep: VmInspectReport = serde_json::from_slice(&out).unwrap();
    assert_eq!(rep.vm, "CashPilot-VM");
    assert_eq!(rep.vm_id, TEST_VM_ID);
    assert!(rep.errors.is_empty());

    // Partial read failure still prints JSON report and returns exit 1.
    hv.0.lock().unwrap().drops = Err("no counter".into());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let rc = run_vm_inspect(&ctx, &hv, &plan_path, &mut out, &mut err);
    assert_eq!(rc, VM_EXIT_FAILED);
    let rep: VmInspectReport = serde_json::from_slice(&out).unwrap();
    assert!(rep.drops.is_none());
    assert_eq!(
        rep.errors.get("drops").map(String::as_str),
        Some("no counter")
    );

    // Missing plan file returns exit 2.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let rc = run_vm_inspect(
        &ctx,
        &hv,
        &dir.path().join("missing.json"),
        &mut out,
        &mut err,
    );
    assert_eq!(rc, VM_EXIT_USAGE);
}

#[test]
fn win_engine_set_media_status_and_multi_instance_seam() {
    let dir = test_dir();
    let opened = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
    let opened_c = opened.clone();

    // pick_image rejects N/SingleLanguage editions (`wim.go:112-125`).
    assert!(
        pick_image(
            &[WimImage {
                index: 1,
                name: "Windows 11 Home N".into(),
                edition_id: "CoreN".into(),
            }],
            "home"
        )
        .is_err()
    );

    let id = InstanceId::parse("work-2").unwrap();
    let engine = WinVmEngine::new(
        id.clone(),
        Some(dir.path().to_path_buf()),
        Box::new(|_, _| {
            Ok(vec![
                WimImage {
                    index: 1,
                    name: "Windows 11 Home".into(),
                    edition_id: "Core".into(),
                },
                WimImage {
                    index: 6,
                    name: "Windows 11 Pro".into(),
                    edition_id: "Professional".into(),
                },
            ])
        }),
        Box::new(|| HostVerdict {
            eligible: true,
            reason: String::new(),
        }),
        Box::new(move |_, vm| {
            opened_c.lock().unwrap().push(vm.to_owned());
            Ok(())
        }),
    );

    assert_eq!(engine.instance_id(), id);
    assert_eq!(engine.names(), &instance_names(&id));

    let ctx = Ctx::background();
    let st = engine.status(&ctx);
    assert_eq!(st.platform, "windows");
    assert!(st.available);
    assert!(st.media_editable);
    assert!(st.needs_media);
    assert_eq!(st.fence, FENCE_UNPROVEN);

    // OpenScreen refuses when no plan exists; Start/Stop refuse on Windows (`engine.go:550-565`).
    assert!(engine.open_screen(&ctx, "earnfm").is_err());
    assert!(engine.start(&ctx).is_err());
    assert!(engine.stop(&ctx).is_err());

    // Valid media clears needs_media.
    engine
        .set_media(&ctx, r"C:\ISO\Win11.iso", "pro", &synthetic_key())
        .unwrap();
    assert_eq!(engine.media().unwrap().image_index, 6);
    assert!(!engine.status(&ctx).needs_media);

    // With a plan present, OpenScreen targets the instance's VM name,
    // and missing status.json reports unknown (not held).
    save_plan_file(dir.path(), &sample_plan()).unwrap();
    let st2 = engine.status(&ctx);
    assert_eq!(st2.network, NET_UNKNOWN);
    assert_eq!(st2.fence, FENCE_UNKNOWN);
    engine.open_screen(&ctx, "earnfm").unwrap();
    assert_eq!(*opened.lock().unwrap(), vec!["CashPilot-VM-work-2"]);

    assert!(
        engine
            .place(&ctx, "earnfm", Placement::Vm, &|_, _| {})
            .is_err()
    );
}

#[test]
fn b2_go_journal_rejects_replaced_log_foreign_root_and_traversal() {
    use cashpilot_securevm_windows::{artifact_id, read_artifact_records, write_journaled_atomic};
    let dir = test_dir();
    let d = dir.path();
    let log = d.join(".cashpilot-files.jsonl");
    let root = artifact_id(d).unwrap();
    std::fs::write(&log, "").unwrap();
    let path = d.join("guard/test");
    std::fs::create_dir(d.join("guard")).unwrap();
    std::fs::write(&path, b"test").unwrap();
    let first = serde_json::json!({"root":root,"path":".cashpilot-files.jsonl","id":artifact_id(&log).unwrap()});
    let row =
        serde_json::json!({"root":root,"path":"guard\\test","id":artifact_id(&path).unwrap()});
    let journal = format!("{first}\r\n{row}\r\n");
    std::fs::write(&log, &journal).unwrap();
    check_journaled_file(d, &path).unwrap();
    assert_eq!(artifact_id(d).unwrap(), root);
    for bad in [
        serde_json::json!({"root":"other","path":"a"}),
        serde_json::json!({"root":root,"path":"../escape"}),
    ] {
        std::fs::write(&log, format!("{journal}{bad}\n")).unwrap();
        assert!(read_artifact_records(d).is_err());
    }
    std::fs::rename(&log, d.join("original")).unwrap();
    std::fs::write(&log, &journal).unwrap();
    assert!(write_journaled_atomic(d, "status.json", b"bad", 0o644).is_err());
}

#[test]
fn b4_disk_only_and_capture_leftovers_survive_retry() {
    let dir = test_dir();
    let mut p = sample_plan();
    let disk = r"C:\ProgramData\CashPilot\vm-test\CashPilot-VM.vhdx";
    p.disk = Some(OwnedDisk {
        path: disk.into(),
        id: "1".repeat(48),
        folder_id: "2".repeat(48),
    });
    save_plan_file(dir.path(), &p).unwrap();
    let folder = dir.path().join("proof");
    std::fs::create_dir(&folder).unwrap();
    record_artifact(dir.path(), "proof").unwrap();
    std::fs::write(folder.join("capture.etl"), "active").unwrap();
    record_artifact(dir.path(), "proof/capture.etl").unwrap();
    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    {
        let mut s = hv.0.lock().unwrap();
        s.inventory = Ok(Inventory::default());
        s.disk_left.push(disk.into());
        s.capture = true;
    }
    let deps = RemoveDeps::new(&hv, dir.path());
    let (res, err) = remove_vm(&Ctx::background(), &deps, &p.names);
    err.unwrap();
    assert!(hv.0.lock().unwrap().removed_vm);
    let left = res.left.unwrap().join(" ");
    assert!(left.contains(disk) && left.contains("pktmon"));
    assert!(folder.join("capture.etl").exists());
    assert!(dir.path().join(PLAN_FILE).exists());
    // A verified capture can go while a busy disk still needs its plan.
    hv.0.lock().unwrap().capture = false;
    remove_vm(&Ctx::background(), &deps, &p.names).1.unwrap();
    assert!(!folder.exists() && dir.path().join(PLAN_FILE).exists());
    {
        let mut s = hv.0.lock().unwrap();
        s.disk_left.clear();
        s.inventory.as_mut().unwrap().switches.push(OwnedObject {
            id: p.switch_id.clone(),
            owner: p.owner.clone(),
            ports: vec!["another-vm".into()],
        });
    }
    let (kept, result) = remove_vm(&Ctx::background(), &deps, &p.names);
    result.unwrap();
    assert!(kept.kept.unwrap().join(" ").contains("another-vm"));
    assert!(dir.path().join(PLAN_FILE).exists());
    hv.0.lock().unwrap().inventory.as_mut().unwrap().switches[0]
        .ports
        .clear();
    remove_vm(&Ctx::background(), &deps, &p.names).1.unwrap();
    assert!(!dir.path().join(PLAN_FILE).exists());
}

#[test]
fn b7_go_nil_own_ip_map_preserves_cut_and_disconnect_identity() {
    let dir = test_dir();
    let p = sample_plan();
    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    let state = serde_json::json!({"ownIps":{"seen":null,"filled":false},"drops":{"last":null,"total":5},
        "vmId":p.vm_id,"owner":p.owner,"adapterId":p.adapter_id,"names":p.names,"cut":true,"cutChanges":null,"denied":null});
    std::fs::write(dir.path().join("state.json"), state.to_string()).unwrap();
    std::fs::write(dir.path().join(PLAN_FILE), "{").unwrap();
    let guard = GuardEngine::new(&hv, dir.path());
    assert!(guard.load_state().cut);
    assert_eq!(guard.load_state().drops.total, 5);
    guard.boot_status(&Ctx::background());
    assert_eq!(hv.0.lock().unwrap().disconnects, 1);
}

#[test]
fn b8_guard_requires_matching_adapter_and_only_removes_recorded_rows() {
    let old: IpAddr = "203.0.113.10".parse().unwrap();
    let prefix = Prefix::new(old, 32).unwrap();
    let ctx = Ctx::background();
    for case in ["unread", "moved", "inbound"] {
        let dir = test_dir();
        let p = sample_plan();
        save_plan_file(dir.path(), &p).unwrap();
        let hv = FakeHv::clean(&p, old);
        {
            let mut s = hv.0.lock().unwrap();
            let live = s.live.as_mut().unwrap();
            let deny = live.acls.iter_mut().find(|a| a.remote == prefix).unwrap();
            deny.direction = "Inbound".into();
            match case {
                "unread" => live.port_acls = None,
                "moved" => live.adapters[0].id = "replacement".into(),
                _ => {}
            }
        }
        let mut guard = GuardEngine::new(&hv, dir.path());
        let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        guard.clock = Box::new(FakeClock::at(now.fixed_offset()));
        guard.echo = Some(Box::new(move |_| vec![old]));
        guard.pass_status(&ctx);
        if case != "inbound" {
            assert_eq!(hv.0.lock().unwrap().add_calls, 0);
            continue;
        }
        assert_eq!(hv.0.lock().unwrap().add_calls, 1);
        let recorded = guard.load_state().port_acls;
        assert_eq!(recorded.len(), 2);
        {
            let mut s = hv.0.lock().unwrap();
            let mut foreign = recorded[0].clone();
            foreign.id = "foreign".into();
            s.live
                .as_mut()
                .unwrap()
                .port_acls
                .as_mut()
                .unwrap()
                .push(foreign);
        }
        guard.clock = Box::new(FakeClock::at(
            (now + chrono::Duration::hours(25)).fixed_offset(),
        ));
        guard.echo = Some(Box::new(|_| vec!["198.51.100.20".parse().unwrap()]));
        guard.pass_status(&ctx);
        assert_eq!(hv.0.lock().unwrap().removed_rows, recorded);
    }
}

#[test]
fn b2_b6_adopt_go_product_plan_and_journal() {
    // Unmodified internal/winvm/testdata fixture from 9aeb83bc.
    let body = include_bytes!("fixtures/desired-product.golden.json");
    let p = load_plan(body).unwrap();
    assert_eq!(p.names, product_names());
    assert_eq!(p.marshal().unwrap(), body);
    let dir = test_dir();
    provision_directory(dir.path()).unwrap();
    let plan = dir.path().join(PLAN_FILE);
    std::fs::write(&plan, body).unwrap();
    record_artifact(dir.path(), PLAN_FILE).unwrap();
    save_plan_file(dir.path(), &p).unwrap();
    check_journaled_file(dir.path(), &plan).unwrap();
    check_created_directory(dir.path()).unwrap();
}

/// The plan of install `n`, and the PC in one case of the Undo test. Each
/// install has its own owner.
fn undo_plan(n: usize) -> Plan {
    let mut p = sample_plan();
    p.owner = format!("{n:032x}");
    p.added_admin_sids = vec![TEST_USER_SID.into()];
    p.guardian_id = "c".repeat(64);
    p
}
fn undo_host(case: &str, p: Plan) -> FakeHv {
    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    {
        let mut s = hv.0.lock().unwrap();
        let inv = s.inventory.as_mut().unwrap();
        inv.guardian = true;
        inv.guardian_id = p.guardian_id;
        match case {
            "a checkpoint" => s.fail_remove_vm = Some("it has a checkpoint".into()),
            "no plan and no VM" => *inv = Inventory::default(),
            "a foreign rule" => inv.firewall.push(OwnedObject {
                id: "foreign-rule".into(),
                ..OwnedObject::default()
            }),
            "a shared guardian" => inv.guardian_vms.push("another-vm".into()),
            _ => {}
        }
    }
    hv
}

const REMOVE_IN: &str = "CPD_TEST_REMOVE_IN";
const REMOVE_CASE: &str = "CPD_TEST_REMOVE_CASE";

/// Not a test of its own: the program that [`RemoveRole`] starts. It ends with
/// the exit code of the real remove role.
#[test]
fn the_remove_role_runs_here() {
    let Some(dir) = std::env::var_os(REMOVE_IN) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let raw = std::fs::read(dir.join(PLAN_FILE)).unwrap_or_default();
    let p = load_plan(&raw).unwrap_or_else(|_| undo_plan(0));
    let hv = undo_host(&std::env::var(REMOVE_CASE).unwrap(), p);
    let code = run_vm_remove(
        &Ctx::background(),
        &product_names().data_dir,
        |_| {
            let mut d = RemoveDeps::new(&hv, &dir);
            d.action = action_from_env();
            d
        },
        &mut std::io::stderr(),
    );
    std::process::exit(code);
}

/// The admin step of Undo with the real role behind it. Like the bootstrap, it
/// copies the program into the guard folder, records the copy, runs it from
/// there, and deletes it and its own script afterwards.
struct RemoveRole {
    case: &'static str,
    dir: std::path::PathBuf,
}

impl RoleLauncher for RemoveRole {
    fn user_sid(&self) -> Result<String, String> {
        Ok(TEST_USER_SID.into())
    }
    fn run(&self, stub: &SecureVmStub, _hold: std::fs::File) -> Result<(), RoleError> {
        let action = stub.args.iter().find(|a| a.0 == "Action").unwrap();
        assert_eq!(stub.script_name, "remove.ps1");
        assert_eq!(stub.data_dir, product_names().data_dir);
        let guard = self.dir.join("guard");
        let bootstrap = guard.join(format!(".{}.remove.ps1", "0a".repeat(16)));
        std::fs::copy(&stub.script, &bootstrap).unwrap();
        let exe = format!(".remove-exe.{}.exe", "2c".repeat(16));
        let copy = guard.join(&exe);
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        record_artifact(&self.dir, &format!("guard/{exe}")).unwrap();
        let out = std::process::Command::new(&copy)
            .args(["--exact", "the_remove_role_runs_here", "--nocapture"])
            .env(REMOVE_IN, &self.dir)
            .env(REMOVE_CASE, self.case)
            .env("CPD_VM_ACTION", &action.1)
            .output()
            .unwrap();
        // The role leaves the running program to the bootstrap.
        std::fs::remove_file(copy).unwrap();
        std::fs::remove_file(bootstrap).unwrap();
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(!text.contains("panicked"), "{}: {text}", self.case);
        match out.status.code().unwrap() {
            0 => Ok(()),
            code => Err(RoleError::Exit(code as u32)),
        }
    }
}

/// A keychain the test can still read while the engine owns it.
struct SharedKeychain(std::sync::Arc<FakeKeychain>);

impl Keychain for SharedKeychain {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        self.0.get(service, account)
    }
    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        self.0.set(service, account, value)
    }
    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        self.0.delete(service, account)
    }
    fn is_always_present(&self) -> bool {
        self.0.is_always_present()
    }
    fn account_lock_path(&self) -> Result<Option<std::path::PathBuf>, String> {
        self.0.account_lock_path()
    }
}

#[test]
fn undo_deletes_the_passwords_only_after_remove_confirmed_that_all_is_gone() {
    use std::sync::Arc;
    // What the PC has, and a line of the report. No line means all is gone.
    let cases: [(&str, Option<&str>); 12] = [
        ("all of it", None),
        ("no plan", Some("the VM 11111111")),
        ("no plan and no VM", Some("no desired.json")),
        ("a replaced file", Some("trace.etl (left on disk)")),
        ("a foreign rule", Some("foreign-rule")),
        ("a shared guardian", Some("other VMs use it")),
        ("an old bootstrap", Some(".remove.ps1 (left on disk)")),
        ("an unknown folder", Some("photos (left on disk)")),
        ("a foreign VM folder", Some("dd (left on disk)")),
        ("a checkpoint", Some("VM: it has a checkpoint")),
        ("no report", Some("could not save its report")),
        ("an unreadable plan", Some("")),
    ];
    for (case, want) in cases {
        let dir = test_dir();
        let tmp = test_dir();
        let d = dir.path();
        let p = undo_plan(0);
        // The folders of a real install.
        provision_directory(d).unwrap();
        guard_folder(d);
        let vm = d.join(format!("vm-{}", "0c".repeat(16)));
        private_folder(&vm, &format!("{}:", p.owner)).unwrap();
        guard_copy(d);
        if !case.starts_with("no plan") {
            save_plan_file(d, &p).unwrap();
        }
        match case {
            "an unknown folder" => std::fs::create_dir(d.join("photos")).unwrap(),
            "a foreign VM folder" => {
                let vm = d.join(format!("vm-{}", "dd".repeat(16)));
                private_folder(&vm, "another-owner:").unwrap();
            }
            "a replaced file" => {
                std::fs::write(d.join("trace.etl"), "ours").unwrap();
                record_artifact(d, "trace.etl").unwrap();
                std::fs::write(d.join("new"), "other").unwrap();
                std::fs::rename(d.join("new"), d.join("trace.etl")).unwrap();
            }
            "no report" => std::fs::create_dir(d.join(RECEIPT_FILE)).unwrap(),
            "an old bootstrap" => {
                let old = format!("guard/.{}.remove.ps1", "1b".repeat(16));
                std::fs::write(d.join(old), "").unwrap();
            }
            "an unreadable plan" => std::fs::write(d.join(PLAN_FILE), "{").unwrap(),
            _ => {}
        }
        let kc = Arc::new(FakeKeychain::default());
        let store = SecureVmPasswords::new(&*kc, &InstanceId::DEFAULT);
        store.set("x", "y").unwrap();
        let exe = tmp.path().join("CashPilot.exe");
        std::fs::write(&exe, "exe").unwrap();
        let engine = WinVmEngine::new(
            InstanceId::DEFAULT,
            Some(d.to_path_buf()),
            Box::new(|_, _| Ok(Vec::new())),
            Box::new(HostVerdict::default),
            Box::new(|_, _| Ok(())),
        )
        .with_roles(Roles {
            exe,
            temp_dir: tmp.path().to_path_buf(),
            keychain: Box::new(SharedKeychain(kc.clone())),
            launcher: Arc::new(RemoveRole {
                case,
                dir: d.to_path_buf(),
            }),
            poll: Duration::from_millis(1),
            setup_wait: Duration::from_secs(60),
            remove_wait: Duration::from_secs(60),
        });
        let app = SecureVmBindings::new("windows", "en").with_default_engine(Arc::new(engine));
        let end = app.secure_vm_undo(&Ctx::background());
        let kept = store.get().unwrap() == ("x".into(), "y".into());
        assert_eq!(kept, want.is_some(), "{case}: {end:?}");
        match want {
            None => {
                assert!(end.unwrap().left.is_none(), "{case}");
                // Only what every install shares is still there.
                let empty = || {
                    let mut names: Vec<_> = [d, &d.join("guard")]
                        .iter()
                        .flat_map(|dir| std::fs::read_dir(dir).unwrap())
                        .map(|e| e.unwrap().file_name().into_string().unwrap())
                        .collect();
                    names.sort();
                    let marker = cashpilot_securevm_windows::DIR_MARKER_FILE;
                    assert_eq!(names, [marker, marker, "guard"], "{case}");
                };
                empty();
                // The next install has another owner, and goes as completely.
                let p = undo_plan(1);
                let vm = d.join(format!("vm-{}", "1c".repeat(16)));
                private_folder(&vm, &format!("{}:", p.owner)).unwrap();
                guard_copy(d);
                save_plan_file(d, &p).unwrap();
                store.set("x", "y").unwrap();
                let end = app.secure_vm_undo(&Ctx::background()).unwrap();
                assert!(end.left.is_none(), "{end:?}");
                assert_eq!(store.get().unwrap(), Default::default());
                empty();
            }
            Some(line) if case == "no report" => {
                let e = end.unwrap_err();
                assert!(e.contains(line), "{e}");
            }
            Some(line) => {
                let r = end.unwrap();
                let all = [r.kept, r.left].map(Option::unwrap_or_default).concat();
                assert!(all.iter().any(|l| l.contains(line)), "{case}: {all:?}");
                // The script that ran this role is not a leftover. Of two
                // scripts nobody can tell which one that is.
                let own = all.iter().any(|l| l.contains("0a0a0a"));
                assert_eq!(own, case == "an old bootstrap", "{case}: {all:?}");
            }
        }
    }
}

#[test]
fn setup_ends_well_only_when_its_proof_was_saved_and_the_app_told() {
    let guard_rel = format!("guard/.setup-params.{}.json", "0a".repeat(16));
    let action = "5e".repeat(16);
    let setup = |dir: &std::path::Path| {
        let sp = SetupParams {
            version: SETUP_PARAMS_VERSION,
            iso: r"C:\ISO\Win11.iso".into(),
            image_index: 6,
            product_key: synthetic_key(),
            admin_password: synthetic_pw("admin"),
            earner_password: synthetic_pw("earner"),
            user_sid: TEST_USER_SID.into(),
            approve_network: true,
            ..SetupParams::default()
        };
        let params = dir.join(&guard_rel);
        std::fs::write(&params, serde_json::to_vec(&sp).unwrap()).unwrap();
        record_artifact(dir, &guard_rel).unwrap();
        let hv = FakeHv::clean(&sample_plan(), "203.0.113.10".parse().unwrap());
        hv.0.lock().unwrap().inventory = Ok(Inventory {
            host_build: "26100.2033".into(),
            installed_ram: 16 << 30,
            free_ram: 9 << 30,
            gcs: Some(vec![]),
            ..Inventory::default()
        });
        let mut err = Vec::new();
        let code = run_vm_setup_for(
            &Ctx::background(),
            &params,
            &product_names(),
            dir,
            |n| {
                let mut d = BuildDeps::new(&hv, dir, n.guard_exe());
                d.action = action.clone();
                d
            },
            &mut err,
        );
        (code, String::from_utf8(err).unwrap())
    };
    let installed = || {
        let dir = test_dir();
        provision_directory(dir.path()).unwrap();
        guard_folder(dir.path());
        guard_copy(dir.path());
        dir
    };
    // The app gets the proof of its own action.
    let dir = installed();
    let (code, err) = setup(dir.path());
    assert_eq!(code, VM_EXIT_OK, "{err}");
    let raw = std::fs::read(dir.path().join(RECEIPT_FILE)).unwrap();
    let r: Receipt = serde_json::from_slice(&raw).unwrap();
    assert_eq!(r.action, action);
    let saved = read_proof_doc(&dir.path().join(PROOF_FILE)).unwrap();
    assert!(saved.green && r.proof == Some(saved));
    // Without that it does not end well.
    let dir = installed();
    std::fs::create_dir(dir.path().join(RECEIPT_FILE)).unwrap();
    let (code, err) = setup(dir.path());
    assert_eq!(code, VM_EXIT_FAILED, "{err}");
    assert!(err.contains("the app cannot be told"), "{err}");
    let dir = installed();
    // An earlier green proof that this install did not record cannot be
    // replaced, so the new one is not saved.
    let old = cashpilot_securevm_windows::ProofDoc {
        version: 1,
        at: GoTime::parse("2026-12-20T10:00:00Z").unwrap(),
        green: true,
        reason: String::new(),
        steps: Some(all_mandatory_green_steps()),
    };
    let path = dir.path().join(PROOF_FILE);
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    let (code, err) = setup(dir.path());
    assert_eq!(code, VM_EXIT_FAILED, "{err}");
    assert!(err.contains("setup failed: proof.json"), "{err}");
    assert_eq!(read_proof_doc(&path).unwrap(), old);
}

/// A PC without any of our objects, and what Setup needs to make them.
fn new_install(dir: &std::path::Path) -> (FakeHv, SetupParams) {
    let hv = FakeHv::clean(&sample_plan(), "203.0.113.10".parse().unwrap());
    {
        let mut s = hv.0.lock().unwrap();
        s.journal = Some(dir.to_path_buf());
        s.inventory = Ok(Inventory {
            host_build: "26100.2033".into(),
            installed_ram: 16 << 30,
            free_ram: 9 << 30,
            gcs: Some(vec![]),
            ..Inventory::default()
        });
    }
    let sp = SetupParams {
        version: SETUP_PARAMS_VERSION,
        iso: r"C:\ISO\Win11.iso".into(),
        image_index: 6,
        product_key: synthetic_key(),
        time_zone: "UTC".into(),
        admin_password: synthetic_pw("admin"),
        earner_password: synthetic_pw("earner"),
        user_sid: TEST_USER_SID.into(),
        approve_network: true,
        ..SetupParams::default()
    };
    (hv, sp)
}

/// Each object is made, and then the plan cannot be saved. The next Setup and a
/// Remove both know it by its exact identity. Nothing is left, and nothing blocks.
#[test]
fn an_object_whose_identity_was_not_saved_is_taken_back() {
    let (rule, guardian) = ("a".repeat(64), "b".repeat(64));
    let disk = "0".repeat(48);
    for (kind, want) in [
        ("switch", vec![format!("switch {TEST_SWITCH_ID}")]),
        ("nat", vec!["nat nat-id-1".into()]),
        ("firewall", vec![format!("firewall {rule}")]),
        ("guardian", vec![]),
        ("disk", vec![format!("vm   {disk}")]),
        (
            "vm",
            vec![format!("vm {TEST_VM_ID} {TEST_ADAPTER_ID} {disk}")],
        ),
    ] {
        for remove in [false, true] {
            let dir = test_dir();
            let (hv, sp) = new_install(dir.path());
            let deps = BuildDeps::new(&hv, dir.path(), product_names().guard_exe());
            let ctx = Ctx::background();
            hv.0.lock().unwrap().unsaved = Some(kind);
            let e = build_vm(&ctx, &deps, &sp).unwrap_err().to_string();
            assert!(e.contains("unrecorded file: desired.json"), "{kind}: {e}");
            swap_file(dir.path(), PLAN_FILE);
            if kind == "disk" {
                // The script ended between the disk and the VM.
                hv.0.lock().unwrap().inventory.as_mut().unwrap().vms.clear();
                let log = dir
                    .path()
                    .join(cashpilot_securevm_windows::ARTIFACT_LOG_NAME);
                let text = std::fs::read_to_string(&log).unwrap();
                let vm = text.lines().position(|l| l.contains(r#"\\vm","#)).unwrap();
                let lines: Vec<_> = text.lines().collect();
                std::fs::write(&log, [&lines[..vm], &[""]].concat().join("\n")).unwrap();
            }
            hv.0.lock().unwrap().taken_back.clear();
            if remove {
                let (res, end) =
                    remove_vm(&ctx, &RemoveDeps::new(&hv, dir.path()), &product_names());
                end.unwrap_or_else(|e| panic!("{kind}: {e}"));
                assert_eq!(res.left, None, "{kind}");
                assert!(!dir.path().join(PLAN_FILE).exists(), "{kind}");
            } else {
                let done = build_vm(&ctx, &deps, &sp).unwrap_or_else(|e| panic!("{kind}: {e}"));
                assert_eq!(done.plan.unwrap().guardian_id, guardian, "{kind}");
            }
            let taken = hv.0.lock().unwrap().taken_back.clone();
            assert!(taken.starts_with(&want), "{kind}: {taken:?}");
            if !remove {
                assert_eq!(taken, want, "{kind}");
                hv.0.lock().unwrap().taken_back.clear();
                build_vm(&ctx, &deps, &sp).unwrap();
                // A finished object is on record too, and it stays.
                assert!(hv.0.lock().unwrap().taken_back.is_empty(), "{kind}");
            }
        }
    }
}

/// An object that cannot be taken back stops Setup, and Remove keeps its record.
#[test]
fn an_object_that_stays_keeps_its_record() {
    let dir = test_dir();
    let (hv, sp) = new_install(dir.path());
    let deps = BuildDeps::new(&hv, dir.path(), product_names().guard_exe());
    let ctx = Ctx::background();
    hv.0.lock().unwrap().unsaved = Some("vm");
    build_vm(&ctx, &deps, &sp).unwrap_err();
    swap_file(dir.path(), PLAN_FILE);
    hv.0.lock().unwrap().disk_left = vec!["disk.vhdx".into()];
    let e = build_vm(&ctx, &deps, &sp).unwrap_err().to_string();
    assert!(e.contains("VM: disk.vhdx"), "{e}");
    let (_, end) = remove_vm(&ctx, &RemoveDeps::new(&hv, dir.path()), &product_names());
    assert!(end.unwrap_err().contains("VM: disk.vhdx"));
    assert!(dir.path().join(PLAN_FILE).exists());
    hv.0.lock().unwrap().disk_left.clear();
    hv.0.lock().unwrap().taken_back.clear();
    let (_, end) = remove_vm(&ctx, &RemoveDeps::new(&hv, dir.path()), &product_names());
    end.unwrap();
    assert!(hv.0.lock().unwrap().taken_back[0].starts_with(&format!("vm {TEST_VM_ID}")));
    assert!(!dir.path().join(PLAN_FILE).exists());
}

/// Rows of a batch that failed are ours, for Setup and for Remove. A row without a
/// record is not, even with our name.
#[test]
fn the_rows_of_a_failed_batch_are_ours() {
    for (remove, foreign) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = test_dir();
        let (hv, sp) = new_install(dir.path());
        let deps = BuildDeps::new(&hv, dir.path(), product_names().guard_exe());
        let ctx = Ctx::background();
        hv.0.lock().unwrap().fail_after_acls = true;
        let e = build_vm(&ctx, &deps, &sp).unwrap_err().to_string();
        assert!(e.contains("the batch failed"), "{e}");
        if foreign {
            let mut s = hv.0.lock().unwrap();
            let rows = s.live.as_mut().unwrap().port_acls.as_mut().unwrap();
            let mut row = rows[0].clone();
            row.id = "other".into();
            rows.push(row);
        }
        if remove {
            let (res, end) = remove_vm(&ctx, &RemoveDeps::new(&hv, dir.path()), &product_names());
            end.unwrap();
            assert_eq!(res.left.is_some(), foreign, "{:?}", res.left);
        } else {
            let end = build_vm(&ctx, &deps, &sp)
                .map(drop)
                .map_err(|e| e.to_string());
            let want = "unrecorded or changed ACL".to_owned();
            assert_eq!(end, if foreign { Err(want) } else { Ok(()) });
        }
    }
}

/// The guard adds a Deny and cannot save its state. A later pass still knows the
/// rows, and removes them when the address is gone.
#[test]
fn a_deny_whose_state_was_not_saved_still_expires() {
    let old: IpAddr = "203.0.113.10".parse().unwrap();
    let gone = Prefix::new(old, 32).unwrap();
    let dir = test_dir();
    let p = sample_plan();
    save_plan_file(dir.path(), &p).unwrap();
    let hv = FakeHv::clean(&p, old);
    {
        let mut s = hv.0.lock().unwrap();
        s.journal = Some(dir.path().to_path_buf());
        s.live.as_mut().unwrap().acls.retain(|a| a.remote != gone);
    }
    let mut guard = GuardEngine::new(&hv, dir.path());
    let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let ctx = Ctx::background();
    let mut pass = |hours: i64, ip: IpAddr| {
        let at = now + chrono::Duration::hours(hours);
        guard.clock = Box::new(FakeClock::at(at.fixed_offset()));
        guard.echo = Some(Box::new(move |_| vec![ip]));
        guard.pass_status(&ctx);
        guard.load_state().port_acls
    };
    let other = "198.51.100.20".parse().unwrap();
    // A first pass makes the state file. The address comes with the second one.
    pass(-30, other);
    swap_file(dir.path(), "state.json");
    pass(0, old);
    swap_file(dir.path(), "state.json");
    let rows = |rows: Vec<PortAcl>| -> Vec<_> {
        rows.into_iter()
            .filter(|r| r.prefix() == Some(gone))
            .collect()
    };
    let recorded = rows(pass(1, old));
    assert_eq!(recorded.len(), 2, "the rows are not in the state");
    hv.0.lock().unwrap().removed_rows.clear();
    pass(30, other);
    assert_eq!(rows(hv.0.lock().unwrap().removed_rows.clone()), recorded);
}
