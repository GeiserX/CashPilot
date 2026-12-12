# Synthetic service settings

Use `cashpilot_service_settings_api::routes()` with Tower. The host injects
`Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` through
request extensions. The first authorized operation reaching the store seeds
one in-memory replay. An absent fixture starts empty. Router clones share
updates and deletions, and later fixtures do not reset them. Use a new router
for a different snapshot. Desktop callers can use `Settings::new(Seed)` and
its `masked`, `save`, `clear` and `health` methods directly.

| Method and path | Behavior |
| --- | --- |
| GET /api/config | Owner gets public strings and an always-present `_secrets` map of boolean flags |
| POST /api/config | Owner sends `data` with string values and optional `expected_tariff` with string `price` and `currency` |
| DELETE /api/config/{slug} | Owner clears that service’s flags, observations and signup bonus. Missing or empty field list gives 404 |
| GET /api/credentials/health | Present fields with injected observations in service and field order. Viewers and writers can read this list |

Missing caller gives 401. Reader and fleet roles get 403 on every route.
Other non-owners get 403 on config. Caller checks precede POST decoding.

## Replay examples

Pass each example's caller and fixture as extensions, then submit the method,
path and JSON body. The first example saves `GBP` and `7`. A following GET
on the same router also returns `"_secrets":{"demo_primary":true}`.

```json
{
  "caller": {"uid": 7, "role": "owner"},
  "fixture": {
    "config": {"demo_signup_bonus": "2.5", "ip_checks": "local"},
    "services": [{"slug": "demo", "fields": [
      {"name": "primary", "present": true,
       "health": {"age_hours": 2.36, "expected_lifetime_hours": 24, "status": "fresh"}}
    ]}]
  },
  "method": "POST",
  "path": "/api/config",
  "body": {"data": {"worker_c7_rent": "7", "worker_c7_rent_currency": "gbp"}},
  "expected": {"status": 200, "body": {"status": "saved"}}
}
```

```json
{
  "caller": {"uid": 7, "role": "writer"},
  "fixture": {},
  "method": "POST",
  "path": "/api/config",
  "body": {"data": {"ip_checks": "off"}},
  "expected": {"status": 403, "body": {"detail": "Owner access required"}}
}
```

## Accepted data

- Use synthetic service slugs, field names and machine IDs of 1–64 ASCII
  letters, digits, underscores or hyphens. Omit `present` for no stored flag.
  Explicit false remains visible. Only true plus `health` produces a row.
  Supply numeric `age_hours` and a status of `fresh`, `expiring_soon`,
  `likely_expired` or `no_known_expiry`. Optional metadata includes integer
  `expected_lifetime_hours`, RFC 3339 `expires_at`, field `durable` and
  service `rejected`. Complete durable coverage suppresses estimated expiry.
  Rejection takes precedence. No status is inferred from a clock.
- Public keys include `ip_checks` (off/local/online), declared
  `{slug}_signup_bonus`, `power_currency`, `power_price_per_kwh` and
  `electricity_price_per_kwh`. The first nonempty price wins. A tariff
  precondition applies to empty updates and tariff edits. Mismatch returns
  HTTP 200 with `status: conflict`, `saved: false` and the current price
  and currency. No keys change. Removing an existing price returns
  `cleared` when checked or when both price keys are cleared together.
- Both `worker_{id}_` and `power_device_{id}_` support `watts`, `heat`,
  `heat_cop`, `heat_price` and `heat_months`. Active heat sources
  (resistive, heat_pump, fuel) require merged months from 1 to 12.
  Workers also support `dedicated`, `unmetered`, `upgrade_mode`
  (announce/managed), `rent` and `rent_currency`. Clearing rent clears
  its unit. Use finite numeric strings, three-letter currencies and
  true/false strings. Empty strings clear optional values.

## Evidence and limits

Based on CashPilot c3c833f, the HTTP route inventory, app/main.py, deps.py,
database.py, credential_expiry.py, machine_economics.py and the English
catalog. The Tower cases follow test_main_routes, test_update_feature,
test_auth_precedes_body_validation and test_credential_expiry.

Only small synthetic JSON requests are supported. POST has a 1 MiB limit,
redacted 422 model errors and a stricter public allowlist than Python.
Unsupported settings fail with 400 before changes. No authentication,
credential values or tests, provider calls, deployment records, collection,
consent side effects, arbitrary config, persistent storage or live operations.
