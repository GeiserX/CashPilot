# cashpilot-desktop-core

`Core::start()` creates one private, disposable SQLite store using the
[Desktop demo fixture](../demo/README.md). Each `refresh(&mut self)` reads
the same holdings and 30-day calendar as `cashpilot_demo::desktop_dashboard()`.
The fixture uses a fixed clock and inserts its three readings only at startup.

The core is `Send`. Run its blocking calls serially on a worker thread.
The caller controls refresh timing and shutdown. `shutdown(self)` closes
SQLite and removes the directory, returning an error if either step fails.
Failed initialization and dropping the core also trigger cleanup.
