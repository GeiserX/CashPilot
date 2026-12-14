use cashpilot_account_demo::Demo;
use cashpilot_account_ui::{Preview, Response, Scope, Screen, Selection};
use cashpilot_account_workflow::Error;
use cashpilot_income_export::HEADER;

fn select(screen: &Screen, scope: Scope) -> Selection {
    Selection {
        ids: screen.accounts.iter().map(|row| row.key.clone()).collect(),
        scope,
    }
}

fn preview(demo: &mut Demo, screen: &Screen, scope: Scope) -> Preview {
    let action = Response::Preview(select(screen, scope));
    demo.dispatch(Some(action)).unwrap().preview.unwrap()
}

fn confirm(p: &Preview) -> Response {
    Response::Confirm {
        key: p.key.clone(),
        selection: p.selection.clone(),
    }
}

#[test]
fn committed_totals_and_income_change_only_after_history_approval() {
    const DEC: &str = "2024-12-31,2024-12-30,earned,repocket,USD,1,1,1,USD,1,1,\r\n";
    const JAN: &str = "2025-01-01,2024-12-31,earned,repocket,USD,1,1,1,USD,1,1,\r\n";
    let mut demo = Demo::new().unwrap();
    let rows = demo.dispatch(None).unwrap();
    let initial = demo.report().unwrap();
    assert_eq!((initial.balance_usd, initial.accrued_usd), (24.0, 4.0));
    assert_eq!(
        initial.income_csv,
        format!("{HEADER}\r\n{DEC}{DEC}{JAN}{JAN}")
    );

    let pending = preview(&mut demo, &rows, Scope::History);
    assert_eq!(demo.report().unwrap(), initial);
    let rows = demo
        .dispatch(Some(Response::Cancel { key: pending.key }))
        .unwrap();
    assert_eq!(demo.report().unwrap(), initial);

    let approved = preview(&mut demo, &rows, Scope::History);
    assert_eq!(demo.report().unwrap(), initial);
    demo.dispatch(Some(confirm(&approved))).unwrap();
    let linked = demo.report().unwrap();
    assert_eq!((linked.balance_usd, linked.accrued_usd), (12.0, 2.0));
    assert_eq!(linked.income_csv, format!("{HEADER}\r\n{DEC}{JAN}"));
}

#[test]
fn desktop_roundtrip_keeps_internal_identifiers_private_and_requires_the_reviewed_scope() {
    let mut demo = Demo::new().unwrap();
    let rows = demo.dispatch(None).unwrap();
    assert_eq!(rows.accounts.len(), 2);
    assert!(rows.accounts.iter().all(|r| r.group.is_none()));
    let review = preview(&mut demo, &rows, Scope::History);
    assert_eq!(review.before.balances["USD"], 24.0);
    assert_eq!(review.after.balances["USD"], 12.0);
    assert_eq!(review.before.accrued_usd, Some(4.0));
    assert_eq!(review.after.accrued_usd, Some(2.0));
    assert_eq!(review.changes.len(), 3);
    let wire = serde_json::to_string(&(rows.clone(), review.clone())).unwrap();
    for excluded in [
        "00000000-0000-4000",
        "sample-desktop",
        "canonical_id",
        "account_id",
    ] {
        assert!(!wire.contains(excluded));
    }
    let intent = Response::Confirm {
        key: review.key.clone(),
        selection: select(&rows, Scope::Future),
    };
    assert_eq!(demo.dispatch(Some(intent)), Err(Error::StaleProposal));
    let wire = serde_json::to_vec(&confirm(&review)).unwrap();
    let result = demo
        .dispatch(Some(serde_json::from_slice(&wire).unwrap()))
        .unwrap();
    assert!(result.accounts[0].group.is_some());
    assert_eq!(result.accounts[0].group, result.accounts[1].group);
    assert_eq!(
        demo.dispatch(Some(confirm(&review))),
        Err(Error::StaleProposal)
    );
    let next = preview(&mut demo, &result, Scope::History);
    assert_eq!(next.before, review.after);
}

#[test]
fn reload_cancel_and_an_independent_window_cannot_apply_an_earlier_review() {
    let mut demo = Demo::new().unwrap();
    let mut other = Demo::new().unwrap();
    let rows = demo.dispatch(None).unwrap();
    let pending = preview(&mut demo, &rows, Scope::History);
    let other_rows = other.dispatch(None).unwrap();
    let separate = preview(&mut other, &other_rows, Scope::History);
    assert_ne!(separate.key, pending.key);
    assert_eq!(
        other.dispatch(Some(confirm(&pending))),
        Err(Error::StaleProposal)
    );
    let rows = demo
        .dispatch(Some(Response::Cancel {
            key: pending.key.clone(),
        }))
        .unwrap();
    assert_eq!(
        demo.dispatch(Some(confirm(&pending))),
        Err(Error::StaleProposal)
    );
    let future = preview(&mut demo, &rows, Scope::Future);
    assert_eq!(future.before, future.after);
    assert_eq!(future.before.accrued_usd, Some(4.0));
    assert!(future.changes.is_empty());
    let reloaded = demo.dispatch(None).unwrap();
    assert_eq!(
        demo.dispatch(Some(confirm(&future))),
        Err(Error::StaleProposal)
    );
    assert_eq!(
        demo.dispatch(Some(Response::Preview(select(&rows, Scope::Future)))),
        Err(Error::StaleList)
    );
    let renewed = preview(&mut demo, &reloaded, Scope::Future);
    let committed = demo.report().unwrap();
    assert_eq!((committed.balance_usd, committed.accrued_usd), (24.0, 4.0));
    let accepted = demo.dispatch(Some(confirm(&renewed))).unwrap();
    assert_eq!(demo.report().unwrap(), committed);
    for row in accepted.accounts {
        assert!(row.group.is_none());
        assert_eq!(
            row.pending.unwrap().effective_date.to_string(),
            "2025-01-02"
        );
    }
}

#[test]
fn web_renders_the_same_serialized_proposal_as_desktop() {
    use cashpilot_account_ui::screen;
    use cashpilot_i18n::Catalog;
    use leptos::prelude::*;
    use serde_json::Value;

    let mut demo = Demo::new().unwrap();
    let rows = demo.dispatch(None).unwrap();
    let action = Response::Preview(select(&rows, Scope::History));
    let data = demo.dispatch(Some(action)).unwrap();
    let wire = serde_json::to_vec(&data).unwrap();
    let snapshot = serde_json::from_slice::<Screen>(&wire).unwrap();
    let messages = Catalog::web("en", &Value::Null, &Value::Null);
    let html = Owner::new().with(|| {
        let callback = Callback::new(|_: Response| panic!("a render cannot commit"));
        screen(&snapshot, &messages, callback).to_html()
    });
    for label in ["24 USD", "12 USD", "4 USD", "2 USD", "Before", "After"] {
        assert!(html.contains(label), "{label}");
    }
    assert_eq!(html.matches("<table").count(), 4);
    assert!(!html.contains("sample-"));
    assert!(!html.contains(" checked"));
    let unchanged = demo.dispatch(None).unwrap();
    assert!(unchanged.accounts.iter().all(|r| r.group.is_none()));
}
