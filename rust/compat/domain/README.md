# Offline schedule and notification comparison

Run `cargo test -p cashpilot-domain-replay` from `rust/`. The fixtures record
the 19 jobs in `app/main.py` and 18 scenarios from `app/notify_prefs.py` at
93dda27bb. Scenarios with identical outcomes share one entry in `expected.json`.

The test checks job order, intervals, first offsets, grace periods, coalescing
and overlap. The policy cases cover invalid settings, group membership, badges,
quiet hours, clock requirements and push decisions across 21 kinds.
