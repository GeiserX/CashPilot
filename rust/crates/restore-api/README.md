# cashpilot-restore-api

Disposable English-language replay of two dashboard routes at server `c3c833f`.
Use `routes()` with trusted `Extension(Caller { uid, role })` and
`Extension(Fixture(value))` on each request. Clones share one simulation.
Desktop can call `Simulation::default()` and its `upload` and `restore` methods
directly. No production mounting. All handler responses carry
`x-cashpilot-dry-run: true`.

- `POST /api/restore/upload` takes an empty body. The host supplies public
  metadata in `upload`. A nonempty body is refused without reading it.
  The reply describes the catalog targets, history and destination choices.
- `POST /api/restore` takes a JSON object with only `upload_id`, `worker_id`,
  optional `confirm_name` and optional boolean `allow_plain_http`. The HTTP
  adapter limits this object to 16 KiB. The handler rechecks placement and
  history, evaluates the prompts and projects the observed outcome.
- Both require a positive owner UID. Missing callers get 401, other callers
  get 403. Missing or invalid simulation state and unobserved final outcomes
  return 501. Use synthetic labels only. Never supply files or credentials.

## Replays

Start each example with a fresh router. Inject the caller and fixture on both
requests. Make the empty upload first, then send only `restore_body` as JSON.
The first example returns 200 twice. The restore reply has service
`MystNodes`, worker `box-a`, three files, target `/var/lib/mysterium-node`
and `started` false.

```json
{
  "caller": {"uid": 7, "role": "owner"},
  "fixture": {
    "simulation": true, "now": 1000,
    "upload": {
      "bytes": 2048, "header_bytes": 128, "valid_header": true,
      "version": 1, "mode": "passphrase", "slug": "mysterium",
      "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    },
    "workers": [
      {"id": 1, "name": "box-a", "status": "online", "features": ["state_restore"]}
    ],
    "phrase_present": true, "step_up": "confirmed",
    "outcome": {"kind": "restored", "files": 3, "started": false}
  },
  "restore_body": {"upload_id": "simulation-1", "worker_id": 1, "confirm_name": "MystNodes"}
}
```

The second preview succeeds. Restore returns 400 with
`detail.error` equal to `restore_plain_http`. The upload remains available.

```json
{
  "caller": {"uid": 7, "role": "owner"},
  "fixture": {
    "simulation": true,
    "upload": {
      "bytes": 2048, "header_bytes": 128, "valid_header": true,
      "version": 1, "mode": "passphrase", "slug": "mysterium",
      "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    },
    "workers": [
      {"id": 2, "name": "box-b", "status": "online", "features": ["state_restore"], "plain_http": true}
    ]
  },
  "restore_body": {"upload_id": "simulation-1", "worker_id": 2}
}
```

## Host observations

- `now` and all observation times are UTC epoch seconds. The default clock
  starts at zero. Advance it explicitly. A sweep on each valid request drops
  uploads at 900 seconds and IDs in `missing`, except those matching the
  `inflight` digest. Any in-flight digest blocks restore. `receiving` counts
  other uploads toward the four slots. The HTTP length and observed bytes
  are capped at 65 MiB. `stalled` represents the 60-second idle deadline.
  `valid_header` summarizes format and magic checks. Header size is limited
  to 64 KiB. Optional `made_on` can add a conflict for an unknown file.
- Supply current `workers` and oldest-first seed `ledger` on each request.
  Worker fields beyond the examples include `android`, `desktop`, `partial`,
  `heartbeat`, slug lists `runs` and `deployed`, and `states` mapping slugs to
  lists of synthetic volume labels or nulls. Rows require `slug`, `sha256`,
  `worker_id`, `source` (export, restore or pending) and `first_seen`.
  Optional `origin` links related rows. `here` and `last_seen` support
  comparison against a newer complete inventory. A pending row holds
  the identity even before a service appears.
- `phrase_present` defaults to false. `step_up` is missing (default), failed,
  limited or confirmed. These are observations of prompt outcomes only.
  `plain_http_now` models a late transport change. Final `outcome.kind`
  accepts changed, not_enrolled, volume_exists, unreachable, dropped, timeout
  or restored. Restored requires `files` and `started` and accepts `here`.
  Final attempts consume the upload. Dropped and timeout add pending rows.
  A successful retry on that worker settles them. Report current deployments
  through subsequent worker observations.

## Evidence and limits

The route inventory is in `compat/http/routes.jsonl`. Decisions and text
follow `app/main.py`, `app/deps.py`, `app/state_backup.py`, `app/database.py`,
`app/i18n/en.json` and `tests/test_restore_from_ui.py`. The embedded catalog
projects public English names, critical targets and literal named mounts
from the pinned service YAML. Missing mounts disqualify the whole service.
Tower cases cover prompts, restrictions, expiry, lineage, retries and outcomes.
The [settings HTTP replay](../../compat/settings-http/README.md) compares
complete preview responses and selection errors against ASGI. Successful
receipts for both started and waiting workers are Tower-only checks.

Simulation uses deterministic IDs, injected time and observations, and
in-memory writes. It omits background timers, raw streams, archive processing,
cryptography, authentication, audit persistence, deployment, network and
host operations. Only the listed worker outcomes are modeled. Unknown JSON
fields are refused and confirmation uses lowercase matching for the pinned
English names.
