f=apps/worker/src/desktops/stream.rs
cargo test --locked -p cashpilot-worker --lib desktops::stream | tail -25; [ ${PIPESTATUS[0]} = 0 ] || exit 1
python3 -I - <<'P'
p='apps/worker/src/desktops/stream.rs'; s=open(p).read()
a='    gateways.is_empty() || gateways.contains(&peer)'
assert s.count(a)==1
s=s.replace(a,'''    let any = configs_any(all, network);
    !any || gateways.contains(&peer)''')
s=s.replace('fn is_gateway(','''fn configs_any(all: &Value, network: &Value) -> bool {
    let configs = all.pointer("/IPAM/Config").and_then(Value::as_array);
    configs.into_iter().flatten().chain([network]).any(|f| f["Gateway"].as_str().is_some_and(|g| !g.is_empty()))
}
fn is_gateway(''',1)
open(p,'w').write(s)
P
cargo test --locked -p cashpilot-worker --lib desktops::stream > /tmp/r 2>&1; grep -E '^test .*FAILED|^test result|^error' /tmp/r
[ "$(grep -cE '^test .*FAILED' /tmp/r)" = 1 ] && grep -q 'a_gateway_is_nobody_s_neighbour ... FAILED' /tmp/r
