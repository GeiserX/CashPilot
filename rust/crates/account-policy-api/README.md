# Synthetic account policy

Use `routes()` only in process. Send an empty POST with trusted Tower
extensions `Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)`.
Desktop can call `decide` directly. Both return a decision about supplied
observations. HTTP exposes `AuditDecision` (actor ID, action with target,
outcome) in response extensions only. Neither pinned handler writes an
audit row. There is no mutable state to share across requests.

- `/api/users/me/password` accepts viewer, writer or owner. UID zero is
  refused. A matching target, `current_ok: true`, length at least 10,
  `differs: true` and `status: "applied"` are required for 200, in that order.
- `/api/users/{user_id}/password` requires owner. A nonpositive caller ID
  cannot target an owner. Check this before length. Omit both verdicts.
  `status: "refused"` models a guarded update refused after lookup (403).
  Only `"applied"` can produce 200.
- Missing caller gives 401. Reader and fleet give distinct 403 responses.
  Target is a positive synthetic i64 ID with role viewer, writer or owner.
  Explicit `target: null` means missing at lookup. Status `"missing"` means
  missing at completion. Both return 404. Length counts Unicode code points.
  Omit facts after an earlier denial. Incomplete or unsupported decisions
  return 501. Invalid shapes, unknown fields and wrong target IDs give 422.

## Replay

Each row supplies the two extensions and expected HTTP result. No request
body or query is supported.

```json
[
  {
    "method":"POST","path":"/api/users/me/password",
    "caller":{"uid":7,"role":"viewer"},
    "fixture":{"target":{"id":7,"role":"viewer"},"current_ok":true,"length":10,"differs":true,"status":"applied"},
    "status":200,"response":{"status":"password_changed"}
  },
  {
    "method":"POST","path":"/api/users/me/password",
    "caller":{"uid":7,"role":"writer"},
    "fixture":{"target":{"id":7,"role":"writer"},"current_ok":false,"length":9,"differs":false},
    "status":403,"response":{"detail":"Current password is incorrect"}
  },
  {
    "method":"POST","path":"/api/users/8/password",
    "caller":{"uid":3,"role":"owner"},
    "fixture":{"target":{"id":8,"role":"owner"},"length":10,"status":"applied"},
    "status":200,"response":{"status":"password_set"}
  },
  {
    "method":"POST","path":"/api/users/8/password",
    "caller":{"uid":0,"role":"owner"},
    "fixture":{"target":{"id":8,"role":"viewer"},"length":10,"status":"refused"},
    "status":403,"response":{"detail":"Sign in to the dashboard to set an owner's password"}
  }
]
```

## Evidence and limitations

CashPilot c3c833f, `app/main.py` lines 14713–14777, `app/deps.py`,
`app/database.py`, `app/i18n/en.json`, `tests/test_main_routes.py`,
`tests/test_identity_ledger.py`, `tests/test_auth_precedes_body_validation.py`
and the [route inventory](../../compat/http/routes.jsonl).

English messages only. Path errors omit rejected input. Unknown self roles
and unsupported facts fail closed. No live request models, user data,
authentication, credential or session processing, account changes, logging,
database, provider, network, middleware or production mounting. Success
strings describe the replayed status only.
