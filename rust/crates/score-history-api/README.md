# Synthetic score history

Use one `routes()` per scenario. Supply trusted Tower extensions
`Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` on each
request. A missing caller gets 401. The reader and fleet roles get 403 on all
three routes. The pure `history::History` methods also work without Axum.

| Method and path | Result |
| --- | --- |
| GET `/api/ip-scores` | Mode and scores keyed by known synthetic labels. Only owners see proxy-only labels. |
| POST `/api/ip-scores/refresh` | Owner only. A known label returns its current projection. Unknown labels get 404 and invalid bodies get 422. An eligible online refresh records an inert intent. |
| GET `/api/ip-checks` | Owner only. Mode, override, list and table ages, source availability, usage and pause durations. |

## Fixture

Use invented public facts only. All times are integral Unix seconds. Omitted
`now` is zero. Valid `mode_override` wins over `config.ip_checks`. Both accept
off, local or online, ignoring case and surrounding whitespace. Default is local.

- `workers[].system_info` is an object or JSON text. Use `egress_ip` labels
  such as `exit-a` with only ASCII letters, digits and hyphens after `exit-`.
  Android `device_type` or `os` excludes a worker. Shared residential or hosting
  `egress_network_type` hints add a source when they agree.
- `proxies[].state.last_exit_ip` supplies a static label. When
  `definition.rotating` is true only `state.last_test_exit_ip` counts.
  History by itself never grants membership.
- `history[label].local` holds historical `verdict`, `score` (0–100), `ip_type`,
  `flags` and `reasons`. Optional `combined` holds the same facts plus a nonempty
  `contributors` array of source IDs. It applies only when all contributors
  are enabled and have successful data. The projection filters public fields
  and orders reason codes. Supply consistent historical facts for the scenario.
- At the same level as `local`, optional `asn` uses a synthetic integer `number`,
  a `network-` label for `name` and a two-letter uppercase `country`.
  `local_sources` maps dc_list, tor_list, drop_list and ipsum to booleans.
  `answers[id]` contains `ok`, `at`, optional `has_data` (default true),
  `fails` and `next_at`. A successful answer remains fresh for strictly
  less than 86,400 seconds. Omit `at` for a timeless custom observation.
  Stale records can still contribute. `checked_at` uses the latest successful stamp.
- `sources[id]` supplies only `key_set` (boolean), UTC `day` (YYYY-MM-DD),
  `used` and `paused_until` for proxycheck, ipapi_is and abuseipdb.
  `custom_enabled` permits custom_url history. Host fields use synthetic labels.
  `lists[id]` and `network_table` take `modified_at` for presence and optional
  `rows`. The latter also accepts a `download_enabled` boolean.
- `history[label].queued` supplies observed pending work. Reads never schedule
  work. Router clones share refresh intents until a supplied `settled_at`
  reaches the request time. The 600-second force cooldown, pauses, daily
  caps and failure backoff govern eligibility. No intent changes the history.

## Tower examples

The test replays these cases and checks the entire response.

```json
[
  {
    "method": "POST",
    "path": "/api/ip-scores/refresh",
    "caller": {"uid": 1, "role": "owner"},
    "fixture": {
      "now": 10,
      "config": {"ip_checks": "online"},
      "workers": [{"system_info": {"egress_ip": "exit-demo"}}],
      "history": {"exit-demo": {
        "local": {"verdict": "fair", "score": 51, "ip_type": "business", "reasons": ["business"]}
      }}
    },
    "body": {"ip": "exit-demo"},
    "status": 200,
    "expected": {
      "ip": "exit-demo", "mode": "online", "state": "pending",
      "verdict": "fair", "score": 51, "ip_type": "business",
      "flags": {"hosting": null, "vpn": null, "proxy": null, "tor": null, "abuse": null},
      "asn": null, "reasons": ["business"], "sources": [], "checked_at": null
    }
  },
  {
    "method": "GET",
    "path": "/api/ip-checks",
    "caller": {"uid": 1, "role": "writer"},
    "fixture": {},
    "body": null,
    "status": 403,
    "expected": {"detail": "Owner access required"}
  }
]
```

## Evidence and scope

CashPilot c3c833f, app/main.py, app/routers/ip_checks.py, app/deps.py,
app/ip_quality.py, app/ipgeo.py, English messages, tests/test_ip_quality.py
and the [HTTP inventory](../../compat/http/routes.jsonl) lines 153–155.

Offline projections only. No real addresses, hostnames, credentials, environment
reads, reputation calculations, lookups, automatic queues, background workers,
persistence or production mounting. Body errors omit input and use simplified
English validation details. Authorization runs before validation.
