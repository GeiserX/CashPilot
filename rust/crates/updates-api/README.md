# CashPilot server update replay

Use `cashpilot_updates_api::routes()` with Tower in memory. Supply trusted request
extensions `Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)`.
A missing caller gets 401. Reader and fleet roles get 403. Only status permits
ordinary viewers and writers. All other operations require the owner role.

| Operation | Behavior |
| --- | --- |
| GET /api/update-status | Compare the dashboard version with cached release and security tags. |
| GET /api/update-info | Combine the selected worker's simulated install facts with its heartbeat and the server policy. |
| POST /api/update | Check management and worker policy and record an update intent. |
| GET /api/env-info | Return six ordered synthetic settings, including presence flags for the two secret fields. |
| GET /api/image-updates | Return settings, capabilities, services and up to 200 newest history rows with no-store caching. |
| PUT /api/image-updates | Replace mode, hour and overrides. Preserve the daily stamp and end the offer. |
| POST /api/image-updates/run | Record the enabled targets for a manual check or report a busy check. |

## Fixture

All fields are optional. Use invented data only. The following example selects
worker 7 automatically. Both worker routes accept an explicit integer `worker_id`
query parameter. The URL field indicates command support and is never contacted.

```json
{
  "release": {"enabled": true, "current": "3.5.1", "latest": "v3.5.3", "security_tags": ["v3.5.2"]},
  "config": {"worker_box_upgrade_mode": "managed", "image_updates": {"mode": "notify", "hour": 4}},
  "workers": [{
    "id": 7, "client_id": "box", "name": "Example", "status": "online", "url": "fixture",
    "system_info": {"version": "3.5.0", "features": ["image_updates"], "docker_available": true},
    "containers": [{"deployed_by": "worker", "slug": "demo"}],
    "updates": {
      "worker": {"project": "sample", "working_dir": "/sample", "service": "w"},
      "resolved": {"w": {"image": "sample:3.5.3"}}
    }
  }],
  "env": {"CASHPILOT_API_KEY": false, "CASHPILOT_SECRET_KEY": true, "TZ": "UTC"},
  "catalog": {"demo": {"name": "Demo"}},
  "custom_services": [{"slug": "demo", "definition": {"name": "Example service"}}],
  "history": [{"id": 1, "worker_id": 7, "slug": "demo", "created_at": "2026-11-28", "result": "available", "old_digest": "old", "new_digest": "new", "detail": ""}],
  "running": false
}
```

- `workers[].updates` follows the [worker simulator schema](../worker-api/updates.md).
  The service evaluates those observations through two fixed in-process Tower routes.
  The card uses `system_info.version` for its comparison. A Desktop reports
  `system_info.device_type` as `desktop`.
- `system_info`, `containers` and `config.image_updates` also accept JSON text.
  Missing or corrupt settings default to off at hour 4. PUT requires `mode`
  (off, notify or auto) and `hour` (0–23). Optional `services` and `workers` maps
  accept the same modes. Null removes an override. A service choice takes
  precedence over the worker choice, then the fleet default. Stored settings
  may include `offer` and `last_run`.
- `env` accepts boolean presence only for the two key fields. The other fields
  are synthetic strings named `CASHPILOT_HOSTNAME_PREFIX`, `CASHPILOT_COLLECT_INTERVAL`,
  `CASHPILOT_DATA_DIR` and `TZ`.
- Clones share saved settings and pending operations. Successful POSTs carry
  an inspectable `Intent` response extension. A fresh router resets the replay.
  No background task completes an intent or creates history.

## Evidence and limits

Based on CashPilot `c3c833f`, [HTTP inventory](../../compat/http/routes.jsonl)
entries 77, 84–86 and 102–104, and the corresponding handlers in `app/main.py`.
The pure helpers follow `version.py`, `update_check.py` and `image_updates.py`.
Tower cases in [tests/routes.rs](tests/routes.rs) cover examples from
`test_update_feature.py`, `test_main_routes.py` and `test_main_deploy_routes.py`.
What one image check does is tested in the server, in
[images/tests.rs](../../apps/server/src/action_routes/images/tests.rs).

Synthetic English responses only. No production mount, host inspection, network,
credentials, update execution, notification refresh, scheduling or persistence.
Worker query validation precedes the inline role check. JSON decoder wording and uncommon
integer coercions can differ from FastAPI. Worker preflight coverage follows
the sibling simulator.
