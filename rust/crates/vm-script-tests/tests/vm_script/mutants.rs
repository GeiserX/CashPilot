//! Broken versions of the script, each with a test that must fail on it. They show that
//! the tests can fail: a change to the script that removes one of these protections is
//! caught by the test named here.

use crate::lab::{script, script_text};
use std::fs;
use std::process::Command;

/// Runs the case `test` of this same test program on the script with `from` replaced.
fn must_fail(test: &str, from: &str, to: &str) {
    let text = script_text();
    assert_eq!(text.matches(from).count(), 1, "the script changed: {from}");
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("cashpilot-vm");
    fs::write(&broken, text.replace(from, to)).unwrap();
    fs::set_permissions(&broken, fs::metadata(script()).unwrap().permissions()).unwrap();
    let run = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env("CPVM_SCRIPT_UNDER_TEST", &broken)
        .output()
        .unwrap();
    let told = String::from_utf8_lossy(&run.stdout);
    assert!(told.contains("running 1 test\n"), "no test {test}: {told}");
    assert!(
        told.contains("test result: FAILED. 0 passed; 1 failed;"),
        "{test} passes on the broken script: {told}"
    );
}

/// `name: "the test that must fail", "text of the script" => "what it becomes";`
macro_rules! broken {
    ($($name:ident: $test:literal, $from:expr => $to:expr;)+) => {
        $(
            #[test]
            fn $name() {
                must_fail($test, $from, $to);
            }
        )+
    };
}

broken! {
    fw_nat_any_source: "fence::server_mode_renders_the_fence_and_host_rules_as_before",
        r#"-A POSTROUTING -s $GUEST_IP/32 -o $VETH_NS"# =>
        r#"-A POSTROUTING -o $VETH_NS"#;
    fw_forward_policy_open: "fence::fence_drops_everything_private_and_the_hosts_own_addresses",
        r#"echo ":FORWARD DROP [0:0]""# =>
        r#"echo ":FORWARD ACCEPT [0:0]""#;
    fw_input_policy_open: "fence::fence_drops_everything_private_and_the_hosts_own_addresses",
        r#"echo ":INPUT DROP [0:0]""# =>
        r#"echo ":INPUT ACCEPT [0:0]""#;
    fw_reply_both_directions: "fence::fence_order_puts_the_two_holes_before_the_drops_and_the_internet_last",
        r#"-A FORWARD -m conntrack --ctstate RELATED,ESTABLISHED --ctdir REPLY -m"# =>
        r#"-A FORWARD -m conntrack --ctstate RELATED,ESTABLISHED -m"#;
    fw_ranges_accepted: "fence::a_policy_prefix_is_skipped_only_when_a_fence_drop_covers_all_of_it::starts_in_a_reserved_range_desktop",
        r#"-d $cidr -m comment --comment cpvm:$name -j DROP"# =>
        r#"-d $cidr -m comment --comment cpvm:$name -j ACCEPT"#;
    fw_desktop_ui_hole: "fence::desktop_fence_translates_only_host_connections_and_has_no_ui_hole",
        r#"  if ! is_desktop; then
    echo "-A FORWARD -i $TAP -o $VETH_NS -d $UI_IP/32"# =>
        r#"  if true; then
    echo "-A FORWARD -i $TAP -o $VETH_NS -d ${UI_IP:-}/32"#;
    fw_desktop_lan_reaches_worker: "fence::desktop_fence_translates_only_host_connections_and_has_no_ui_hole",
        r#"-A PREROUTING -s $VH_IP/32 -i $VETH_NS"# =>
        r#"-A PREROUTING -i $VETH_NS"#;
    fw_host_addrs_error_ignored: "fence::a_host_read_that_fails_fails_the_render_and_the_overlap_check::failing_4_o_addr_show",
        r#"addrs=$(host_addrs) || return 1
  nets="# =>
        r#"addrs=$(host_addrs) || true
  nets="#;
    fw_connected_not_dropped: "fence::a_multipath_public_route_is_dropped",
        r#"--comment cpvm:connected-$cidr -j DROP"# =>
        r#"--comment cpvm:connected-$cidr -j RETURN"#;
    fw_egress_error_ignored: "fence::the_fence_is_not_written_without_a_current_public_ip::cache_age_1800_refused",
        r#"ip=$(egress_ip) || return 1
  echo "-A FORWARD"# =>
        r#"ip=$(egress_ip) || true
  echo "-A FORWARD"#;
    fw_host_in_accepts: "fence::server_mode_renders_the_fence_and_host_rules_as_before",
        r#"echo "-A CPVM-IN -i $VETH_HOST -m comment --comment $TAG -j DROP"
      ;;
  esac
}

# Desktop mode: no port"# =>
        r#"echo "-A CPVM-IN -i $VETH_HOST -m comment --comment $TAG -j ACCEPT"
      ;;
  esac
}

# Desktop mode: no port"#;
    fw_desktop_dnat_passes: "fence::desktop_host_chains_forward_the_guest_only_out_its_uplink",
        r#"--ctstate DNAT -m comment --comment $TAG -j DROP""# =>
        r#"--ctstate DNAT -m comment --comment $TAG -j $pass""#;
    fw_desktop_dest_drops_gone: "fence::desktop_host_forward_drops_every_destination_the_namespace_drops",
        r#"      for d in $dsts; do"# =>
        r#"      for d in; do"#;
    fw_mangle_accepts: "fence::desktop_host_chains_forward_the_guest_only_out_its_uplink",
        r#"[ "$1" != mangle-CPVM-FWD ] || pass=RETURN"# =>
        r#":"#;
    fw_jump_not_first: "fence::a_host_rule_that_cannot_be_put_back_is_not_reported_ok::fails_rc_1",
        r#"ipt -t "$table" -I "$hook" 1 -j "$chain" || return 1
      changed=1"# =>
        r#"ipt -t "$table" -A "$hook" -j "$chain" || return 1
      changed=1"#;
    fw_desktop_change_without_cut: "fence::a_desktop_host_chain_changes_only_after_a_proven_cut::unreadable",
        r#"  guard_cut "the host's rules were rewritten" || return 1
"# =>
        r#""#;
    fw_policy_left_open: "fence::desktop_host_setup_with_forwarding_off_changes_nothing_before_a_proven_cut::cut_proven",
        r#"      ipt -P FORWARD DROP || return 1
"# =>
        r#""#;
    fence_legacy_not_emptied: "fence::the_fence_empties_every_iptables_backend_also_without_nft::nft",
        r#"then ns_backend_empty "$b" || true; fi"# =>
        r#"then :; fi"#;
    fence_readback_skipped: "fence::the_fence_reads_back_rule_by_rule_against_iptables_own_save::mangle_with_a_rule",
        r#"  fp_same "$live" "$want" || return 1
  printf"# =>
        r#"  printf"#;
    fence_same_always: "fence::a_drift_repair_does_not_raise_the_link_over_host_rules_that_failed",
        r#"fp_same() { [ "$(fp_norm <<<"$1")" = "$(fp_norm <<<"$2")" ]; }"# =>
        r#"fp_same() { true; }"#;
    fence_save_error_ignored: "fence::a_firewall_read_that_fails_never_reads_back_as_a_match::ip6tables_save",
        r#"out=$(lim 15 ip netns exec "$1" "$s-save" 2>/dev/null) || return 1"# =>
        r#"out=$(lim 15 ip netns exec "$1" "$s-save" 2>/dev/null) || true"#;
    fence_drift_not_cut: "fence::a_drift_repair_does_not_raise_the_link_over_host_rules_that_failed",
        r#"      link_cut || { guard_fail "drift, and the guest could not be cut off"; return 1; }"# =>
        r#"      :"#;
    fence_change_not_cut: "fence::a_desktop_fence_rewrite_puts_the_host_chain_in_again_before_the_link_comes_up",
        r#"    guard_cut "$reason" || { guard_fail "the guest could not be cut off to rewrite the fence"; return 1; }
"# =>
        r#""#;
    fence_conflict_ignored: "fence::a_route_that_takes_the_guests_network_later_cuts_it",
        r#"    if [ -n "$r" ]; then
      guard_cut "the route $r overlaps"# =>
        r#"    if false; then
      guard_cut "the route $r overlaps"#;
    fence_outside_ns_ignored: "fence::the_guard_stops_a_guest_that_runs_outside_the_fences_namespace::desktop",
        r#"  if ! guest_in_ns; then
    guard_cut"# =>
        r#"  if false; then
    guard_cut"#;
    fence_raise_over_cut: "fence::a_cut_that_cannot_have_the_fence_lock_excludes_a_raise_too::link_cut",
        r#"  elif ! cuts_current; then
"# =>
        r#"  elif false; then
"#;
    fence_net_up_leaves_tap: "guard::every_event_that_lowers_the_tap_moves_the_cut_count_before_and_after::net_up",
        r#"net_up() {
  local rc=0
  nsx ip link set "$TAP" down 2>/dev/null || true"# =>
        r#"net_up() {
  local rc=0"#;
    fence_unreadable_is_down: "fence::a_desktop_host_chain_changes_only_after_a_proven_cut::unreadable",
        r#"|| { echo unreadable; return 0; }
  if grep"# =>
        r#"|| { echo down; return 0; }
  if grep"#;
    sleep_hold_ignored: "guard::a_held_guest_gets_no_ok::asleep_the_computer_sleeps",
        r#"sleep_held() { [ -e "$RUN_DIR/asleep" ]; }"# =>
        r#"sleep_held() { false; }"#;
    sleep_no_cut: "network::the_cut_works_while_every_call_into_the_namespace_hangs::sleep",
        r#"    guest_cut_now "$why"
    [ "$(hold_read)""# =>
        r#"    [ "$(hold_read)""#;
    sleep_unrecorded_stays_on: "sleep::a_sleep_that_cannot_be_recorded_stops_the_guest::goes_away",
        r#"stopped until you start it again" off"# =>
        r#"stopped until you start it again""#;
    wake_keeps_public_ip: "sleep::the_guest_is_cut_before_sleep_and_checked_again_after_it",
        r#"if rm -f "$STATE/egress" && [ ! -e "$STATE/egress" ] && gen_bump"# =>
        r#"if gen_bump"#;
    wake_keeps_generation: "sleep::the_end_of_a_sleep_leaves_the_hold_of_a_new_one",
        r#"[ ! -e "$STATE/egress" ] && gen_bump; then"# =>
        r#"[ ! -e "$STATE/egress" ]; then"#;
    wake_ends_newer_sleep: "sleep::the_end_of_a_sleep_leaves_the_hold_of_a_new_one",
        r#"[ "$(hold_read)" != "$hold" ] || rm -f "$RUN_DIR/asleep""# =>
        r#"rm -f "$RUN_DIR/asleep""#;
    rollback_golden_lost: "fence::fence_rewrite_keeps_rules_and_golden_on_same_revision_after_rules_commit_failure::restore_fails",
        r#"      if state_commit --locked "$_FR_GOLDEN_PREV" "$STATE/fence.golden"; then"# =>
        r#"      if true; then"#;
    rollback_dirty_mark_cleared: "fence::astra4_failed_fence_prepare_preserves_inherited_publishing_marker",
        r#"  if [ "$_FR_INHERITED_DIRTY" = 1 ]; then
    # Preserve an inherited dirty marker until a complete, verified publish.
    :"# =>
        r#"  if [ "$_FR_INHERITED_DIRTY" = 1 ]; then
    rm -f "$STATE/fence.publishing""#;
    rollback_stop_marker_not_restored: "guest::a_start_whose_enable_fails_leaves_the_unit_as_it_was::disabled_with_stop",
        r#"  _start_restore_stopped || rrc=1
"# =>
        r#""#;
    rollback_unit_not_verified: "proof::r7_2_stop_verify_waits_for_timeout_stop_and_never_falsely_claims_enabled::slow_stop_succeeds",
        r#"    _start_verify_unit_stopped || rb_state=failed
"# =>
        r#"    :
"#;
    rollback_leak_mark_not_restored: "proof::a_start_that_cannot_take_back_a_leaks_hold_changes_nothing::run_marker",
        r#"  for f in "${gone[@]}"; do
    { : >"$f"; } 2>/dev/null && continue"# =>
        r#"  for f in "${gone[@]}"; do
    continue"#;
    proof_leak_not_held: "proof::a_confirmed_leak_takes_the_link_down_before_its_marker_and_holds_it::proof",
        r#"    if [ -z "${SELFTEST_LEAK_WAS:-}" ] || ! leak_held; then leak_hold; fi"# =>
        r#"    :"#;
    proof_leak_hold_not_written: "proof::a_confirmed_leak_takes_the_link_down_before_its_marker_and_holds_it::proof",
        r#"  if ! { : >"$STATE/leak"; } 2>/dev/null; then"# =>
        r#"  if false; then"#;
    proof_refused_is_fine: "proof::only_a_connection_or_a_refusal_holds_a_leak",
        r#"case "$r" in reached | refused) ;; *) return 0 ;; esac"# =>
        r#"case "$r" in reached) ;; *) return 0 ;; esac"#;
    proof_changed_fence_kept: "proof::a_desktop_proof_waits_for_a_busy_lock_and_never_drops_a_leak::green_changed",
        r#"  if [ "$leak" != true ] && [ "$snap1" != "$snap0" ]; then"# =>
        r#"  if false; then"#;
    proof_without_live_control: "proof::a_selftest_with_no_live_control_is_not_green",
        r#"  if [ "$live" = 0 ]; then
    bad=1;"# =>
        r#"  if [ "$live" = 0 ]; then
    bad=$bad;"#;
    undo_while_guard_runs: "undo::an_earlier_removes_result_is_gone_before_this_run_can_stop",
        r#"  flock -w 60 9 || die "a guard pass"# =>
        r#"  flock -w 60 9 || say "a guard pass"#;
    undo_without_install_lock: "undo::r10_2_undo_refuses_while_start_holds_install_lock",
        r#"install_lock || die "an install, another remove"# =>
        r#"install_lock || say "an install, another remove"#;
    undo_fence_with_guest_alive: "undo::undo_counts_a_qemu_that_wrote_its_pid_file_while_undo_waited_for_the_fence_lock",
        r#"{ { [ -n "$gpids" ] || pidfile_guest_left; } && ! link_cut; }"# =>
        r#"false"#;
    undo_one_backend: "undo::remove_takes_every_host_chain_out_of_both_backends::desktop_0",
        r#"  for b in iptables iptables-legacy iptables-nft; do"# =>
        r#"  for b in iptables; do"#;
    undo_mangle_left: "undo::remove_takes_every_host_chain_out_of_both_backends::desktop_0",
        r#"printf '%s\n' "${HOST_CHAINS[@]}" "mangle CPVM-FWD FORWARD""# =>
        r#"printf '%s\n' "${HOST_CHAINS[@]}""#;
    undo_rules_unread_is_clean: "undo::remove_never_calls_firewall_rules_gone_that_it_did_not_read::fails",
        r#"    left+=("host firewall rules (they could not be read)")
  elif grep"# =>
        r#"    :
  elif grep"#;
    undo_deletes_users_user: "undo::remove_keeps_the_user_and_firewalld_entry_that_were_there_before",
        r#"  if ! is_desktop || [ "$(json_bool "$L_USER_CREATED")" = true ]; then
    if id "$SVC_USER" >/dev/null 2>&1; then
      userdel"# =>
        r#"  if true; then
    if id "$SVC_USER" >/dev/null 2>&1; then
      userdel"#;
    undo_deletes_users_trusted_zone: "undo::remove_keeps_the_user_and_firewalld_entry_that_were_there_before",
        r#"    host_rules_remove keep-firewalld
"# =>
        r#"    host_rules_remove
"#;
    undo_entry_points_too_early: "undo::a_remove_that_leaves_something_keeps_the_way_back_and_a_second_run_finishes",
        r#"    if [ -z "$left" ] && ! desktop_entry_points_remove; then"# =>
        r#"    if ! desktop_entry_points_remove; then"#;
}
