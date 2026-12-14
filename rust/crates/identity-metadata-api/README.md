# cashpilot-identity-metadata-api

Synthetic, in-process metadata decisions for CashPilot c3c833f. Use `routes()`
with Tower and inject `Caller { uid: i64, role: String }` and
`Fixture(serde_json::Value)` on each request. A positive-UID owner is required.
Missing callers receive 401, all other roles and nonpositive owners receive 403.
One router and its clones share writes. Use the same seed for all requests in a
scenario. A missing, changed or unsupported seed returns 422. Desktop can use
`Ledger::from_fixture` and `Owner::check` directly.

| Method and path | Implemented metadata decision |
| --- | --- |
| GET /api/identities | Sort by status, slug, worker ID, instance text, descending row ID. Derive labels, pending, forgettable and changeable. |
| POST /api/identities | Add a manual row for a preapproved record. Match public key or label ignoring case and repeated spaces. Reject duplicates for the same service, worker, copy and key. |
| DELETE /api/identities/{identity_id} | Forget a retired, manual, node or expired pending row. Protect active rows and unexpired holds. |
| POST /api/identities/{identity_id}/change | Check eligibility, evidence, sharing and replacement consent. Retire the previous row and reactivate or add the replacement in memory. Return its row ID and `metadata_changed`. |
| GET /api/identities/reuse/{slug}?key=FIELD&worker_id=1 | Offer distinct manual and retired deployment records for the exact catalog field. Show current workers in ID order, excluding the optional worker. Missing or unknown keys return 404. |

## Replay

The Tower test reads these steps in order. Each `caller` and the common
`fixture` are trusted extensions. Only `body` goes in the JSON request.

```json
{
  "fixture": {
    "services": {
      "demo": {"name":"Demo","deployable":true,"fields":{"FIELD":"Public field"},"manual_labels":["Extra label"]}
    },
    "workers": {"1":"Box A","2":"Box B","3":"Box C"},
    "records": {
      "71":{"slug":"demo","key":"FIELD","valid":true},
      "72":{"slug":"demo","key":"FIELD","valid":true},
      "73":{"slug":"demo","key":"FIELD","valid":true,"used_by":[3]},
      "74":{"slug":"demo","key":"FIELD","valid":false}
    },
    "rows": [
      {"id":8,"slug":"demo","worker_id":2,"key":"FIELD","kind":"env","status":"active","record_id":72},
      {"id":7,"slug":"demo","worker_id":1,"key":"FIELD","kind":"env","status":"active","record_id":71,"recorded":true,"simple_change":true}
    ]
  },
  "steps": [
    {"caller":{"uid":1,"role":"viewer"},"method":"GET","path":"/api/identities","status":403},
    {"caller":{"uid":1,"role":"owner"},"method":"GET","path":"/api/identities","status":200},
    {"caller":{"uid":1,"role":"owner"},"method":"POST","path":"/api/identities","body":{"slug":"demo","worker_id":1,"label":"Public field","record_id":73},"status":200,"response":{"id":9}},
    {"caller":{"uid":1,"role":"owner"},"method":"GET","path":"/api/identities/reuse/demo?key=FIELD","status":200},
    {"caller":{"uid":1,"role":"owner"},"method":"DELETE","path":"/api/identities/9","status":200,"response":{"status":"deleted"}},
    {"caller":{"uid":1,"role":"owner"},"method":"POST","path":"/api/identities/7/change","body":{"record_id":72},"status":409,"error":"identity_in_use"},
    {"caller":{"uid":1,"role":"owner"},"method":"POST","path":"/api/identities/7/change","body":{"record_id":72,"allow_shared_identity":true,"replace_existing":true,"expected_containers":{"1":"7"}},"status":200,"response":{"status":"metadata_changed","id":10}}
  ]
}
```

## Schema and limits

- Supply only invented public labels, 1–64 ASCII letters, digits, spaces,
  underscores or hyphens, starting with a letter or digit. `services` defines
  approved field keys and labels. Optional `manual_labels` allow additional
  exact names for manual entries only. Workers use positive numeric IDs.
- Each opaque positive `record_id` refers to a fixture record scoped to one
  service and field. Assign the same ID for equal records. `valid` attests
  that the candidate passes field rules. Optional `used_by` adds worker IDs
  observed outside the ledger. Removed workers are excluded from conflicts.
  The API never accepts a raw identity. `masked` uses the empty-value placeholder `...` and timestamps are
  null. `readable` indicates an opaque reference is present.
- Row `id` is a distinct positive path ID. Kinds are `env`, `node` (active or
  retired), and `manual` (manual status). Source follows kind. `instance`
  defaults to `"1"`. Numeric copies, `p2` and pending `u2` or `u2.1` are
  supported. Only `expired:true` attests that a pending hold reached six
  hours. For POST creation, `copy` accepts 1–32 and defaults to 1 for absent,
  null or empty input.
- A change requires active deployable copy 1, `recorded:true` and
  `simple_change:true` attesting a single supported target with no additional
  approvals. The last two flags default to false. `replace_existing:true`
  and exactly `expected_containers:{"1":"<current row id>"}` bind consent
  to this synthetic row. Sharing also requires `allow_shared_identity:true`.
  Other copies on the worker and incomplete active field evidence block changes.
- Evidence comes from `compat/http/routes.jsonl`, the identity handlers in
  `app/main.py`, ledger rules in `app/database.py`, English messages in
  `app/i18n/en.json`, and the ledger and change tests under `tests/`.
  Validation is stricter than the server for unknown fields and malformed
  inputs. There is no export, reveal, backup, secret handling, authentication
  flow, real identity creation, deployment, audit storage, I/O or execution.
