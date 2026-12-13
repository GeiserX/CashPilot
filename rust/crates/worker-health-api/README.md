# Offline worker health and layer reports

Call `routes()` once per synthetic scenario. For each Tower request, insert
`Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` as trusted
extensions. Missing callers get 401. The fleet role gets 403 on all routes.
The other signed-in roles can read. Only owners can POST.

| Server operation | Replay behavior |
| --- | --- |
| GET `/api/layers` | Returns views by worker ID, excluding Android and Desktop. `commands` always carries the pinned development-build error. |
| POST `/api/workers/{worker_id}/runtime-choice` | Requires `choice` equal to `runc`, `gvisor` or null. Optional `slug` selects an earner. Omit it or send null to change the default. Returns the updated view. |
| POST `/api/workers/{worker_id}/isolation-check` | Summarizes synthetic findings. |
| POST `/api/workers/{worker_id}/secure-vm/selftest` | Reports an observed acceptance or refusal. |
| POST `/api/workers/{worker_id}/gvisor-check` | Summarizes synthetic per-runtime results. |
| POST `/api/workers/{worker_id}/isolation` | Reports a previously observed outcome. Ignores the incoming body, including any requested switch. |

Only runtime choices change in memory. Router clones share them by worker
client ID, falling back to numeric ID. Changing the default records the
existing runtime of each managed earner without a saved choice. An explicit
null persists. A check never changes the supplied heartbeat or triggers work.
The public `layers` module also exposes the projection and decision functions
without Axum.

## Fixture

Use invented, display-safe labels and observations only. Never supply
addresses, targets, credentials, sessions, command text or process output.

- `workers[]` has integer `id`, optional `client_id`, `system_info` and
  `containers`. The latter two accept decoded JSON or JSON text. Containers
  use `slug`, `deployed_by`, `runtime`, `network` (a layer label) and `status`.
- `system_info` uses `device_type`, `os`, `features` and `layers`. Layer facts
  include `runtimes[]` with `name`, `gvisor`, `hostnet`, `net_raw`, an optional
  `proxy_runtimes` list, `kvm`, `pins.{default,overrides}` and public
  `gvisor_check` summary fields. `system_info.isolation` supplies `mode`,
  `network` and `fence.state`. `system_info.secure_vm` supplies a fictional
  `host` display label and `fence.{state,checked_at,reason}`. Top-level `now`
  is Unix seconds, default zero. The freshness limit is 600 seconds.
- `catalog` maps slugs to public `name` and optional
  `docker.{runtime,runtime_reason,network_mode,cap_add}`. `custom_services`
  lists registered `custom-` slugs. `config.worker_<client_id or id>_runtime_choice`
  seeds `{default,earners}` as an object or JSON text until the first write.
- For reports supply `has_url: true` (a capability flag only) and
  `status: "online"` on the worker. Optional `joining: true` or `transport`
  values `refused`, `unreachable`, `lost`, `timeout` model failures. The worker's
  top-level `isolation` holds `check`, `selftest`, `gvisor` or `enable` observations
  following the [worker replay schema](../worker-api/isolation.md). Use only
  the relevant section. No worker response body is supplied as a fixture.

## Replay examples

The Tower test reads these cases in order, inserts each caller and fixture,
and checks the exact response.

```json
[
  {
    "method": "POST",
    "path": "/api/workers/7/secure-vm/selftest",
    "caller": {"uid": 1, "role": "owner"},
    "fixture": {"workers": [{"id": 7, "has_url": true, "status": "online", "isolation": {"selftest": {"confirmed_worker": true, "secure_vm": true, "accepted": true}}}]},
    "body": null,
    "status": 200,
    "expected": {"status": "asked"}
  },
  {
    "method": "POST",
    "path": "/api/workers/7/runtime-choice",
    "caller": {"uid": 2, "role": "writer"},
    "fixture": {"workers": [{"id": 7}]},
    "body": {"choice": "runc"},
    "status": 403,
    "expected": {"detail": "Owner access required"}
  }
]
```

## Evidence and limits

Based on CashPilot c3c833f, app/main.py, app/deps.py, app/routers/layers.py,
app/layers_ui.py, app/placement.py, English messages, tests/test_layers_ui.py,
test_isolation_check.py, test_lan_fence.py, test_secure_vm_worker.py and the
[HTTP inventory](../../compat/http/routes.jsonl).

Tower only. No production mounting, authentication, persistence, command
generation, deployment, host changes, transport or probes. Secure VM commands
are excluded. Catalog and readiness facts are supplied by the harness.
Reports inherit the worker replay's partial observations. Public heartbeat
fields are allowlisted. Errors use English and simplified validation details
without echoed input. The caller gate runs before payload validation.
