//! Go `9aeb83bc` parity tests for `securevm-windows` (DESKTOP.md rows R16–R19,
//! plus Windows app-side `WinVmEngine` for R01, R03, R09–R11).

use cashpilot_desktop_app::securevm::{Placement, SecureVmEngine};
use cashpilot_securevm_core::{Ctx, FakeClock, GoTime, InstanceId};
use cashpilot_securevm_windows::build::{
    BuildDeps, RemoveDeps, SETUP_PARAMS_VERSION, SetupParams, parse_setup_params, save_plan_file,
};
use cashpilot_securevm_windows::cli::{
    VM_EXIT_FAILED, VM_EXIT_OK, VM_EXIT_PROOF_FAILED, VM_EXIT_USAGE, run_vm_guard,
};
use cashpilot_securevm_windows::diff::{Inputs, Mode, decide, diff, enhanced_session_label};
use cashpilot_securevm_windows::engine::{HostVerdict, WinVmEngine};
use cashpilot_securevm_windows::guard::{GuardEngine, write_proof_lock};
use cashpilot_securevm_windows::host::{
    Builder, Guarder, Inventory, KnownIds, OwnedObject, ProofCleanup, Reader, StepResult,
    SwitchCreated, VmCreated, WimImage, block_firewall_id,
};
use cashpilot_securevm_windows::inspect::{
    VmInspectReport, run_vm_inspect, run_vm_remove, run_vm_setup, run_vm_setup_for, vm_setup_main,
};
use cashpilot_securevm_windows::names::{Names, instance_names, product_names};
use cashpilot_securevm_windows::types::{
    Acl, CurrentNetwork, DropSample, DropTracker, Dynamic, Egress, EsPolicy, FENCE_CUT, FENCE_HELD,
    FENCE_REPROVE, FENCE_UNPROVEN, HostNet, Interface, LiveAdapter, LiveNat, LiveRule, LiveState,
    NET_CONNECTED, NET_DISCONNECTED, NETWORK_METERED, NETWORK_UNAPPROVED, Neighbor, NetworkId,
    OwnIps, OwnedDisk, PLAN_FILE, Plan, PlanOptions, PortAcl, Prefix, Prefs, Route, STATUS_FILE,
    Usage, egress_samples, full_tunnel, host_denies, load_plan, network_ok, new_plan,
    normalize_mac, parse_prefs, parse_status, pick_subnet, read_status, subnet_collision,
};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Mutex;

const TEST_VM_ID: &str = "11111111-2222-3333-4444-555555555555";
const TEST_ADAPTER_ID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const TEST_SWITCH_ID: &str = "99999999-8888-7777-6666-555555555555";
const TEST_OWNER: &str = "0123456789abcdef0123456789abcdef";
const TEST_USER_SID: &str = "S-1-5-21-1000-2000-3000-1001";

fn synthetic_pw(tag: &str) -> String {
    format!("TestOnly-{tag}-9999")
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
    disconnects: usize,
    connects: usize,
    starts: usize,
    unregistered_task: bool,
    removed_vm: bool,
    removed_switch: bool,
    removed_nat: bool,
    removed_firewall: bool,
}

struct FakeHv(Mutex<FakeHvState>);

impl FakeHv {
    fn clean(p: &Plan, own_ip: IpAddr) -> Self {
        let h = clean_host_net();
        let dyn_d = Dynamic {
            host_addrs: host_denies(&h, &p.switch_id),
            on_link: Vec::new(),
            own_ips: vec![Prefix::new(own_ip, 32).unwrap()],
            tunnels: Vec::new(),
        };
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
            proof_steps: vec![
                StepResult {
                    id: "lan-tcp".into(),
                    kind: "green".into(),
                    outcome: "held".into(),
                    detail: "blocked".into(),
                },
                StepResult {
                    id: "egress".into(),
                    kind: "function".into(),
                    outcome: "stayed-green".into(),
                    detail: "ok".into(),
                },
            ],
            disconnects: 0,
            connects: 0,
            starts: 0,
            unregistered_task: false,
            removed_vm: false,
            removed_switch: false,
            removed_nat: false,
            removed_firewall: false,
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
        s.disconnects += 1;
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
        if let Ok(ref mut l) = s.live {
            if let Some(a) = l.adapters.first_mut() {
                a.switch_id = sw.to_owned();
            }
            l.switch_ports = 1;
        }
        Ok(())
    }
    fn start(&self, _: &Ctx, _: &str, _: &str) -> Result<(), String> {
        self.0.lock().unwrap().starts += 1;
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
        if let Ok(ref mut l) = s.live {
            for &pr in ps {
                l.acls.push(Acl {
                    action: action.to_owned(),
                    direction: "Both".into(),
                    remote: pr,
                });
            }
        }
        Ok(ps
            .iter()
            .enumerate()
            .map(|(i, pr)| PortAcl {
                id: format!("acl-{i}"),
                name: format!("{}-{i}", p.owner),
                direction: 1,
                action: 2,
                applicability: 2,
                acl_type: if pr.is_v4() { 2 } else { 3 },
                local: String::new(),
                local_bits: 0,
                remote: pr.addr().to_string(),
                remote_bits: pr.bits(),
            })
            .collect())
    }
    fn remove_port_acls(&self, _: &Ctx, _: &Plan, rows: &[PortAcl]) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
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
        _: &str,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<SwitchCreated, String> {
        Ok(SwitchCreated {
            id: TEST_SWITCH_ID.into(),
            management_adapter_id: "mgmt-1".into(),
            assigned_mac: "00155DAABBCC".into(),
            vnic_if_index: 12,
        })
    }
    fn ensure_nat(&self, _: &Ctx, _: &Names, _: Prefix, _: &str) -> Result<String, String> {
        Ok("nat-id-1".into())
    }
    fn create_vm(&self, _: &Ctx, _: &Plan, _: &str, _: &str) -> Result<VmCreated, String> {
        Ok(VmCreated {
            vm_id: TEST_VM_ID.into(),
            adapter_id: TEST_ADAPTER_ID.into(),
            disk: OwnedDisk {
                path: r"C:\ProgramData\CashPilot\vm\disk.vhdx".into(),
                id: "0".repeat(48),
                folder_id: String::new(),
            },
            dvds: Vec::new(),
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
        Ok(p.bindings_off.iter().map(|c| (c.clone(), false)).collect())
    }
    fn ensure_firewall(&self, _: &Ctx, _: &Plan, _: i32) -> Result<String, String> {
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
    fn ensure_guardian(&self, _: &Ctx) -> Result<String, String> {
        Ok("b".repeat(64))
    }
    fn add_hyperv_admin(&self, _: &Ctx, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    fn write_answer_iso(&self, _: &Ctx, _: &str, _: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn boot_keys(&self, _: &Ctx, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn eject_dvds(
        &self,
        _: &Ctx,
        _: &str,
        _: &str,
        _: &[cashpilot_securevm_windows::OwnedDvd],
    ) -> Result<(), String> {
        Ok(())
    }
    fn register_guard_task(&self, _: &Ctx, _: &Names, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn start_guard_task(&self, _: &Ctx, _: &Names, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn run_proof(&self, _: &Ctx, _: &Plan) -> Result<Vec<StepResult>, String> {
        Ok(self.0.lock().unwrap().proof_steps.clone())
    }
    fn unregister_guard_task(&self, _: &Ctx, _: &Names, _: &str) -> Result<(), String> {
        self.0.lock().unwrap().unregistered_task = true;
        Ok(())
    }
    fn remove_vm(&self, _: &Ctx, _: &str, _: &Plan) -> Result<Vec<String>, String> {
        self.0.lock().unwrap().removed_vm = true;
        Ok(Vec::new())
    }
    fn remove_switch(&self, _: &Ctx, _: &Plan) -> Result<String, String> {
        self.0.lock().unwrap().removed_switch = true;
        Ok(String::new())
    }
    fn remove_nat(&self, _: &Ctx, _: &Names, _: Prefix, _: &str) -> Result<String, String> {
        self.0.lock().unwrap().removed_nat = true;
        Ok(String::new())
    }
    fn remove_firewall(&self, _: &Ctx, _: &Plan) -> Result<String, String> {
        self.0.lock().unwrap().removed_firewall = true;
        Ok(String::new())
    }
    fn remove_guardian(&self, _: &Ctx, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn clear_proof(&self, _: &Ctx, _: &Names, _: &str) -> Result<ProofCleanup, String> {
        Ok(ProofCleanup::default())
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

    // PickSubnet skips occupied 172.31.250.0/29 and chooses 172.31.250.8/29.
    let next = pick_subnet(&[Prefix::must("172.31.250.0/29")]).unwrap();
    assert_eq!(next.to_string(), "172.31.250.8/29");

    // MAC normalization rejects multicast & all-zeros.
    assert_eq!(normalize_mac("00:15:5d:0a:0b:0c").unwrap(), "00155D0A0B0C");
    assert!(normalize_mac("000000000000").is_err());
    assert!(normalize_mac("01:00:5e:00:00:01").is_err());
}

#[test]
fn diff_and_decide_match_go_vectors() {
    let p = sample_plan();
    let h = clean_host_net();
    let dyn_d = Dynamic {
        host_addrs: host_denies(&h, &p.switch_id),
        on_link: Vec::new(),
        own_ips: vec![Prefix::must("203.0.113.10/32")],
        tunnels: Vec::new(),
    };
    let mut live = clean_live(&p, &dyn_d, true);
    assert!(diff(&p, &live, &dyn_d).is_empty());
    assert_eq!(enhanced_session_label(&p, false), "off");

    // Tampering with dhcpGuard triggers drift and Decide cuts off.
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

    // Proof lock holds Periodic back without disconnecting, while Boot still disconnects.
    let lock_per = decide(
        Mode::Periodic,
        &Inputs {
            proof_lock: true,
            ..Inputs::default()
        },
    );
    assert!(!lock_per.disconnect);
    assert_eq!(lock_per.reason, "The fence proof is running.");
    let lock_boot = decide(
        Mode::Boot,
        &Inputs {
            proof_lock: true,
            ..Inputs::default()
        },
    );
    assert!(lock_boot.disconnect);
    assert!(!lock_boot.connect);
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

    // FullTunnel & SubnetCollision
    let mut h = clean_host_net();
    assert!(!full_tunnel(&h, TEST_SWITCH_ID).0);
    assert!(!subnet_collision(&h, TEST_SWITCH_ID, Prefix::must("172.31.250.0/29")).0);
    h.addrs.push(Prefix::must("172.31.250.5/29"));
    assert!(subnet_collision(&h, TEST_SWITCH_ID, Prefix::must("172.31.250.0/29")).0);

    // OwnIPs TTL
    let mut own = OwnIps::default();
    let t0 = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    own.observe(t0, &["203.0.113.5".parse().unwrap()]);
    assert!(own.filled);
    assert_eq!(own.active().len(), 1);
    let t1 = t0 + chrono::Duration::hours(25);
    own.observe(t1, &["198.51.100.7".parse().unwrap()]);
    assert_eq!(
        own.active(),
        vec!["198.51.100.7".parse::<IpAddr>().unwrap()]
    );

    // DropTracker baseline, increment, reset, source change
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

    // Prefs strict validation
    assert!(parse_prefs(br#"{"keepOff":true,"uploadLimitMbps":500}"#).is_ok());
    assert!(parse_prefs(br#"{"uploadLimitMbps":100001}"#).is_err());
    assert!(parse_prefs(br#"{"unknown":1}"#).is_err());
}

#[test]
fn r16_vm_guard_boot_pass_cut_and_reprove() {
    let dir = tempfile::tempdir().unwrap();
    let p = sample_plan();
    save_plan_file(dir.path(), &p).unwrap();

    // Write approved prefs
    let prefs = Prefs {
        keep_off: false,
        approved_networks: vec![NetworkId {
            gateway_mac: "AA-BB-CC-DD-EE-01".into(),
            profile_id: "{11111111-1111-1111-1111-111111111111}".into(),
        }],
        upload_limit_mbps: 0,
    };
    std::fs::write(
        dir.path().join("prefs.json"),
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
    assert_eq!(hv.0.lock().unwrap().connects, 1);
    assert_eq!(hv.0.lock().unwrap().starts, 1);

    // Proof lock holds Periodic back without disconnecting.
    write_proof_lock(dir.path(), now).unwrap();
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

    // Status strict parser accepts what guard wrote, rejects unknown fields in v1.
    let raw = std::fs::read(dir.path().join(STATUS_FILE)).unwrap();
    assert!(parse_status(&raw).is_ok());
    assert!(parse_status(br#"{"version":1,"network":"off","fence":"held","bogus":1}"#).is_err());
    // Other versions parse read-only.
    let ro =
        parse_status(br#"{"version":99,"network":"future","fence":"future","extra":1}"#).unwrap();
    assert!(ro.read_only());
}

#[test]
fn r17_vm_setup_params_and_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    let guard_dir = dir.path().join("guard");
    std::fs::create_dir_all(&guard_dir).unwrap();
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

    // Off-Windows usage check matches Go vm_setup.go:60-63.
    let mut err = Vec::new();
    assert_eq!(vm_setup_main("a", "", None, false, &mut err), VM_EXIT_USAGE);
    assert_eq!(
        String::from_utf8_lossy(&err),
        "vm-setup: the Secure VM (Windows 11 Pro) needs Windows 11 with Hyper-V\n"
    );

    // Wrong exe path refused (exit 2).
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

    // Clean build passes (exit 0) when inventory has no foreign objects.
    hv.0.lock().unwrap().inventory = Ok(Inventory {
        host_build: "26100.2033".into(),
        gcs: Some(vec!["{11111111-1111-1111-1111-111111111111}".into()]),
        ..Inventory::default()
    });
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
    assert!(dir.path().join(PLAN_FILE).exists());

    // Proof failure returns exit 3 (VM_EXIT_PROOF_FAILED).
    hv.0.lock().unwrap().proof_steps = vec![StepResult {
        id: "lan-tcp".into(),
        kind: "green".into(),
        outcome: "leak".into(),
        detail: "packet arrived".into(),
    }];
    let dir2 = tempfile::tempdir().unwrap();
    let g2 = dir2.path().join("guard");
    std::fs::create_dir_all(&g2).unwrap();
    let p2 = g2.join(".setup-params.abcdef0123456789abcdef0123456789.json");
    std::fs::write(&p2, &raw).unwrap();
    let mut err = Vec::new();
    let rc = run_vm_setup_for(
        &ctx,
        &p2,
        &product_names(),
        dir2.path(),
        |n| BuildDeps::new(&hv, dir2.path(), n.guard_exe()),
        &mut err,
    );
    assert_eq!(rc, VM_EXIT_PROOF_FAILED);
}

#[test]
fn r18_vm_remove_removes_owned_and_leaves_foreign() {
    let dir = tempfile::tempdir().unwrap();
    let mut p = sample_plan();
    p.added_admin_sids = vec![TEST_USER_SID.into()];
    save_plan_file(dir.path(), &p).unwrap();

    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    // Add a foreign firewall rule to verify it is left alone and reported.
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
    assert_eq!(rc, VM_EXIT_OK);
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
    assert!(!dir.path().join(PLAN_FILE).exists());

    // Bad dir returns exit 2 (VM_EXIT_USAGE).
    let mut out = Vec::new();
    let rc = run_vm_remove(
        &ctx,
        r"C:\Users\someone",
        |_| RemoveDeps::new(&hv, dir.path()),
        &mut out,
    );
    assert_eq!(rc, VM_EXIT_USAGE);
}

#[test]
fn r19_vm_inspect_json_and_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    let p = sample_plan();
    let plan_path = dir.path().join(PLAN_FILE);
    save_plan_file(dir.path(), &p).unwrap();

    let hv = FakeHv::clean(&p, "203.0.113.10".parse().unwrap());
    let ctx = Ctx::background();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let rc = run_vm_inspect(&ctx, &hv, &plan_path, &mut out, &mut err);
    assert_eq!(rc, VM_EXIT_OK, "stderr: {}", String::from_utf8_lossy(&err));
    let rep: VmInspectReport = serde_json::from_slice(&out).unwrap();
    assert_eq!(rep.vm, "CashPilot-VM");
    assert_eq!(rep.vm_id, TEST_VM_ID);
    assert!(rep.errors.is_empty());
    assert!(rep.live.is_some());
    assert!(rep.drops.is_some());
    assert!(rep.usage.is_some());
    assert_eq!(
        rep.notes,
        vec!["The own public IPs are not asked here, so their Deny rows show as extra ACL rows."]
    );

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
    let dir = tempfile::tempdir().unwrap();
    let opened = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
    let opened_c = opened.clone();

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

    // Invalid ISO and invalid key fail closed.
    assert!(
        engine
            .set_media(&ctx, "relative.iso", "pro", &synthetic_key())
            .is_err()
    );
    assert!(
        engine
            .set_media(&ctx, r"C:\ISO\Win11.iso", "pro", "BAD")
            .is_err()
    );

    // Valid media clears needs_media.
    engine
        .set_media(&ctx, r"C:\ISO\Win11.iso", "pro", &synthetic_key())
        .unwrap();
    assert_eq!(engine.media().unwrap().image_index, 6);
    assert!(!engine.status(&ctx).needs_media);

    // OpenScreen targets the instance's VM name.
    engine.open_screen(&ctx, "earnfm").unwrap();
    assert_eq!(*opened.lock().unwrap(), vec!["CashPilot-VM-work-2"]);

    // Stop/Start toggle prefs.json keepOff.
    engine.stop(&ctx).unwrap();
    assert!(
        parse_prefs(&std::fs::read(dir.path().join("prefs.json")).unwrap())
            .unwrap()
            .keep_off
    );
    engine.start(&ctx).unwrap();
    assert!(
        !parse_prefs(&std::fs::read(dir.path().join("prefs.json")).unwrap())
            .unwrap()
            .keep_off
    );

    // Phase 2a Windows Place is unavailable.
    assert!(
        engine
            .place(&ctx, "earnfm", Placement::Vm, &|_, _| {})
            .is_err()
    );
}
