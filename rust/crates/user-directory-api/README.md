# Synthetic user directory

Create one `routes()` router per scenario. The host inserts trusted
`Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` extensions
on each request. Missing callers get 401. Only the exact role `owner` has
access. Reader and fleet callers get their own 403 messages.

| Operation | Behavior |
| --- | --- |
| GET `/api/users` | Public rows in ascending numeric ID order |
| PATCH `/api/users/{user_id}` | JSON `role` must be `viewer`, `writer` or `owner`. Assigning owner requires a positive caller ID. Rejects self-demotion and demotion of the sole owner |
| DELETE `/api/users/{user_id}` | Rejects self-deletion before lookup. The pinned DELETE handler has no last-owner check |

The first owner request with a valid request shape seeds the directory from
`users` (default empty). Give rows unique integer IDs, string usernames,
roles and creation timestamps. Short fixtures may omit `created_at`. Unknown
columns are discarded. Clones share writes and subsequent seeds are ignored.
Optional per-request `locale` and `translations` supply a web catalog of
message keys mapped to `{ "text": "...", "source": "..." }`. The shared
i18n crate checks source hashes and falls back to English.

## Replay

The Tower test reads this example and replays the steps in order. The caller
and fixture go in extensions. Only `body` goes in the JSON request.

```json
{
  "fixture": {
    "users": [
      {"id": 8, "username": "sample-b", "role": "viewer", "created_at": "2025-01-02 00:00:00"},
      {"id": 3, "username": "sample-a", "role": "owner", "created_at": "2025-01-01 00:00:00"}
    ]
  },
  "steps": [
    {
      "caller": {"uid": 3, "role": "owner"},
      "method": "PATCH", "path": "/api/users/8", "body": {"role": "writer"},
      "status": 200, "response": {"status": "updated"}
    },
    {
      "caller": {"uid": 0, "role": "owner"},
      "method": "PATCH", "path": "/api/users/3", "body": {"role": "viewer"},
      "status": 400, "response": {"detail": "Cannot remove the last owner"}
    },
    {
      "caller": {"uid": 3, "role": "owner"},
      "method": "GET", "path": "/api/users",
      "status": 200, "response": [
        {"id": 3, "username": "sample-a", "role": "owner", "created_at": "2025-01-01 00:00:00"},
        {"id": 8, "username": "sample-b", "role": "writer", "created_at": "2025-01-02 00:00:00"}
      ]
    },
    {
      "caller": {"uid": 3, "role": "owner"},
      "method": "DELETE", "path": "/api/users/8",
      "status": 200, "response": {"status": "deleted"}
    }
  ]
}
```

## Evidence and limits

CashPilot `c3c833f`, `app/routers/users.py`, `app/deps.py`,
`app/database.py`, `app/main.py`, `app/i18n/en.json`, tests for main routes,
identity ledger and i18n, and the [HTTP inventory](../../compat/http/routes.jsonl).
Desktop can use `Caller::owner` and `Directory` directly.

Synthetic, in-memory data only. No authentication, password or session
handling, database, middleware, external calls or production mounting.
IDs fit i64. Validation returns a single 422 detail without echoing inputs
or parser context. An absent caller always gets 401.
