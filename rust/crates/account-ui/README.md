# cashpilot-account-ui

Render an owner’s synthetic account list or a review supplied by the host.
Include `cashpilot_account_ui::CSS` once. The view creates a single `main`
landmark. Enable one Leptos mode. The default is `ssr`. Disable defaults
for `csr` in a WebView or `hydrate` after SSR. Static HTML displays the
snapshot. Interaction requires CSR or hydration. No form submits data.
Native hosts use `default-features = false` without a rendering mode.
They share the screen and event types without linking Leptos.

## API

```rust
pub const CSS: &str;
pub fn screen(
    data: &Screen,
    messages: &cashpilot_i18n::Catalog<'_>,
    respond: leptos::prelude::Callback<Response>,
) -> impl leptos::prelude::IntoView + use<>;
pub fn review(
    data: &ReviewResult,
    messages: &cashpilot_i18n::Catalog<'_>,
    respond: leptos::prelude::Callback<Response>,
) -> impl leptos::prelude::IntoView + use<>;
```

All [public data types](src/model.rs) implement Serde and are exported at
the crate root. [The example](fixtures/screen.json) decodes as a `Screen`.
Use the same account order and locale during SSR and hydration.

For the synthetic Repocket example, pass `ReviewResult { screen, report }`
to `review`. Supply a fresh `CommittedReport` from saved history with each
screen, including during a preview. Its `balance_usd` and `accrued_usd`
use the locale’s decimal separator. The native disclosure shows `income_csv`
as escaped text even without JavaScript. The host must supply sanitized
sample rows. Nonfinite amounts or a CSV over 16 KiB hide the report and
disable all actions. The regular `screen` needs no report.

```rust
use cashpilot_account_ui::{Response, Screen, screen};
use cashpilot_i18n::Catalog;
use leptos::prelude::*;
use serde_json::Value;

let mut data: Screen = serde_json::from_str(include_str!("fixtures/screen.json")).unwrap();
let review = data.preview.take().unwrap();
let messages = Catalog::web("en", &Value::Null, &Value::Null);
Owner::new().with(|| {
    let respond = Callback::new(|_: Response| {});
    let picker = screen(&data, &messages, respond).to_html();
    data.preview = Some(review);
    let preview = screen(&data, &messages, respond).to_html();
    (picker, preview)
});
```

### Host interaction

Create the callback under a Leptos owner. Each screen emits at most one
response. Replace it with a fresh screen on success, cancellation or failure.
Discard late responses tied to an older snapshot.

1. Supply `Screen { accounts, preview: None }`. Each platform has independent
   checkboxes and a scope selector. `Response::Preview(Selection { ids, scope })`
   carries 1–256 distinct opaque row keys in sorted order. One row can
   separate it from its group. Multiple rows form a new group. The default
   `Scope::Future` replaces scheduled rules from tomorrow UTC. `Scope::History`
   replaces all rules for those rows, covering past and future backfills.
2. Resolve keys against the current listing. Provide the **same** accounts
   and a `Some(Preview)` for that selection. Keep a fresh correlation key for
   this proposal. The review fixes the rows, scope and figures. Its effective
   date is the first retained day for history or tomorrow UTC for future.
   It displays current platform totals followed by every changed UTC day.
3. `Response::Cancel { key }` means discard the proposal. It works before
   and after checking consent. Only checked consent followed by Confirm emits
   `Response::Confirm { key, selection }`. The host must match both fields
   against its current proposal and enforce owner, revision, single use,
   expiry and UTC day checks. A serialized intent cannot prove authorization.

### Data boundaries and limits

- The UI has no I/O, authentication, database, ledger or native host dependency.
  Compute the review outside the view. Keep raw registry keys, source labels,
  worker and account IDs, provider credentials, group IDs and approval tokens
  out of the entire payload. Use snapshot-local aliases for `Account.key` and
  `Preview.key`. They are callback data only. The page numbers rows by input
  position and uses `Source::Server` or `Source::Worker` plus host-assigned
  group numbers. `legacy` defaults to false.
- Supply public service slugs and currency codes only. These allow ASCII
  letters, digits, dot, underscore and hyphen, up to 64 and 16 bytes
  respectively. The host must verify their meaning. Every date is a
  `chrono::NaiveDate` serialized as an ISO calendar day. Scopes, sources
  and externally tagged response variants use lowercase names.
- Copy the ledger's native maps, optional USD accrual and unpriced flag
  separately for each side. The UI renders finite `f64` values with Rust's
  round-trip display precision, without conversion, rounding to cents or
  combining units. Empty maps and null USD show Unknown. Zero remains zero.
  Unpriced readings warn even when a priced subtotal exists. Daily balances
  are observed closes. They do not imply a balance on unobserved days.
- Unknown fields fail deserialization. Inconsistent snapshots such as
  duplicate keys, mixed selections, unordered changes or a future proposal
  changing retained figures show an alert and no actions. The host remains
  responsible for verifying figures, timing and snapshot freshness.
- The view uses `Catalog` language and direction. It reuses web labels for
  service, balance, server, box, unknown, cancel and confirm. The report
  also accepts `app.progress.earned_total` and `payouts.income.format_cashpilot`.
  The pinned catalog lacks grouping-specific copy. Hosts can supply `accounts.*`
  messages in their catalogs. [English fallbacks](src/en.json) cover those
  keys and any omitted shared labels. Text is escaped by Leptos.

[SSR cases](tests/screens.rs) cover both phases, committed figures, CSV escaping,
redaction, exact amounts, unpriced days, invalid selections and locale fallback.
Unit cases exercise the selection cap and single-use consent and cancellation.
