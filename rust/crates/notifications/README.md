# CashPilot notifications

This library turns an alert and a settings snapshot into a delivery plan.
It has no environment, clock, storage, network or messaging side effects.

## Integration

1. Use `Preferences::load` for stored JSON under `CONFIG_KEY`. A missing or
   unreadable value restores defaults. For an owner save, use
   `Preferences::normalize`, reject validation errors, then persist the
   serialized result before replacing the active snapshot. The router owns
   authorization and auditing. `Preferences::view` accepts a translator and
   returns the settings response with channel names only.
2. Build `DeviceMasks::from_catalog` with every service's JSON document.
   Use `None` for shared alerts or a slug for service-specific logs. For
   deployed IDs known to the caller, apply `mask_device_ids` before creating
   the alert. Use `redact` before storing text that other roles can read.
3. Supply `Channels` directly or via `Channels::from_lookup`. Provide the
   owner's Monday-first local time when `needs_clock` is true. Pass `None`
   for automatic urgency or an explicit override for cases such as a
   collector login refusal. A missing clock bypasses quiet hours.
4. Call `Preferences::plan`. Try each payload independently and count accepted
   deliveries. The adapter supplies destinations and the Telegram chat ID.
   Use plain text for Telegram, UTF-8 bytes for ntfy and a JSON serializer
   for webhook and Telegram values. Webhook kind and subject must already be
   public metadata.
5. Use the count with `row_action` and `release_worker_floor`. Release only
   the row owned by the attempt. Call `should_retry` with the result of that
   release. The caller manages acknowledgements, retry scheduling, cooldown
   state and metrics. Badge exclusions affect only the count, never the list.

## Behavioral references

The source revision is CashPilot `c3c833f4`. The library follows
`app/notify.py`, `app/notify_prefs.py`, the view in
`app/routers/notifications.py`, `app/main.py::_push_alert` and the device
mask rules in `app/catalog.py`.

| Synthetic Rust cases | Original server tests | Coverage |
| --- | --- | --- |
| `tests/preferences.rs` | `tests/test_notify_prefs.py` | Six groups, 19 kinds, defaults, normalization, persistence round trip, quiet periods, urgency, badge exclusions and response fields |
| `tests/delivery.rs` | `tests/test_notify.py`, `tests/test_device_id_masking.py` | Channel presence and order, redaction, catalog and known ID masks, truncation and payload shape |
| `tests/delivery.rs` | `tests/test_notify_prefs.py`, `tests/test_alert_pipeline_truth.py`, `tests/test_worker_offline_alerts.py`, `tests/test_account_disabled.py`, `tests/test_claims.py` | Suppression, deferred reminders, retry after partial or total failure, pending evidence and worker cooldown release |

Tests use an explicit kind list from this revision and synthetic service
documents. They do not scan a live server or exercise HTTP, database writes,
real delivery, authentication, translation catalogs or scheduling.

Times require exactly five ASCII characters in HH:MM form. The ntfy title
replaces control characters with spaces. Rejected header values support
escaped quotes. Rust regex syntax differs from Python's. Unsupported ID
patterns fall back to masking long tokens. Catalog shapes should be checked
when adding new services.
