# Synthetic worker directory

Call `routes()` once per scenario. Router clones share removals and imports.
For inspection pass a cloned `Shared::default()` to `routes_with_state`.
Insert trusted `Caller { uid, role }` and `Fixture(Value)` extensions on each
request. A missing caller yields 401. Use invented observations only.

| Route | Caller and behavior |
| --- | --- |
| GET `/api/workers` | Viewer, writer or owner. Name order, decoded inventory, enrollment, release tracks, billing and egress scores |
| GET `/api/workers/{worker_id}` | Same roles. Inventory and enrollment only. Only owners see a miner's pool user |
| DELETE `/api/workers/{worker_id}` | Owner. Forget the specified worker |
| POST `/api/workers/retire` | Confirmed worker. Matching `client_id` and an object at `system_info.secure_vm` |
| POST `/api/workers/earnings-import` | Confirmed worker. Matching `client_id` and optional `readings` array |
| POST `/api/workers/{worker_id}/command` | Writer or owner for start, stop, restart and remove. Owner for deploy. Accepts `command`, optional `slug` and object `spec`. Returns the in-process worker result for lifecycle observations under `workers[].lifecycle[slug]`, otherwise `{"status":"validated"}`. Adds an inert Tower `Intent` extension with only worker ID, command and slug |

## Observations and preservation

- `workers[]` contains integer `id`, unique `client_id`, name, status, synthetic
  URL, enrollment flags `key_confirmed` and `key_issued_at`, and decoded or
  JSON-text `apps`, `containers`, `system_info`. For role `worker`, uid is the
  worker row ID. Optional `worker_auth` models ok, enroll, reissue, invalid or
  unavailable. Only a confirmed row may import or retire. Reserve source
  `server` for local data.
- Supply UTC `now` as seconds or timestamp and `today` as YYYY-MM-DD. Both
  default to the epoch. Supply `ui_version` (default dev), `latest`,
  `android_latest`, `config`, `catalog` (slug strings), and `services`
  (slug and status). Egress uses fleet-summary's `exit-*`, `egress_signals`
  and `scores_unavailable`. Miner observations use `miner-*` labels, protocol,
  ok, read_at and figures. Pool URLs are omitted by returning null.
- `Directory::observations` removes matching workers, activity and proxied copies,
  retires active device identities and clears managed mode. Give replacement
  workers new IDs. Cost settings, other workers and history survive.
- `Batch::validate` uses fleet history validation for up to 2,000 rows with
  slug, date, balance and optional currency and fx_rate_usd. `Batch::commit`
  checks the independently bound source. Known rows use the earnings
  `Stream` type with optional local UUIDv4 `account_id`. Tagged streams extend
  the legacy schema. Daily retries update one close per stream. The
  `Imports::originals` journal keeps all accepted row values in input order,
  including duplicates, nulls and extra fields. Unmapped rows have no stream.
  Preservation is at the JSON value level, including round-trippable floats.

## Evidence and gaps

CashPilot c3c833f, app/main.py, deps.py, database.py, worker_proxy.py,
test_workers.py, test_locked_out_worker.py, test_secure_vm_worker.py and
test_beads_batch_63.py inform the decisions. The Tower cases use the
[HTTP inventory](../../compat/http/routes.jsonl) and replay the
[fleet import observations](../../compat/fleet/expected.json).

In-memory only. No authentication, credential handling, database, legacy
identity reconstruction, live lookups, remote calls or command execution.
Validation covers the outer command gates and literal address checks. It
excludes approvals, device claims, deployment schemas and side effects.
Schema errors report field locations in model order and omit rejected inputs
and validator context. Date messages use the English keys from the pinned
server. Path IDs still use Rust integer parsing, and the fleet model requires
JSON numbers for balances and exchange rates. No production mounting.
