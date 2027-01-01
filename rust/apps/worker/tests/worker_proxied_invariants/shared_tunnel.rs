//! The shared tunnel when something goes wrong half-way: a trip file nobody can read, a gate or
//! a copy Docker does not stop, a replacement that ended between its renames, and a disk that
//! does not keep what the worker writes.

use cashpilot_worker::proxy_tunnel::{ProxyTunnelState, move_engine};

use super::*;

fn path(h: &OwnAddress, marker: &str) -> PathBuf {
    markers::marker_path(&h.state.data_dir, marker)
}

// ---------------------------------------------------------------------------
// A move whose trip file cannot be read
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_moved_copy_is_held_only_when_the_trip_file_stays_unread_for_three_passes() {
    let f = setup_stale_move("exited", true, true, false).await;
    f.fake.lock().unwrap().fail_exec_ids.insert(f.dst.clone());
    for pass in 1..=2 {
        f.recover().await;
        assert!(f.has_clone(), "pass {pass} undoes nothing");
        assert!(!f.held(&f.cname), "pass {pass} holds nothing");
    }
    f.recover().await;
    assert!(f.held(&f.cname), "the third pass counts it as a trip");
    assert!(!f.has_clone(), "and puts the original copy back");
    let passes = f.state.proxied.unread_trip_passes.lock().unwrap();
    assert!(passes.is_empty(), "the next move counts from the start");
}

#[tokio::test]
async fn a_trip_file_that_is_read_again_in_time_lets_the_move_finish() {
    let f = setup_stale_move("exited", true, true, false).await;
    f.fake.lock().unwrap().fail_exec_ids.insert(f.dst.clone());
    f.recover().await;
    f.recover().await;
    f.fake.lock().unwrap().fail_exec_ids.clear();
    f.recover().await;
    assert!(f.has_clone());
    assert!(!f.held(&f.cname));
    assert_eq!(
        f.fake.lock().unwrap().containers[&f.clone].status,
        "running"
    );
    let passes = f.state.proxied.unread_trip_passes.lock().unwrap();
    assert!(passes.is_empty());
}

// ---------------------------------------------------------------------------
// A gate that does not stop after a trip
// ---------------------------------------------------------------------------

impl OwnAddress {
    fn pending_gate(&self, t: &Tunnel) -> Option<Option<String>> {
        let pending = self.state.proxied.pending_gate_stops.lock().unwrap();
        pending.get(&t.id).cloned()
    }

    /// The part of a heartbeat that tries the gates again.
    async fn retry_gates(&self, t: &Tunnel) {
        let tunnel = self.state.docker.inspect_container(&t.id).await.unwrap();
        let found = HashSet::from([t.id.clone()]);
        recovery::retry_failed_gates(&self.state, &[tunnel], &found).await;
    }

    /// An isolated tunnel that has tripped, and whose gate Docker did not stop.
    async fn tripped_with_a_running_gate(&self) -> (Tunnel, String) {
        let t = self.tunnel(
            7,
            "8.8.4.4",
            Some("1.1.1.1"),
            Some("p7-iso"),
            "socks5",
            &["mysterium"],
        );
        let gate = t.gate.clone().unwrap();
        self.own(Some("8.8.4.4"));
        self.fake
            .lock()
            .unwrap()
            .fail_delete_ids
            .insert(gate.clone());
        self.round().await;
        assert_eq!(self.status(&t.id), "exited");
        assert_eq!(self.status(&t.copies[0]), "exited");
        assert_eq!(self.status(&gate), "running");
        (t, gate)
    }
}

#[tokio::test]
async fn a_gate_that_did_not_stop_after_a_trip_is_stopped_by_a_later_pass() {
    let h = OwnAddress::new().await;
    let (t, gate) = h.tripped_with_a_running_gate().await;
    assert_eq!(h.pending_gate(&t), Some(Some(gate.clone())));

    h.retry_gates(&t).await;
    assert_eq!(h.status(&gate), "running");
    assert_eq!(h.pending_gate(&t), Some(Some(gate.clone())), "still owed");

    h.fake.lock().unwrap().fail_delete_ids.clear();
    h.fake
        .lock()
        .unwrap()
        .fail_lookup_names
        .insert(gate_name("p7-iso"));
    h.retry_gates(&t).await;
    assert_eq!(h.status(&gate), "running");
    assert!(
        h.pending_gate(&t).is_some(),
        "a gate that cannot be read is still owed"
    );

    h.fake.lock().unwrap().fail_lookup_names.clear();
    h.retry_gates(&t).await;
    assert_eq!(h.status(&gate), "exited");
    assert_eq!(h.pending_gate(&t), None, "and nothing is owed any more");
}

#[tokio::test]
async fn the_gate_of_a_newer_run_is_not_stopped_for_an_older_trip() {
    let h = OwnAddress::new().await;
    let (t, gate) = h.tripped_with_a_running_gate().await;
    h.fake.lock().unwrap().fail_delete_ids.clear();
    h.state
        .proxied
        .pending_gate_stops
        .lock()
        .unwrap()
        .insert(t.id.clone(), Some("the-gate-before".into()));
    h.retry_gates(&t).await;
    assert_eq!(h.status(&gate), "running");
    assert_eq!(h.pending_gate(&t), None);
}

// ---------------------------------------------------------------------------
// A replaced tunnel: the old one under its backup name, the new one in its place
// ---------------------------------------------------------------------------

struct Replaced {
    h: OwnAddress,
    final_name: String,
    backup_name: String,
    old: Tunnel,
    new: Tunnel,
}

impl Replaced {
    /// Both tunnels run. The old one still has its copy, and the record of the change is there.
    async fn new() -> Self {
        let h = OwnAddress::new().await;
        let own = Some("1.1.1.1");
        let old = h.tunnel(7, "8.8.4.4", own, None, "socks5", &["honeygain"]);
        let final_name = old.name.clone();
        let found = h.state.docker.inspect_container(&old.id).await.unwrap();
        let backup_name = tunnel_mgr::replacement_backup_name(&final_name, &found);
        {
            let mut g = h.fake.lock().unwrap();
            g.by_name.remove(&final_name);
            g.by_name.insert(backup_name.clone(), old.id.clone());
            g.containers.get_mut(&old.id).unwrap().name = backup_name.clone();
        }
        let new = h.tunnel(7, "8.8.4.4", own, None, "socks5", &[]);
        let this = Self {
            h,
            final_name,
            backup_name,
            old,
            new,
        };
        this.write(&[format!(
            "{}@{}@{}",
            this.final_name, this.old.id, this.new.id
        )]);
        this
    }

    fn write(&self, records: &[String]) {
        let text = records.join("\n") + "\n";
        std::fs::write(path(&self.h, markers::PROMOTION_MARKER), text).unwrap();
    }

    fn holder(&self, name: &str) -> Option<String> {
        self.h.fake.lock().unwrap().by_name.get(name).cloned()
    }

    fn pending(&self) -> bool {
        markers::promotion_pending(&self.h.state.data_dir, &self.final_name)
    }

    fn assert_nothing_renamed(&self) {
        let (now, before) = (
            self.holder(&self.final_name),
            self.holder(&self.backup_name),
        );
        assert_eq!(now.as_ref(), Some(&self.new.id));
        assert_eq!(before.as_ref(), Some(&self.old.id));
    }

    async fn recover(&self) -> Result<bool, ProxyError> {
        tunnel_mgr::recover_tunnel_promotion(&self.h.state, 7, None, &self.final_name).await
    }
}

#[tokio::test]
async fn the_old_tunnel_gets_its_name_back_when_the_new_one_lost_its_exit() {
    for ended in [true, false] {
        let r = Replaced::new().await;
        {
            let mut g = r.h.fake.lock().unwrap();
            let new = g.containers.get_mut(&r.new.id).unwrap();
            new.ready_json = None;
            if ended {
                new.status = "exited".into();
            }
        }
        assert!(r.recover().await.unwrap(), "ended={ended}");
        assert_eq!(r.holder(&r.final_name).as_ref(), Some(&r.old.id));
        assert_eq!(r.holder(&r.backup_name), None);
        let staged = format!("{}{STAGED_SUFFIX}", r.final_name);
        assert_eq!(r.holder(&staged).as_ref(), Some(&r.new.id));
        assert!(!r.pending(), "the record is closed");
        assert_eq!(r.h.status(&r.old.copies[0]), "running");
    }
}

#[tokio::test]
async fn a_new_tunnel_that_works_or_that_has_a_copy_keeps_the_name() {
    let r = Replaced::new().await;
    assert!(r.recover().await.unwrap());
    r.assert_nothing_renamed();
    assert!(!r.pending());

    let r = Replaced::new().await;
    {
        let mut g = r.h.fake.lock().unwrap();
        g.containers.get_mut(&r.new.id).unwrap().ready_json = None;
        let copy = g.containers.get_mut(&r.old.copies[0]).unwrap();
        copy.host_config["NetworkMode"] = json!(format!("container:{}", r.new.id));
    }
    assert!(r.recover().await.unwrap());
    r.assert_nothing_renamed();
}

#[tokio::test]
async fn a_replacement_record_that_names_no_two_tunnels_renames_nothing() {
    let r = Replaced::new().await;
    // The new tunnel has no exit: with a good record, this would rename both.
    let new = r.new.id.clone();
    r.h.fake
        .lock()
        .unwrap()
        .containers
        .get_mut(&new)
        .unwrap()
        .ready_json = None;
    let (name, old) = (&r.final_name, &r.old.id);
    for records in [
        vec![format!("{name}@{old}")],
        vec![format!("{name}@{old}@")],
        vec![format!("{name}@{old}@{old}")],
        vec![format!("{name}@{old}@{new}@more")],
        vec![format!("{name}@{old}@{new}"), format!("{name}@{old}@other")],
        // Neither of the two holds the name now.
        vec![format!("{name}@{old}@other")],
    ] {
        r.write(&records);
        let got = r.recover().await;
        assert!(
            matches!(got, Err(ProxyError::RecoveryConflict { .. })),
            "{records:?}: {got:?}"
        );
        r.assert_nothing_renamed();
        assert!(r.pending(), "{records:?} stays for the owner");
    }
}

#[tokio::test]
async fn a_replacement_record_that_cannot_be_read_or_closed_is_an_error() {
    let r = Replaced::new().await;
    // A folder in the place of the file the worker writes first.
    let temp = PathBuf::from(format!(
        "{}.tmp",
        path(&r.h, markers::PROMOTION_MARKER).display()
    ));
    std::fs::create_dir(&temp).unwrap();
    assert!(r.recover().await.is_err());
    r.assert_nothing_renamed();
    assert!(r.pending(), "the next pass does it again");
    std::fs::remove_dir(&temp).unwrap();
    assert!(r.recover().await.unwrap());
    assert!(!r.pending());

    let marker = path(&r.h, markers::PROMOTION_MARKER);
    std::fs::remove_file(&marker).unwrap();
    std::fs::create_dir(&marker).unwrap();
    assert!(r.recover().await.is_err());
    r.assert_nothing_renamed();
}

impl Replaced {
    fn new_lost_its_exit(&self) {
        let mut g = self.h.fake.lock().unwrap();
        g.containers.get_mut(&self.new.id).unwrap().ready_json = None;
    }
}

#[tokio::test]
async fn a_new_tunnel_that_docker_does_not_answer_for_keeps_the_name() {
    let r = Replaced::new().await;
    r.new_lost_its_exit();
    let refuse = |g: &mut FakeDocker| g.fail_exec_ids.insert(r.new.id.clone());
    refuse(&mut r.h.fake.lock().unwrap());
    let got = r.recover().await;
    assert!(matches!(got, Err(ProxyError::Docker(_))), "{got:?}");
    r.assert_nothing_renamed();
    assert!(r.pending(), "the next pass asks again");
    // With an answer, the lost exit gives the name back.
    r.h.fake.lock().unwrap().fail_exec_ids.clear();
    assert!(r.recover().await.unwrap());
    assert_eq!(r.holder(&r.final_name).as_ref(), Some(&r.old.id));
}

#[tokio::test]
async fn a_rename_that_docker_refuses_puts_the_new_tunnel_back() {
    let r = Replaced::new().await;
    r.new_lost_its_exit();
    let old = r.old.id.clone();
    r.h.fake.lock().unwrap().fail_rename_ids.insert(old);
    let got = r.recover().await;
    assert!(matches!(got, Err(ProxyError::Docker(_))), "{got:?}");
    r.assert_nothing_renamed();
    let staged = format!("{}{STAGED_SUFFIX}", r.final_name);
    assert_eq!(r.holder(&staged), None);
    assert!(r.pending());
}

#[tokio::test]
async fn a_name_given_back_whose_record_cannot_be_closed_is_an_error() {
    let r = Replaced::new().await;
    r.new_lost_its_exit();
    // A folder in the place of the file the worker writes first.
    let marker = path(&r.h, markers::PROMOTION_MARKER);
    let temp = PathBuf::from(format!("{}.tmp", marker.display()));
    std::fs::create_dir(&temp).unwrap();
    // The second pass finds the names already given back.
    for pass in 1..=2 {
        assert!(r.recover().await.is_err(), "pass {pass}");
        assert_eq!(r.holder(&r.final_name).as_ref(), Some(&r.old.id));
        assert!(r.pending(), "pass {pass}");
    }
    std::fs::remove_dir(&temp).unwrap();
    assert!(r.recover().await.unwrap());
    assert!(!r.pending());
}

// ---------------------------------------------------------------------------
// A copy Docker does not stop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_paused_copy_that_does_not_stop_is_not_moved() {
    let r = Replaced::new().await;
    std::fs::remove_file(path(&r.h, markers::PROMOTION_MARKER)).unwrap();
    let copy = r.old.copies[0].clone();
    let name = earner_name("honeygain", 7);
    markers::record_container(
        &r.h.state.proxied,
        &r.h.state.data_dir,
        &name,
        Some(copy.as_str()),
    );
    {
        let mut g = r.h.fake.lock().unwrap();
        g.containers.get_mut(&copy).unwrap().status = "paused".into();
        g.fail_delete_ids.insert(copy.clone());
    }
    let docker = &r.h.state.docker;
    let member = docker.inspect_container(&copy).await.unwrap();
    let old = docker.inspect_container(&r.old.id).await.unwrap();
    let new = docker.inspect_container(&r.new.id).await.unwrap();
    let err = {
        let _swap = r.h.state.proxied.swap_lock.lock().await;
        move_engine::move_copy_checked(&r.h.state, &member, Some(&old), &new, None, None)
            .await
            .unwrap_err()
    };
    assert_eq!(
        err.message(),
        format!("{name} did not stop, so it was not moved")
    );
    assert_eq!(r.holder(&name).as_ref(), Some(&copy), "it keeps its name");
    assert_eq!(r.h.status(&copy), "paused");
    for suffix in [STAGED_SUFFIX, MOVING_SUFFIX] {
        assert_eq!(r.holder(&format!("{name}{suffix}")), None, "{suffix}");
    }
    assert_eq!(r.h.fake.lock().unwrap().containers.len(), 3);
}

// ---------------------------------------------------------------------------
// What the owner is told
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_recovery_conflict_has_its_own_error_code_and_creates_nothing() {
    let h = OwnAddress::new().await;
    let name = shared_tunnel_name(7, None);
    let text = format!("{name}@one@two\n{name}@three@four\n");
    std::fs::write(path(&h, markers::PROMOTION_MARKER), text).unwrap();
    let app = build_worker_router_with_state(h.state.clone());
    let body = json!({
        "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080},
        "earner": {"image": "honeygain/honeygain:latest"},
        "expected_container": "none",
        "acknowledged": ["account_risk"]
    });
    let uri = "/api/proxied/honeygain/7/deploy";
    let (st, got) = send(&app, Method::POST, uri, Some(body)).await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    assert_eq!(got["detail"]["error"], "proxy_recovery_conflict", "{got}");
    let message = got["detail"]["message"].as_str().unwrap();
    assert!(message.contains(&name), "{message}");
    assert!(h.fake.lock().unwrap().containers.is_empty());
}

#[tokio::test]
async fn a_start_the_disk_may_forget_runs_and_says_so() {
    let h = OwnAddress::new().await;
    let t = h.tunnel(
        7,
        "9.9.9.9",
        Some("1.1.1.1"),
        None,
        "socks5",
        &["honeygain"],
    );
    let name = earner_name("honeygain", 7);
    let (proxied, dir) = (&h.state.proxied, &h.state.data_dir);
    markers::set_held(proxied, dir, &name, true, true, false, false).unwrap();
    h.fake
        .lock()
        .unwrap()
        .containers
        .get_mut(&t.copies[0])
        .unwrap()
        .status = "exited".into();

    *proxied.folder_sync_error.lock().unwrap() = Some("disk full of holes".into());
    let (st, body) = h.start("honeygain", 7, false).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(h.status(&t.copies[0]), "running");
    assert_eq!(body["durable"], false, "{body}");
    let wire = &body["warning_wire"];
    assert_eq!(wire["key"], "reason.tunnel.start_not_durable");
    assert_eq!(wire["params"]["name"], name);
    let warning = body["warning"].as_str().unwrap();
    assert!(warning.contains("disk full of holes"), "{warning}");

    *proxied.folder_sync_error.lock().unwrap() = None;
    let (st, body) = h.start("honeygain", 7, false).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.get("durable").is_none(), "{body}");
}

// ---------------------------------------------------------------------------
// The records on disk
// ---------------------------------------------------------------------------

#[test]
fn a_folder_that_cannot_be_opened_is_a_failed_flush() {
    let state = ProxyTunnelState::default();
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("gone").join(markers::HELD_MARKER);
    let got = markers::sync_folder(&state, &missing);
    assert!(
        matches!(got, Err(markers::MarkerError::NotFlushed(_))),
        "{got:?}"
    );
    assert!(state.no_folder_flush_logged.lock().unwrap().is_empty());
    markers::sync_folder(&state, &dir.path().join(markers::HELD_MARKER)).unwrap();
}

/// `/proc` answers a flush of a folder with EINVAL, as some network file systems do.
#[cfg(target_os = "linux")]
#[test]
fn a_file_system_that_cannot_flush_a_folder_is_no_failure() {
    let state = ProxyTunnelState::default();
    for _ in 0..2 {
        markers::sync_folder(&state, std::path::Path::new("/proc/marker")).unwrap();
    }
    let logged = state.no_folder_flush_logged.lock().unwrap();
    assert_eq!(logged.iter().collect::<Vec<_>>(), ["/proc"]);
}

#[test]
fn a_removed_copy_takes_its_own_records_and_no_others() {
    let state = ProxyTunnelState::default();
    let dir = tempfile::tempdir().unwrap();
    let gone = earner_name("honeygain", 7);
    let other = earner_name("honeygain", 70);
    for name in [&gone, &other] {
        markers::set_held(&state, dir.path(), name, true, true, false, false).unwrap();
        markers::set_id(
            &state,
            dir.path(),
            markers::TRIPPED_MARKER,
            name,
            true,
            true,
        )
        .unwrap();
        markers::record_container(&state, dir.path(), name, Some("cid"));
        state.trips_unrecorded.lock().unwrap().insert(name.clone());
    }
    let moves = markers::marker_path(dir.path(), markers::MOVE_MARKER);
    std::fs::write(&moves, format!("{gone}@a@b@renamed\n{other}@c@d@renamed\n")).unwrap();

    markers::forget_removed_copy(&state, dir.path(), &gone);

    let only_other = std::collections::BTreeSet::from([other.clone()]);
    assert_eq!(markers::held(&state, dir.path()).unwrap(), only_other);
    assert_eq!(
        markers::tripped_copies(&state, dir.path()).unwrap(),
        only_other
    );
    assert_eq!(*state.trips_unrecorded.lock().unwrap(), only_other);
    let containers = markers::recorded_containers(dir.path());
    assert_eq!(containers.keys().collect::<Vec<_>>(), [&other]);
    assert_eq!(
        std::fs::read_to_string(&moves).unwrap(),
        format!("{other}@c@d@renamed\n")
    );
}
