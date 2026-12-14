# cashpilot-payout-registry-api

In-process Axum router for synthetic data. Call `routes()` and inject
`Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` as
request extensions. Only the exact role `owner` passes. Missing callers get
401. Other roles get 403 with separate reader and fleet messages. Pure
`registry(&fixture)`, `balances(&fixture, entries)` and
`receipts(&fixture, entries)` work independently of HTTP. Pass the registry's
entries array as a slice to the latter two.

| Operation | Behavior |
| --- | --- |
| GET `/api/payout-registry` | Joins catalog, placements, public destination labels and confirmations. Lists deployed or recorded services first, then other services, each group by case-insensitive name. Returns entries and six summary counts. |
| GET `/api/payout-balances` | Returns balances by slug for single external and minted destinations. Counts public checks and invalid or unreachable results separately. Monero stays private and unsupported. |
| GET `/api/payout-receipts` | Returns receipts by slug and conservative overdue findings. Unsupported chains have explicit reasons. Kaspa needs a positive balance to establish arrival. |
| POST `/api/payout-registry/{slug}/backup-confirm` | Accepts a JSON object with integer `worker_id`. Checks critical state before ID type, then requires a reporting non-Android box. Stores the last nonempty fingerprint, manual method and fixture time. |
| DELETE `/api/payout-registry/{slug}/backup-confirm` | Uses the last `worker_id` query value. Clearing an absent record or removed service succeeds. Both writes return `{"ok":true}`. |

## Synthetic input

All fields are optional. Missing collections are empty. Use unique slugs,
worker IDs and observation pairs. One small example follows.

```json
{
  "now": "2026-01-08 00:00:00",
  "services": [{
    "slug": "node",
    "payout": {"model": "external", "chain": "bitcoin", "address_env": "DEST"},
    "docker": {"critical_volumes": [{"target": "/example"}]}
  }],
  "deployments": [{"slug": "node", "address": "fleet-label"}],
  "workers": [{
    "id": 1, "name": "box", "status": "online",
    "containers": [{"slug": "node", "status": "running", "state_id": "revision-a"}],
    "records": {"node": "test-label"}
  }],
  "observations": [{
    "chain": "bitcoin", "address": "test-label",
    "balance": {"amount": "0.123456789012345678", "pending": "-0.00000001"},
    "receipt": {"arrived": false, "source": "initial"}
  }]
}
```

- `services` also supports name, category, payout notes, critical volume
  `holds`, and `payout.address_source`. Deployment status `external` marks
  tracked-only rows. Explicit `workers: null` means inventory failed and falls
  back to deployment records. Supply decoded worker `system_info` with
  `device_type` or `os` for Android, `apps` with slug and running for phones,
  and `system_info.proxied` with routed, slug and status for routed copies.
- Use invented labels only. Worker `records[slug]` is a pre-extracted public
  value. A null value means a readable, empty record. Omit the key for an
  unavailable record. `payout.recorded_address: true` selects a previously
  recorded public label without an environment field. For manual and minted
  reads use `payout.address_read: {}` or `payout.address_file: {}` respectively
  and worker `reads` rows with slug, address and optional error. Collector
  labels use `config["<slug>_address"]`. Explicit `config: null` means unreadable.
- `confirmations` rows carry slug, worker_id, state_id, method and confirmed_at.
  Confirmations expire after 183 days. A newly available fingerprint requires
  rechecking and a changed one invalidates the confirmation even if expired.
  Each router overlays writes and deletions on request seeds by slug and
  worker ID across all owners and clones. Create a new router to reset it.
- Match observations by chain and exact displayed address. Use decimal
  strings for amount and pending. Optional balance state is known, invalid,
  unsupported or unreachable. Receipt inputs use boolean arrived or state
  invalid, unsupported, no_key or unreachable. Failures may carry synthetic
  reason and detail. Missing observations stay unknown. Ethereum and Polygon
  default to no_key for missing receipts.
- Findings need `cashout` with method auto, min_fixed true, positive numeric
  min_amount and currency, and no `collector.per_node_earnings`. Supply
  `history[slug]` rows with ISO date, numeric daily_low and balance, currency,
  normalized payout_address and optional source (defaults to server). Only
  the newest continuous run within 90 days counts. It must end today or
  yesterday, span at least seven days, stay strictly above the minimum,
  grow and never drop. A second explicit negative `fresh_receipt` on the
  observation is required. An optional `fresh_history[slug]` differing from
  the first array suppresses the warning. Successful fresh answers replace
  the original receipt even if a warning disappears.

## Evidence and limits

Pinned server `c3c833f`, `compat/http/routes.jsonl`, `app/main.py`,
`deps.py`, English translations, `placement.py`, `database.py`, `onchain.py`
and `payout_{registry,receipts,findings,reconcile}.py` define the behavior.
Tower cases in `tests/routes.rs` follow `test_payouts_per_server.py`,
`test_backup_confirmations.py`, `test_beads_batch_74.py`,
`test_minted_wallet_address_read.py`, `test_payout_receipts.py` and
`test_payout_findings.py`.

- No listener, production mount, authentication infrastructure, real data,
  storage, worker access, wallet access, secrets, export or network calls.
  The fixture represents decoded records and final external observations.
  Address validation, provider parsing, caching, retries, concurrent changes
  and database failures are outside this harness. The host supplies labels
  and any simulated failures. Use one isolated router per scenario.
- English details only. Axum handles path decoding, HEAD and method errors.
  No redirects or application middleware. POST reads at most 2 MiB regardless
  of content type. IDs use signed 64-bit integers. DELETE accepts ordinary
  signed decimal text with surrounding whitespace. Python permits additional
  integer spellings. Malformed fixtures and unusual catalog types can differ.
- Times use the first 19 characters as UTC to whole seconds, with a space or T
  separator. Missing or invalid `now` defaults to the Unix epoch. History
  comparisons use finite JSON numbers with magnitude below 2^53 as SQLite
  REAL approximations. Decimal formatting of thresholds, exponent notation
  and extreme precision can differ from Python. Balance strings retain
  supplied digits after finite-number validation. Object key order may differ.
- Only static formatting was checked locally. Compilation and execution of
  the Tower tests remain for the integration environment.
