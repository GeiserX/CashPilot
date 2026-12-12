# Desktop account imports

Use `cashpilot_store_desktop::Store::open_with_accounts` to create, upgrade
or reopen a private synthetic Desktop copy with the optional account changes
from Desktop #553 at `968759f1`. The store calls `upgrade_in_transaction`
inside its migration. For an idle SQLite connection already migrated to the
Desktop baseline, `upgrade` still manages its own transaction.

The upgrade appends `earnings.account_id` with an empty default and adds
`earnings_accounts` and `earnings_imports` in one immediate transaction.
It requires journaling and checks existing account table definitions against
the pinned SQL, allowing whitespace differences between tokens. Legacy
readings stay unassigned. The caller supplies all account IDs.

`pending` reads the latest successful insert by ID for each platform, account
and UTC day. It uses the supplied Unix seconds and an inclusive lower date
bound. As in Desktop, there is no upper date filter. An unrepresentable date
window returns an error when there are new rows.

A zero `through` means the pair is caught up. For a positive `through`, call
`confirm` with that same bound after processing the entire batch, including
an empty batch if all new rows were filtered. On failure, skip confirmation
and read again. Later inserts remain eligible, and older acknowledgements
cannot move the checkpoint backwards.
