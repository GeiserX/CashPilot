# Synthetic daily rewards and reminders

`cashpilot_claims_api::routes()` returns a standalone Axum router. Create one
per synthetic household. Clones share the in-memory log, consent, cached
statuses and reminders. Every request takes trusted extensions
`Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)`.
The router validates query parameters and request bodies before checking the
caller. Valid requests without a caller get 401. The fleet role is refused.
Readers can only read. Writers can act on ordinary reminders, open a page and
mark a reward.
Owners can also act on expiry reminders and simulate provider operations.

| Method | Path | Behavior |
|---|---|---|
| GET | `/api/obligations` | Local date, ordered items and muted reminders |
| POST | `/api/obligations/{slug}/{rule}` | `action` is done, snooze, mute or unmute. Optional `occurrence` and snooze `days` of 1 or 7 |
| GET | `/api/claims` | UTC windows, last marks, offer and pause details in catalog order |
| GET | `/api/claims/{slug}/log` | Newest first. Default limit 50, clamped to 1–500 |
| POST | `/api/claims/{slug}/claim` | Record an opening or use a synthetic claim outcome |
| POST | `/api/claims/{slug}/mark` | `result` is claimed or skipped |
| POST | `/api/claims/{slug}/check` | Use a synthetic status observation or cached read |
| PUT | `/api/claims/{slug}/auto` | Strict boolean `enabled` records consent |
| POST | `/api/claims/{slug}/resume` | Clear pause and counters, retain any provider hold |

## Fixture

[scenario.json](tests/scenario.json) contains a complete example. Supply a
fresh snapshot for each request, with only synthetic inputs.

- `now` is an RFC 3339 timestamp. Optional `local_now` gives the owner's
  offset at that instant. Otherwise use the offset in `now`.
- `services` contains prevalidated, localized catalog objects with `slug`,
  optional `daily_reward`, `obligations` and `cashout`. `in_use` lists slugs
  or defaults to the keys of `facts`.
- `facts[slug]` accepts `balance`, `currency`, `balance_usd`, `minimum`,
  `collected`, `readings` as oldest-first daily [date, balance] pairs,
  `payouts` as dates and `credentials` as synthetic expiry metadata only
  (field label, status, due date, occurrence label, rejected flag).
  Supply converted amounts when currencies differ. USD balances and
  same-unit catalog minima can be derived.
- `observations[slug]` has an `adapter` boolean, optional numeric `account`
  generation and optional `status` and `claim` objects. Each object takes
  `result`, optional amount, currency, detail and retry_after seconds.
  Status also accepts a synthetic award status and amount. An absent outcome
  gives 409 when needed. `busy` simulates contention. `unavailable` fails
  evaluation with 503. Never provide account data or credential values.
- Only the first accepted snapshot seeds `seed.claim_state[slug]`,
  `seed.claim_log` (oldest first) and `seed.obligation_state[slug][rule]`.
  Use the pinned row fields with numeric `account` and `status_account`
  generations in place of identity data. Store dates as YYYY-MM-DD and
  timestamps as UTC ISO strings. State rows must be objects.
- The response extension `Intents` carries attempted status or claim
  operations and audit events for inspection. No background jobs, browser,
  network, real provider, credential handling or durable storage run here.

## Evidence and limits

Reference CashPilot c3c833f, the two routers and engines under `app/`,
`main._evaluate_obligations`, claim and reminder rows in `database.py`,
award parsing in `collectors/mysterium_claim.py`, and the corresponding
`test_claims.py` and `test_obligations.py`. Public modules `schedule`,
`calendar`, `rewards` and `reminders` require no HTTP context. The scheduler
supplies retry bounds, payouts supplies minima and i18n formats English text.

The Tower suite checks all nine operations. For an optional full JSON
comparison, run `python3 tests/oracle.py /path/to/pinned/server` in this
crate on a test host and save stdout to a temporary file. Set
`CASHPILOT_CLAIMS_ORACLE` to its path when running the Rust tests.
The Python script loads the pinned pure engines and selected handler bodies
with in-memory substitutes for dependencies. Role enforcement and validation
are tested separately in Rust. The default trace checks statuses and selected
fields. Common JSON syntax errors use Python decoder messages and character
offsets. The mapping depends on serde_json diagnostic wording and does not
cover every malformed token or encoding. No live concurrency timing, locale
negotiation, scheduled execution or pushes are covered.
