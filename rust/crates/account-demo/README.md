# Local account review example

Each `Demo::new()` creates an isolated server-format SQLite database and upgrades it to v22. It seeds two Repocket streams with the same local account number and three USD closes of 10, 11 and 12. The sample date is fixed at 1 January 2025 UTC, so the example cannot exercise wall-clock expiry. The underlying account workflow tests expiry with an injected clock.

A host serializes calls to `dispatch` on a blocking thread. A read with `None` lists the rows and invalidates outstanding reviews. A preview returns amounts and affected dates and leaves the six raw readings unchanged. A confirmation must refer to the displayed proposal, scope and same set of rows. On cancellation or completion the host receives a fresh list. After a communications failure reload the list before doing anything else.

Each call to `Demo::report()` reopens the sample database read-only. One `cashpilot_dashboard_store::snapshot` supplies the USD balance and the Repocket report used for both accruals and the in-memory CashPilot income CSV. The first close on 30 December sets the baseline. The next two days each earn 1 USD per stream. Preview, cancellation and approval of a future change leave 24 USD held, 4 USD accrued and four income rows. Approving a link for all history yields 12 USD held, 2 USD accrued and two income rows.

The example owns its sample data and assumes a synthetic owner. It does not accept database paths, access the Desktop dashboard database, authenticate users or send network requests. Dropping the demo closes its database before removing its directory. Application hosts must establish identity and authorization outside this example.
