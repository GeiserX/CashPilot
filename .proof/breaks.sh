# one break after the other; each must turn exactly its own test red
rc=0
one() { # file, old, new, package, test
  python3 -I - "$1" "$2" "$3" <<'P'
import sys
p,a,b=sys.argv[1:]; s=open(p).read(); assert s.count(a)==1,(p,s.count(a),a); open(p,'w').write(s.replace(a,b))
P
  cargo test --locked -q -p "$4" --lib -- $6 > /tmp/red.log 2>&1
  n=$(grep -cE '^test result: FAILED' /tmp/red.log); f=$(grep -E '^    [a-z_:0-9]+$' /tmp/red.log | sort -u | sed 's/.*:://' | tr '\n' ' ')
  if [ "$f" = "$5 " ]; then echo "##### OK red as it must be: $5 ($2)"; else echo "##### RED wanted $5, got '$f'"; grep -E '^error' -A9 /tmp/red.log | head -30; rc=1; fi
  git checkout -q .
}
S=apps/worker/src/desktops/stream.rs D=crates/docker-peer/src/lib.rs W=apps/server/src/desktops/ways.rs w=cashpilot-worker d=cashpilot-docker-peer s=cashpilot-server
L='desktops::stream heartbeat::link'
leave=a_network_that_can_leave_this_machine_is_no_local_bridge
if [ "$1" = worker ]; then
one $S 'network["Driver"] == "bridge"' 'true' $w $leave "$L"
one $S '&& network["Scope"] == "local"' '' $w $leave "$L"
one $S '!options.contains_key("com.docker.network.bridge.name")' 'options.len() < 99' $w $leave "$L"
one $S '            _ => return false,' '            _ => {}' $w every_network_around_the_address_must_pass "$L"
one $S ' && !is_gateway(peer, network, &all)' '' $w a_gateway_is_nobody_s_neighbour "$L"
one apps/worker/src/heartbeat/link.rs 'if link.is_paired() || named.into_iter().any(has_server) {' 'if has_server(named[0]) || ((link.is_paired() || link.wanted) && link.fleet_url.is_some()) {' $w a_worker_that_cannot_reach_its_server_keeps_the_fence "$L"
one $D 'timeout(LOOK_WAIT, look).await.unwrap_or(false)' 'look.await' $w a_docker_that_never_answers_means_no_in_a_few_seconds "$L"
else
one $D 'timeout(LOOK_WAIT, look).await.unwrap_or(false)' 'look.await' $d many_names_do_not_add_up ""
one $D 'asks_only(resolv_conf, DOCKER_DNS.ip()) && on_a_bridge' 'on_a_bridge' $d the_hosts_network_inside_an_lxc_container_is_the_lan ""
one $D 'i32::from_ne_bytes(about) != index' 'i32::from_ne_bytes(about) == -5' $d the_kernel_names_the_kind_of_a_link ""
one $D 'if gateway != 0 || !itself || !bridge_link(fields[0]) {
            return false;
        }
        direct = true;' 'direct |= gateway == 0 && itself && bridge_link(fields[0]);' $d a_narrower_way_out_of_the_bridge_counts ""
one $W 'self.takes_us(worker_id, id, &near).await' 'Ok(())' $s no_ticket_when_the_worker_does_not_take_us_for_a_neighbour desktops::ways
fi
echo "##### END rc=$rc"; exit $rc
