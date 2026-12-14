# Public proxy directory

This crate models the 11 server operations under `/api/proxies` using in-memory
metadata. The host injects `Extension(Caller { uid, role })` and
`Extension(Fixture(value))` per request. A missing caller receives 401.
Every role except `owner` receives 403, with distinct reader and fleet details.
The host is responsible for caller identity. Direct users of `Directory` must
call `require_owner` themselves.

The first authorized operation that reaches the directory seeds its rows.
Router clones share that directory. Use a fresh `routes()` for each independent
scenario. Workers, services, dates and outcomes are observations read afresh
on each request. No worker action runs. Success on a worker-dependent path
requires a matching observation unless only a local orphan record is removed.

## Routes

All paths below are relative to `/api/proxies`. Success is 200 unless noted.

| Method | Suffix | Behavior |
| --- | --- | --- |
| GET | base | List rows ordered by ID and copies by worker and slug. Group running observations by label and show clashes, rotating and unknown groups. |
| POST | base | Add a named public metadata row. Allocate a monotonic ID. |
| POST | `/import` | Preview lines, duplicates, errors and counts. Only JSON `dry_run: false` writes ready rows. |
| PATCH | `/{proxy_id}` | Merge validated settings. Enabling a cap starts a fresh period. Removing or raising it above use clears the stop. |
| DELETE | `/{proxy_id}` | Remove the row, or return 409 while copies exist, including pending removals. |
| POST | `/{proxy_id}/test` | Record a supplied successful observation for `worker_id` or the single eligible worker. |
| GET | `/{proxy_id}/copies/needs` | Require `slug`. Show refusal, ordered acknowledgements, volume labels and overlap. Optional `worker_id` selects recorded volumes and excludes the copy itself. |
| POST | `/{proxy_id}/copies` | Validate `worker_id`, `slug` and `acknowledged`. Record a confirmed copy and any overlap warning. Missing acknowledgements return 400 and required additional approval returns 403. |
| POST | `/{proxy_id}/copies/{worker_id}/{slug}/{command}` | Accept an observed `start` or `stop` for an existing copy and clear its automatic stop mark. Invalid commands return 400. A cap blocks starts and adds with 409. |
| DELETE | `/{proxy_id}/copies/{worker_id}/{slug}` | Mark pending with 202, clear a confirmed removal, or drop only the local record when the worker is absent from the fixture. |
| POST | `/{proxy_id}/reset-usage` | Clear usage and cap state. List only observed restarts of copies previously stopped by the cap, skipping pending removals. |

## Synthetic fixtures

The following JSON envelopes describe individual Tower requests. Inject
`caller` and `fixture` as extensions and send only `body` as JSON. Omit the
caller extension for a 401. Use an empty body when `body` is absent.

```json
{
  "method": "POST",
  "path": "/api/proxies/4/copies",
  "caller": {"uid": 1, "role": "owner"},
  "fixture": {
    "today": "2001-02-03",
    "proxies": [
      {"id": 4, "definition": {"name": "Four", "kind": "http", "label": "label_D", "cap_gb": 1},
       "state": {"used_bytes": 64, "last_exit": "label_A"}, "copies": []}
    ],
    "workers": [{"id": 7, "name": "Box", "eligible": true, "supported": true}],
    "services": [{"slug": "demo", "needs": ["account_risk"], "records": [{"worker_id": 7, "volumes": ["data"]}]}],
    "outcomes": [{"proxy_id": 4, "worker_id": 7, "slug": "demo", "deployed": true, "exit": "label_A"}]
  },
  "body": {"worker_id": 7, "slug": "demo", "acknowledged": ["account_risk"]},
  "expected_status": 200,
  "expected_json": {"status": "deployed", "exit_ip": "label_A", "country": null}
}
```

```json
{
  "method": "POST",
  "path": "/api/proxies/import",
  "caller": {"uid": 2, "role": "writer"},
  "fixture": {},
  "body": {"text": "label_A\nlabel_B", "dry_run": false},
  "expected_status": 403,
  "expected_json": {"detail": "Owner access required"}
}
```

* Use synthetic identifiers starting with an ASCII letter, up to 80 characters,
  with letters, digits, spaces, underscores, hyphens or `#`. Definition labels,
  imports, worker lines and exit observations use `label_` followed by 1–54
  ASCII letters, digits or underscores. Unknown exits are null.
* `definition` accepts `name`, `kind`, optional `label`, `rotating`, `cap_gb`,
  `cap_threshold_pct` (10–100, default 90) and `reset_day` (1–28 or unset).
  Kinds are metadata tags. The last four settings also apply to imports.
  Import `text` has one label per line, skips blanks and comments, and allows
  500 rows and 100,000 characters. Optional `name_prefix` numbers accepted rows.
  `default_kind` allows `socks5` (default) and `http`.
* `state` accepts the fields above plus `period_start`, `capped_at`,
  `last_country` and `last_checked_at`. Dates use YYYY-MM-DD. Omitted `today`
  defaults to 2000-01-01. Seed copies use `worker_id`, `slug`, optional
  `stopped_by_cap`, `removing` and `acknowledged`.
* The worker list is authoritative. Workers may include `line`, `direct`
  (running slugs) and `entries` with `proxy_id`, `slug`, `running` and optional
  `exit`. Service options include `name`, `volumes`, `risk_source` (label),
  `devices_per_ip`, `prohibited`, `unavailable` and `step_up_required`.
  Records may include `refused` or `routed_via`. Allowed needs in order are
  `net_admin`, `net_raw`, `tun_device`, `no_inbound` and `account_risk`.
* Provide one outcome per proxy ID, worker ID and slug. Omit the slug for
  `tested`. Copy flags are `deployed`, `started`, `stopped`, `pending` or
  `removed`. Optional measurements are `exit`, `country` and `ms`.

## Limits and evidence

The crate has no external I/O, proxy setup, credential handling, forwarding,
deployment, background retries or persistent store. Public presence flags
are false. Address-shaped response fields contain synthetic labels, empty
values or null. Scores are null and quality uses the unknown fallback.
Actual definition fields outside the metadata allowlist, nonempty command
options, switching existing copies to WireGuard, and unobserved worker
actions are unsupported (501). Invalid import lines produce per-line errors
without echoing input. Invalid fixture or typed request fields return 422.
There is no approval submission, live catalog evaluation, device linking,
worker diagnostic replay, automatic accounting or full worker parity.
The fixture supplies public requirements, policy flags and measurements.

The reference is server c3c833f, especially the 11 handlers in `app/main.py`,
`app/deps.py`, `app/proxies.py`, `app/proxy_import.py` and the proxy, import
and copy removal tests. The operation list follows `compat/http/routes.jsonl`.
The English subset in `src/en.json` comes from the pinned catalog.
`tests/routes.rs` contains offline Tower scenarios for successes, denials,
validation, state across clones, observation matching and pending removal.
