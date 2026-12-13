# Synthetic fleet enrollment metadata

Use one `routes()` per scenario. Its Axum clones share only in-memory metadata.
Inject trusted `Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)`
extensions per request. All five operations require `owner`. No caller gets 401.
Other roles get 403, with separate messages for `reader` and `fleet`.

| Route | Implemented behavior |
| --- | --- |
| GET `/api/fleet/api-key` | Only `is_set` and `source`, derived from `configured` and `from_env`. Environment takes precedence over file and none. |
| POST `/api/fleet/enrollment-tokens` | Create public metadata only. Trim and validate `name`, default `upgrade_mode` to `announce` or accept `managed`. Reserve a sequential public ID under the same lock as the 20-live-record cap. |
| GET `/api/fleet/enrollment-tokens` | At most 50 records in descending ID order. Revoked takes precedence over used, then live until the exact one-hour deadline, then expired. |
| GET `/api/fleet/enrollment-tokens/{token_id}` | Add a matching synthetic worker or null. Only a confirmed worker with `probe=true` uses the injected reachability observation. Unknown ID gives 404. |
| DELETE `/api/fleet/enrollment-tokens/{token_id}` | Revoke an unused record, including an expired one. Unknown ID gives 404. Used or previously revoked gives 409. Audit failure cannot undo revocation. |

## Fixture contract

- Use invented names and positive integer IDs only. Provide UTC Unix seconds
  in `now` on every record request. The first store access seeds `records`
  once. Later requests can advance the clock or replace worker observations.
- Each seed needs `id`, `name` and `created_at` in seconds. Optional fields are
  `upgrade_mode`, `expires_at` (SQLite timestamp or ISO datetime), `revoked`
  (default false), `used_at` (seconds) and `client_id`. Missing or malformed
  expiry renders as null and counts as expired for unused, unrevoked records.
- `workers` entries need `id`, `client_id`, `online` and `confirmed`. Optional
  `issued_at` in seconds determines whether an unconfirmed worker has been
  pending for over 24 hours and is now incomplete. Optional `probe_ok` is a
  boolean. A requested confirmed probe without it returns 501. Public client
  and worker labels are generated from IDs.
- `configured`, `from_env` and `metadata_only` default to false. POST returns
  503 when unconfigured and 501 without explicit metadata mode or an
  `audit_ok` observation. False `audit_ok` leaves a revoked row and returns
  500. Invalid mode or name gives 400 and the live cap gives 409. Unknown
  body or fixture fields and invalid types return 422.

## Replay

Use these requests in order on the same router. Pass `caller` and `fixture`
as extensions and serialize `body` as application/json when present.

```json
[
  {
    "caller":{"uid":1,"role":"owner"},
    "fixture":{"now":0,"configured":true,"metadata_only":true,"audit_ok":true},
    "method":"POST","path":"/api/fleet/enrollment-tokens","body":{"name":"box-1"},
    "status":200,
    "response":{"id":1,"name":"box-1","upgrade_mode":"announce","created_at":"1970-01-01 00:00:00","expires_at":"1970-01-01 01:00:00","used_at":null,"client_id":null,"state":"live"}
  },
  {
    "caller":{"uid":2,"role":"writer"},"fixture":{"now":1},
    "method":"DELETE","path":"/api/fleet/enrollment-tokens/1",
    "status":403,"response":{"detail":"Owner access required"}
  },
  {
    "caller":{"uid":1,"role":"owner"},"fixture":{"configured":true,"from_env":false},
    "method":"GET","path":"/api/fleet/api-key",
    "status":200,"response":{"is_set":true,"source":"file"}
  }
]
```

## Evidence and limits

Based on CashPilot c3c833f, `app/main.py`, `app/deps.py`, `app/enrollment.py`,
`app/database.py`, `app/i18n/en.json`, `tests/test_enrollment_tokens.py`,
`tests/test_main_routes.py` and the [route inventory](../../compat/http/routes.jsonl).
The Tower cases in [tests/router.rs](tests/router.rs) cover access, status,
lifecycle, limits, audit outcomes and public worker observations.

No credentials, authentication, reveal handler, command generation, network
targets, worker contact, enrollment, claims, audit writes, database or
production mounting. Used records come only from seeds. POST excludes live
request fields and returns just the public record. Probe failures omit target
details and use a fixed message. Errors are English and schema errors omit
rejected input. Expiry parsing covers the documented timestamp formats.
