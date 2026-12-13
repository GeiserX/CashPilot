# Disposable health endpoints

From the Rust workspace, start one process per command. Each prints its health
URL on stdout. The only listener is IPv4 loopback. The OS picks the port unless
you pass `--port PORT`. Stop with Ctrl-C or SIGTERM on Unix.

```sh
cargo run -p cashpilot-server -- --disposable
cargo run -p cashpilot-worker -- --disposable
```

Both return HTTP 503 and `{"status":"unavailable"}` by default. Neither has a
live observation provider yet. This extra response prevents an empty process
from reporting a successful health check.

## Replay a snapshot

Only use synthetic observations. Command-line arguments are visible to other
local processes. The test process never looks up a key, calls Docker, contacts
the UI, opens a database or starts a scheduler. These examples exercise the
degraded responses from CashPilot c3c833f4.

```sh
cargo run -p cashpilot-server -- --disposable --state-json '{"scheduler_running":false,"collection_interval_minutes":60,"collection_age_ms":9000001,"database_readable":true}'
cargo run -p cashpilot-worker -- --disposable --state-json '{"worker":"box","heartbeat":{"state":"configured","consecutive_failures":12,"last_success_age_ms":660000,"last_heartbeat":"never","error":"connection"},"docker":{"state":"unreachable","outage_ms":660000,"proxied":true}}'
```

The server needs the scheduler state, positive collection interval in minutes,
age since the last completed collection or startup, and the result of reading
the configuration. A skipped collection leaves its clock running.

The worker needs a public name, heartbeat state and Docker state. Use
`{"state":"unconfigured"}` when no UI is configured or `{"state":"refused"}`
when the URL policy blocks reporting. A configured heartbeat takes the fields
in the example. Use `never` or `HH:MM:SS UTC` for the last heartbeat. Omit
`error` or choose `connection`, `preparation`, `unauthorized` or `forbidden`.
Docker takes `{"state":"reachable"}` or the outage record above.

Ages advance from the supplied milliseconds using monotonic elapsed time.
All other inputs stay fixed for the lifetime of this process. For in-process
tests, `cashpilot_health::routes` accepts an async provider on each GET.
Return a fresh snapshot with zero elapsed time, a cached one with its elapsed
time, or `None` when no complete observation exists.

## Server proxy paths

The server reads `CASHPILOT_BASE_PATH_PROXIES` as a comma-separated list of
peer IPs and CIDRs. It trusts no peers by default. For a local proxy test,
set it to `127.0.0.1` for that process. A trusted peer can send
`X-Ingress-Path` or, if absent, `X-Forwarded-Prefix`. The health route accepts
both stripped and intact prefixes. Collision checks use the server routes in
`compat/http/routes.jsonl`, including mounts and the conditional metrics path
when `CASHPILOT_METRICS_ENABLED` is enabled. This reserves paths without
serving them. The worker has no prefix middleware.
