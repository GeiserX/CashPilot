# CashPilot fleet and activity views

Use `cashpilot_fleet_ui::screen(&data, &messages, activity)` as the page's
`main` landmark and include `cashpilot_fleet_ui::CSS` once. The default feature
is `ssr`. For the desktop WebView disable default features and select `csr`.
The host supplies an authorized snapshot and a `cashpilot_i18n::Catalog`.
Use the web catalog keys on both hosts. [English fallbacks](src/en.json)
come from CashPilot c3c833f4 and cover hosts with a reduced catalog.

[The synthetic example](fixtures/screens.json) combines three public response
bodies. Each view also accepts its part of the example directly.

- With `activity = false`, pass `fleet.summary` from GET `/api/fleet/summary`
  and optionally `fleet.workers` from GET `/api/workers`. A standalone
  summary or directory array also works. Only the summary supplies online
  totals. Offline counts are last known. An unread inventory stays unread.
- With `activity = true`, pass `activity` from GET `/api/activity/summary`.
  The period describes the available windows. Container figures refer to the
  latest window and alerts cover the last day. A trailing plus marks a
  truncated destination count. Null readings, zeroes and missing fields
  remain distinct. Timestamps use UTC.

The API crates return these projections as JSON values and depend on Axum.
The view reads a subset of those values directly so the WebView needs no
server runtime. It displays numeric worker IDs and numbers containers within
each worker in response order. Container numbers can change between snapshots.
It omits names, addresses, raw destinations, helper identities and free-form
diagnostics. The host must enforce access before supplying data, including
owner-only activity and separate directory access. Keep private fields out
of the WebView payload. The view performs no I/O or mutations.

[SSR tests](tests/screens.rs) cover summary scope, stale and unread inventory,
partial data, activity sampling, redaction, locale direction and escaping.
