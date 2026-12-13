# Synthetic service control

Use `routes()` with Tower and trusted request extensions `Caller { uid: i64, role: String }`
and `Fixture(serde_json::Value)`. Use invented observations only. A new router
starts an independent replay. To inspect writes, create `Replay::default()`,
use its `routes()`, then read `records().await`.

| Method | Paths | Behavior |
| --- | --- | --- |
| GET | `/api/status` | Online direct, routed and Android heartbeat rows in worker order |
| GET | `/api/services/{slug}/logs` | Default 50 lines, maximum 1000, device masking except for owners with positive uid |
| POST | `/api/services/{slug}/start`, `/api/services/{slug}/stop`, `/api/services/{slug}/restart` | One instance, default 1, range 1–10 |
| POST | `/api/stop/{slug}`, `/api/restart/{slug}` | First instance |
| DELETE | `/api/services/{slug}`, `/api/remove/{slug}` | Remove the worker's copies with optional volume and restore guards |
| DELETE | `/api/deployments/{slug}` | Forget one worker's record or all after checking inventory and placement |

Status rejects missing callers, readers and fleet callers. Other operations
require writer or owner. Commands and logs accept `worker_id` or select the
only online non-Desktop worker with a nonempty command URL. The URL is an
inert presence marker. Forget never contacts a worker.

## Fixture

```json
{
  "now": 4000,
  "workers": [{
    "id": 2, "name": "alpha", "status": "online", "url": "synthetic",
    "last_heartbeat": 3950,
    "system_info": {"docker_available": true, "containers_listed": true,
                    "proxied": [], "proxied_listed": true, "routes_read": true},
    "containers": [{"slug": "demo", "status": "running"}],
    "lifecycle": {"demo": {"copies": [{"instance": 1, "logs": [{"text": "ready\n"}]}]}}
  }],
  "deployments": [{"slug": "demo", "deployed_at": 100}],
  "placements": [{"slug": "demo", "worker_id": 2, "deployed_at": 100}]
}
```

- Supply worker heartbeats per request. `system_info`, `containers` and `apps`
  may be decoded or JSON text. Times accept integer Unix seconds or UTC
  date-time strings. The default clock is epoch. A confirmed direct removal
  clears matching containers until the reported list or heartbeat changes.
  Other commands leave status dependent on the next heartbeat.
- Each worker accepts [lifecycle observations](../worker-api/lifecycle.md)
  by slug. Omitted copies derive from managed heartbeat containers.
  Optional worker fields include `key_confirmed` (required for Desktop
  commands), `shared_allowed`, and `transport` (`lost`, `unreachable`, `refused`).
  Supply catalog `services[]` and `device_ids[slug][]` for log masking.
- The first authenticated control request seeds `deployments`, `placements`
  and `proxied_copies`. Each placement can include `route.proxy_id`. A direct
  first-instance 404 can then reach a routed copy. Supply `proxies[]` with
  `id`, inert `definition` and optional `state.capped_at` and `state.cap_reason`.
  Copy records have `slug`, `worker_id`, `proxy_id` and optional `removing_since`.
  Each worker's [proxied observations](../worker-api/proxied.md) go in
  `workers[].proxied`. Its first routed request seeds its own persistent
  inventory. `legacy_start` models unavailable checked Start.
- Removal query flags `delete_volumes`, `allow_delete_critical` and
  `only_if_restore_unfinished` default to false. An override needs owner.
  With volume deletion it also needs a nonzero uid, trusted `step_up`
  (`missing`, `failed`, `limited` or `confirmed`), and worker `key_confirmed`.
  The worker replay checks `critical_set` and can report `approval_rejected`
  via the worker flag. The server ignores request bodies.
- For forget, optional `deploy_locks[]` contains slug and worker_id pairs.
  `snapshot_changed` models a conflicting write during the database check.
  Pure helpers include `decode_workers`, `statuses`, `resolve_worker_id` and
  `Records::forget`. See [Tower regressions](tests/routes.rs) for sequences.

## Evidence and limits

Based on CashPilot c3c833f, the [HTTP inventory](../../compat/http/routes.jsonl),
the service handlers in app/main.py, deps, placement, database, layers_ui
and proxies, and the scale_instances, critical_volumes, route_at_deploy,
i18n_reasons and missing_deployments_dashboard tests. English held messages
come from the pinned English catalog.

This replay serializes writes in memory. It has no live operations, credentials,
signing, session handling, persistent database, identity or wallet storage,
background retries, alert reconciliation or metrics delivery. A repeated
removal can finish pending copies. Errors and known hold reasons use English.
Unusual query coercions, malformed heartbeat rows, transport timeouts and
concurrent database races are only partially represented.
