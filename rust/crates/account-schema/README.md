# Opt-in server account schema

Call `cashpilot_account_schema::upgrade(&mut connection)` on a private
synthetic copy created by `cashpilot-store-server` v21 (`c3c833f4`). The
caller supplies an idle SQLite connection with journaling enabled. The
existing server migrator stays at v21 and cannot reopen v22 for migration.

The target is CashPilot #1326 at `254ec12`, from `app/database.py` and
`app/earning_accounts.py`. The upgrade appends `earnings.account_id` with
the legacy default `''`. Fresh Python databases place it after `source`.
The daily unique key becomes `(platform, source, account_id, date)`.
Each distinct triple gets a random registry ID. Equal local IDs on different
sources remain separate. The five candidate triggers register new readings
and retire server streams on collector configuration changes. Only the
owner can supply mappings. This upgrade writes no rules or raw readings.

The schema, registry backfill and version stamp commit in one immediate
transaction. Compatible partial upgrades and v22 replays retain existing
IDs and rules. Conflicting daily rows fail the upgrade instead of being
deduplicated. Existing account tables and triggers must match the pinned
DDL after whitespace normalization. Other versions are rejected. The
crate performs no general server migration, credential conversion or
application startup.
