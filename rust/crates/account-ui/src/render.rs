mod review;

use super::{
    Account, CommittedReport, Figures, Preview, Response, ReviewResult, Scope, Screen, Selection,
    Source, model,
};
use cashpilot_i18n::{Catalog, decimal, direction};
use leptos::prelude::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

pub const CSS: &str = include_str!("account.css");

// The local sample covers just three days. Never truncate an income row.
const MAX_CSV_BYTES: usize = 16 * 1024;

static EN: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("en.json")).expect("account messages"));

fn text(messages: &Catalog<'_>, key: &str) -> String {
    messages
        .lookup(key)
        .or_else(|| EN[key].as_str())
        .unwrap_or(key)
        .to_owned()
}

fn scope_label(scope: Scope, messages: &Catalog<'_>) -> String {
    text(
        messages,
        match scope {
            Scope::Future => "accounts.future",
            Scope::History => "accounts.history",
        },
    )
}

fn row(number: usize, account: &Account, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let source = match account.source {
        Source::Server => "dashboard.usage.server",
        Source::Worker => "fleet.col.box",
    };
    let dates = format!("{} – {}", account.first_date, account.last_date);
    let amount = format!("{} {}", account.balance, account.currency);
    let group = account
        .group
        .map(|n| format!("{} {n}", text(messages, "accounts.group")));
    let pending = account.pending.map(|p| {
        format!(
            "{} {} · {}",
            text(messages, "accounts.pending"),
            p.group,
            p.effective_date
        )
    });
    let legacy = account.legacy.then(|| text(messages, "accounts.legacy"));
    let retired = account.retired.then(|| text(messages, "accounts.retired"));
    view! {
        <span class="cpa-facts">
            <strong>{text(messages, "accounts.row")}" "{number}</strong>
            <span>{text(messages, source)}</span>
            <bdi dir="ltr">{dates}</bdi>
            <span>{text(messages, "app.col.balance")}" "<bdi dir="ltr">{amount}</bdi></span>
            {group.map(|label| view! { <span>{label}</span> })}
            {pending.map(|label| view! { <span>{label}</span> })}
            {legacy.map(|label| view! { <span>{label}</span> })}
            {retired.map(|label| view! { <span>{label}</span> })}
        </span>
    }
}

#[derive(Default)]
struct Draft {
    keys: BTreeSet<String>,
    scope: Scope,
}

impl Draft {
    fn check(&mut self, key: &str, checked: bool) {
        if !checked {
            self.keys.remove(key);
        } else if self.keys.len() < model::LIMIT {
            self.keys.insert(key.to_owned());
        }
    }

    fn selection(&self) -> Option<Selection> {
        (!self.keys.is_empty()).then(|| Selection {
            ids: self.keys.iter().cloned().collect(),
            scope: self.scope,
        })
    }
}

fn platform(
    name: &str,
    rows: Vec<(usize, &Account)>,
    messages: &Catalog<'_>,
    sent: RwSignal<bool>,
    respond: Callback<Response>,
) -> impl IntoView + use<> {
    let draft = RwSignal::new(Draft::default());
    let choices = rows.into_iter().map(|(number, account)| {
        let key = account.key.clone();
        let checked = move || draft.with(|d| d.keys.contains(&key));
        let selected = checked.clone();
        let key = account.key.clone();
        view! {
            <label class="cpa-row">
                <input type="checkbox" autocomplete="off"
                    disabled=move || draft.with(|d| d.keys.len() == model::LIMIT) && !selected()
                    prop:checked=checked
                    on:change=move |event| draft.update(|d| d.check(&key, event_target_checked(&event))) />
                {row(number, account, messages)}
            </label>
        }
    }).collect_view();
    let submit = move |_| {
        if !sent.get_untracked()
            && let Some(selection) = draft.with_untracked(Draft::selection)
        {
            sent.set(true);
            respond.run(Response::Preview(selection));
        }
    };
    view! {
        <fieldset disabled=move || sent.get()>
            <legend>{text(messages, "app.col.service")}" "<bdi>{name.to_owned()}</bdi></legend>
            {choices}
            <div class="cpa-actions">
                <label>
                    {text(messages, "accounts.scope")}" "
                    <select autocomplete="off" prop:value=move || draft.with(|d| match d.scope {
                        Scope::Future => "future", Scope::History => "history",
                    }) on:change=move |event| draft.update(|d| {
                        d.scope = if event_target_value(&event) == "history" { Scope::History } else { Scope::Future };
                    })>
                        <option value="future" selected>{scope_label(Scope::Future, messages)}</option>
                        <option value="history">{scope_label(Scope::History, messages)}</option>
                    </select>
                </label>
                <button type="button" disabled=move || draft.with(|d| d.keys.is_empty())
                    on:click=submit>{text(messages, "accounts.preview")}</button>
            </div>
        </fieldset>
    }
}

fn committed(
    report: &CommittedReport,
    pending: bool,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let usd = |value: f64| {
        let digits = value
            .to_string()
            .split_once('.')
            .map_or(0, |(_, fraction)| fraction.len());
        format!("{} USD", decimal(messages.locale(), value, digits))
    };
    view! {
        <section class="cpa-committed" aria-labelledby="cpa-committed-title">
            <h2 id="cpa-committed-title">
                {text(messages, "accounts.committed")}" · "<bdi>"Repocket"</bdi>
            </h2>
            {pending.then(|| view! { <p>{text(messages, "accounts.preview_pending")}</p> })}
            <dl>
                <div>
                    <dt>{text(messages, "app.col.balance")}</dt>
                    <dd><bdi dir="ltr">{usd(report.balance_usd)}</bdi></dd>
                </div>
                <div>
                    <dt>{text(messages, "app.progress.earned_total")}</dt>
                    <dd><bdi dir="ltr">{usd(report.accrued_usd)}</bdi></dd>
                </div>
            </dl>
            <details>
                <summary>{text(messages, "payouts.income.format_cashpilot")}</summary>
                <pre dir="ltr">{report.income_csv.clone()}</pre>
            </details>
        </section>
    }
}

/// Show the committed Repocket sample alongside the same picker or preview as `screen`.
pub fn review_result(
    data: &ReviewResult,
    messages: &Catalog<'_>,
    respond: Callback<Response>,
) -> impl IntoView + use<> {
    page(&data.screen, Some(&data.report), messages, respond)
}

/// Render one screen per snapshot under a Leptos owner. Replace the screen
/// after a response, including when the host rejects a proposal.
pub fn screen(
    data: &Screen,
    messages: &Catalog<'_>,
    respond: Callback<Response>,
) -> impl IntoView + use<> {
    page(data, None, messages, respond)
}

fn page(
    data: &Screen,
    report: Option<&CommittedReport>,
    messages: &Catalog<'_>,
    respond: Callback<Response>,
) -> impl IntoView + use<> {
    let lang = messages.locale();
    let valid = data.valid()
        && report.is_none_or(|r| {
            r.balance_usd.is_finite()
                && r.accrued_usd.is_finite()
                && r.income_csv.len() <= MAX_CSV_BYTES
        });
    let summary = report
        .filter(|_| valid)
        .map(|r| committed(r, data.preview.is_some(), messages));
    let body = if !valid {
        view! { <p role="alert">{text(messages, "accounts.invalid")}</p> }.into_any()
    } else if let Some(preview) = &data.preview {
        review::review(&data.accounts, preview, messages, respond).into_any()
    } else if data.accounts.is_empty() {
        view! { <p>{text(messages, "accounts.empty")}</p> }.into_any()
    } else {
        let sent = RwSignal::new(false);
        let mut platforms: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (index, account) in data.accounts.iter().enumerate() {
            platforms
                .entry(account.platform.as_str())
                .or_default()
                .push((index + 1, account));
        }
        let groups = platforms
            .into_iter()
            .map(|(name, rows)| platform(name, rows, messages, sent, respond))
            .collect_view();
        view! {
            <p>{text(messages, "accounts.choose")}</p>
            {groups}
        }
        .into_any()
    };
    view! {
        <main class="cp-accounts" lang=lang dir=direction(lang)>
            <h1>{text(messages, "accounts.title")}</h1>
            {summary}
            {body}
        </main>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_defaults_to_future_and_caps_distinct_keys() {
        let mut draft = Draft::default();
        assert_eq!(draft.selection(), None);
        draft.check("a", true);
        draft.check("a", true);
        assert_eq!(
            draft.selection(),
            Some(Selection {
                ids: vec!["a".into()],
                scope: Scope::Future
            })
        );
        draft.scope = Scope::History;
        for i in 0..256 {
            draft.check(&i.to_string(), true);
        }
        assert_eq!(draft.keys.len(), 256);
        assert!(!draft.keys.contains("255"));
        draft.check("a", false);
        draft.check("255", true);
        assert!(draft.keys.contains("255"));
        assert_eq!(draft.selection().unwrap().scope, Scope::History);
    }
}
