# Synthetic audit and activity API

Use `cashpilot_activity_api::routes()` in Tower with trusted request extensions
`Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)`. Only the
`owner` role has access, including uid 0. Missing callers get 401. Other roles
get 403. Use one router per synthetic dataset and repeat the base fixture on each
request. Clones share in-memory switch changes and deletion markers. A fresh
router starts clean. Desktop callers can deserialize `Records` and use
`Period`, the view methods and `Changes` directly.

| Method and path | Inputs and behavior |
| --- | --- |
| GET `/api/audit` | `limit` defaults to 100 and clamps to 1–1000. Newest ID first. |
| GET `/api/activity/summary` | `days` accepts 1 (default), 7 or 30. Excludes Android workers. |
| GET `/api/activity/container` | `worker_id` defaults to 0. Requires `container`. Same `days` choices. Raw rows cover only 24 hours. |
| POST `/api/activity/settings` | JSON `worker_id` and `enabled`. Turning off clears round status and removes raw rows. |
| POST `/api/activity/delete` | JSON `worker_id`. Clears round status and all three activity tables for that worker. Preserves the switch. |
| POST `/api/activity/asn/refresh` | No body. Enabled attempts add a `RefreshIntent { uid }` response extension, including busy and failed attempts. |

## Fixture

Omitted arrays and maps are empty. Use invented database rows with unique sample
keys. Time fields are Unix seconds except for UTC `created_at` strings in
`YYYY-MM-DD HH:MM:SS` format. See [Tower tests](tests/routes.rs) for complete examples.

- `now` defaults to 0. `workers` rows have `id`, `name`, `client_id`, `status` and
  `system_info` (JSON text or object with `os`, `device_type` and `features`).
  `config` maps `worker_<client_id>_activity` or numeric fallback keys to flag strings.
  `last_status` maps worker IDs to `worker_status`, `window_end` and `leftover_probes`.
- All activity rows carry `worker_id` and `container`. `activity_samples` includes
  `window_end`, `status`, `reason`, `members`, `network_mode`, `listen_ports`, `est_max`,
  `remotes_total`, `truncated`, `opens` and `attempt_fails`. `activity_hourly` uses
  `hour`, `dim`, `value` and `sightings`. `activity_dest_raw` uses `window_end`, `dir`,
  `proto`, `ip`, `port`, `class`, `asn`, `cc` and `seen`.
- `alerts` uses `id`, `kind`, `subject` and `created_at`. `audit_events` uses `id`,
  `created_at`, `action`, `target`, `outcome`, `actor`, `actor_uid`, `worker_id` and `detail`.
- `asn` defaults to `{"present":false,"age_seconds":null,"rows":null,"download_enabled":true}`.
  `refresh` is `ok` (default), `busy` or `failed`. Set `raw_delete_failed` to true
  to simulate a failed raw purge while keeping the switch off.

## Evidence and gaps

Pinned CashPilot `c3c833f` sources include `app/main.py`, `app/routers/activity.py`,
`app/activity_ui.py`, `app/database.py`, `app/ipgeo.py`, `app/placement.py`,
`app/deps.py`, `tests/test_activity_ui.py` and the [route baseline](../../compat/http/routes.jsonl).
No capture, downloads, ingestion, persistence, session handling or production mount.
Deletion markers cover the whole fixture for that worker, including later requests.
The host supplies any updated ASN observations. Errors use English. Query validation precedes the owner check on GET. Writes check the role first. JSON parser diagnostics and integers outside
the signed 64-bit range can differ from FastAPI.
