use super::{Account, Figures, Preview, Response, Scope, row, scope_label, text};
use cashpilot_i18n::Catalog;
use leptos::prelude::*;
use std::collections::BTreeMap;

fn amounts(values: &BTreeMap<String, f64>, messages: &Catalog<'_>) -> String {
    if values.is_empty() {
        return text(messages, "app.status.unknown");
    }
    values
        .iter()
        .map(|(unit, n)| format!("{n} {unit}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn comparison(
    caption: String,
    before: &Figures,
    after: &Figures,
    messages: &Catalog<'_>,
) -> impl IntoView + use<> {
    let usd = |f: &Figures| {
        f.accrued_usd
            .map(|value| format!("{value} USD"))
            .unwrap_or_else(|| text(messages, "app.status.unknown"))
    };
    let side = |key: &str, figures: &Figures| {
        let warning = figures.unpriced.then(|| {
            view! {
                <span class="cpa-warning">{text(messages, "accounts.unpriced")}</span>
            }
        });
        view! {
            <tr>
                <th scope="row">{text(messages, key)}</th>
                <td><bdi dir="ltr">{amounts(&figures.balances, messages)}</bdi></td>
                <td><bdi dir="ltr">{amounts(&figures.accrued_native, messages)}</bdi></td>
                <td><bdi dir="ltr">{usd(figures)}</bdi>{warning}</td>
            </tr>
        }
    };
    view! {
        <table>
            <caption>{caption}</caption>
            <thead>
                <tr>
                    <td></td>
                    <th scope="col">{text(messages, "accounts.holdings")}</th>
                    <th scope="col">{text(messages, "accounts.native")}</th>
                    <th scope="col">{text(messages, "accounts.usd")}</th>
                </tr>
            </thead>
            <tbody>
                {side("accounts.before", before)}
                {side("accounts.after", after)}
            </tbody>
        </table>
    }
}

// Neither an unchecked click nor a second event can confirm the proposal.
#[derive(Default)]
struct Consent {
    approved: bool,
    sent: bool,
}

impl Consent {
    fn finish(
        &mut self,
        confirm: bool,
        key: &str,
        selection: &super::Selection,
    ) -> Option<Response> {
        if self.sent || (confirm && !self.approved) {
            return None;
        }
        self.sent = true;
        let key = key.to_owned();
        Some(if confirm {
            Response::Confirm {
                key,
                selection: selection.clone(),
            }
        } else {
            Response::Cancel { key }
        })
    }
}

pub(super) fn review(
    accounts: &[Account],
    preview: &Preview,
    messages: &Catalog<'_>,
    respond: Callback<Response>,
) -> impl IntoView + use<> {
    let selection = &preview.selection;
    let selected = accounts
        .iter()
        .enumerate()
        .filter(|(_, a)| selection.ids.contains(&a.key));
    let platform = selected
        .clone()
        .next()
        .expect("validated selection")
        .1
        .platform
        .clone();
    let rows = selected
        .map(|(index, a)| {
            view! {
                <li class="cpa-row">{row(index + 1, a, messages)}</li>
            }
        })
        .collect_view();
    let action = if selection.ids.len() == 1 {
        "accounts.split"
    } else {
        "accounts.join"
    };
    let effective = match selection.scope {
        Scope::History => "accounts.first",
        Scope::Future => "accounts.effective",
    };
    let days = preview
        .changes
        .iter()
        .map(|c| comparison(c.date.to_string(), &c.before, &c.after, messages))
        .collect_view();
    let unchanged = preview.changes.is_empty().then(|| {
        view! {
            <p>{text(messages, "accounts.unchanged")}</p>
        }
    });
    let consent = RwSignal::new(Consent::default());
    let key = preview.key.clone();
    let selection = selection.clone();
    let finish = move |confirm| {
        let mut response = None;
        consent.update(|c| response = c.finish(confirm, &key, &selection));
        if let Some(response) = response {
            respond.run(response);
        }
    };
    let cancel = finish.clone();
    view! {
        <section>
            <h2>{text(messages, "accounts.review")}" · "<bdi>{platform}</bdi></h2>
            <p>{text(messages, action)}</p>
            <ul>{rows}</ul>
            <p><strong>{scope_label(preview.selection.scope, messages)}</strong></p>
            <p>{text(messages, effective)}" "<bdi dir="ltr">{preview.effective_date.to_string()}</bdi></p>
            {comparison(text(messages, "accounts.total"), &preview.before, &preview.after, messages)}
            <h3>{text(messages, "accounts.days")}" ("{preview.changes.len()}")"</h3>
            {unchanged}
            {days}
            <div class="cpa-approval">
                <label>
                    <input type="checkbox" autocomplete="off"
                        disabled=move || consent.with(|c| c.sent)
                        prop:checked=move || consent.with(|c| c.approved)
                        on:change=move |event| consent.update(|c| c.approved = event_target_checked(&event)) />
                    " "{text(messages, "accounts.consent")}
                </label>
                <div class="cpa-actions">
                    <button type="button" disabled=move || consent.with(|c| c.sent)
                        on:click=move |_| cancel(false)>{text(messages, "app.cancel")}</button>
                    <button type="button" disabled=move || consent.with(|c| c.sent || !c.approved)
                        on:click=move |_| finish(true)>{text(messages, "base.stepup.confirm")}</button>
                </div>
            </div>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Selection;

    #[test]
    fn confirm_requires_current_consent_and_excludes_cancel() {
        let selection = Selection {
            ids: vec!["one".into()],
            scope: Scope::Future,
        };
        let mut consent = Consent::default();
        assert_eq!(consent.finish(true, "p", &selection), None);
        consent.approved = true;
        assert_eq!(
            consent.finish(true, "p", &selection),
            Some(Response::Confirm {
                key: "p".into(),
                selection: selection.clone(),
            })
        );
        assert_eq!(consent.finish(true, "p", &selection), None);
        assert_eq!(consent.finish(false, "p", &selection), None);
    }

    #[test]
    fn cancel_works_with_or_without_consent_and_excludes_confirm() {
        let selection = Selection {
            ids: vec!["a".into(), "b".into()],
            scope: Scope::History,
        };
        for approved in [false, true] {
            let mut consent = Consent {
                approved,
                sent: false,
            };
            assert_eq!(
                consent.finish(false, "p", &selection),
                Some(Response::Cancel { key: "p".into() })
            );
            consent.approved = true;
            assert_eq!(consent.finish(true, "p", &selection), None);
        }
    }
}
