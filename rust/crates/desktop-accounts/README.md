# Desktop account imports

Use an idle SQLite connection to a private synthetic copy already migrated by
`cashpilot-store-desktop`. Call `upgrade` to apply the optional account changes
from Desktop #553 at `968759f1`. The base migrator rejects the extended schema,
so reopen an upgraded copy directly with rusqlite.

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
