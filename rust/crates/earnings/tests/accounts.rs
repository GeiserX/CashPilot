//! Synthetic cases from CashPilot #1326, the review flow in #1323 and
//! CashPilot-Desktop #553. No collector, storage or clock is required.
use cashpilot_earnings::{Day, Error, Ledger, Reading, Scope, Selection, Stream};

const A: &str = "0faeca01-0000-4000-8000-000000000001";
const B: &str = "0faeca01-0000-4000-8000-000000000002";
const NOW: i64 = 3 * 86400;
const OWNER: u64 = 7;

fn stream(source: &str, id: Option<&str>) -> Stream {
    Stream::new("grass", source, id).unwrap()
}

fn usd(day: Day, balance: f64) -> Reading {
    Reading {
        day,
        balance,
        currency: "USD".into(),
        earned: None,
        fx_rate_usd: None,
    }
}

fn counter(day: Day, value: f64) -> Reading {
    Reading {
        earned: Some(value),
        ..usd(day, value)
    }
}

fn selection(streams: &[Stream], scope: Scope) -> Selection {
    Selection {
        streams: streams.to_vec(),
        scope,
    }
}

fn apply(ledger: &mut Ledger, streams: &[Stream], scope: Scope) {
    let selected = selection(streams, scope);
    let preview = ledger.preview(OWNER, NOW, &selected).unwrap();
    ledger
        .confirm(&preview, OWNER, NOW, &selected, true)
        .unwrap();
}

fn mirrored(streams: &[Stream]) -> Ledger {
    let mut ledger = Ledger::default();
    for s in streams {
        for _ in 0..2 {
            for day in 1..=3 {
                ledger.upsert(s, usd(day, 9.0 + day as f64)).unwrap();
            }
        }
    }
    ledger
}

fn pair() -> [Stream; 2] {
    [stream("server", Some(A)), stream("desktop", Some(B))]
}

#[test]
fn two_installations_stay_distinct_until_owner_confirms_history() {
    let streams = pair();
    let mut ledger = mirrored(&streams);
    let read_raw = |ledger: &Ledger| {
        streams
            .iter()
            .flat_map(|s| ledger.raw(s).cloned())
            .collect::<Vec<_>>()
    };
    let raw = read_raw(&ledger);
    assert_eq!(raw.len(), 6);
    let before = ledger.report("grass", 3);
    assert_eq!(before.latest(None), Some(24.0));
    assert_eq!(before.largest["USD"], 12.0);
    assert_eq!(before.total.accrued_usd, Some(4.0));
    let mut selected = selection(&streams, Scope::History);
    let preview = ledger.preview(OWNER, NOW, &selected).unwrap();
    let review = preview.review();
    assert_eq!(before, ledger.report("grass", 3));
    assert_eq!(review.before, before.total);
    assert_eq!(review.after.balances["USD"], 12.0);
    assert_eq!(review.after.accrued_usd, Some(2.0));
    assert_eq!(review.effective_day, 1);
    assert_eq!(review.changes.len(), 3);
    for (i, change) in review.changes.iter().enumerate() {
        assert_eq!(change.day, i as Day + 1);
        assert_eq!(change.before.balances["USD"], 20.0 + 2.0 * i as f64);
        assert_eq!(change.after.balances["USD"], 10.0 + i as f64);
    }
    selected.streams.reverse();
    ledger
        .confirm(&preview, OWNER, NOW, &selected, true)
        .unwrap();
    let after = ledger.report("grass", 3);
    assert_eq!(after.total, review.after);
    assert_eq!(after.steps.iter().map(|s| s.amount).sum::<f64>(), 2.0);
    assert_eq!(raw, read_raw(&ledger));
    assert_eq!(
        ledger.confirm(&preview, OWNER, NOW, &selected, true),
        Err(Error::StalePreview)
    );
    apply(&mut ledger, &streams[..1], Scope::History);
    assert_eq!(ledger.report("grass", 3), before);
    assert_eq!(raw, read_raw(&ledger));
}

#[test]
fn uuid_is_local_to_source_and_provider_and_updates_are_local_to_a_day() {
    for invalid in [
        "",
        "label",
        &A.to_uppercase(),
        &A.replace("-4000-", "-1000-"),
        &A.replace("-8000-", "-6000-"),
    ] {
        assert_eq!(
            Stream::new("grass", "worker", Some(invalid)),
            Err(Error::InvalidStream)
        );
    }
    let mut ledger = Ledger::default();
    let rows = [
        stream("a", Some(A)),
        stream("a", Some(B)),
        stream("b", Some(A)),
    ];
    for _ in 0..2 {
        for s in &rows {
            ledger.upsert(s, usd(1, 10.0)).unwrap();
        }
    }
    ledger.upsert(&rows[0], usd(1, 11.0)).unwrap();
    assert_eq!(ledger.report("grass", 1).latest(None), Some(31.0));
    let other = Stream::new("pool", "a", Some(A)).unwrap();
    ledger.upsert(&other, usd(1, 5.0)).unwrap();
    for invalid in [
        vec![],
        vec![rows[0].clone(); 2],
        vec![rows[0].clone(), other],
        vec![stream("missing", None)],
    ] {
        assert!(matches!(
            ledger.preview(OWNER, NOW, &selection(&invalid, Scope::History)),
            Err(Error::InvalidSelection)
        ));
    }
    assert!(rows.iter().all(|s| ledger.group(s, 3).is_none()));
}

#[test]
fn approval_binds_owner_scope_selection_clock_and_all_provider_data() {
    let streams = pair();
    let mut ledger = mirrored(&streams);
    let history = selection(&streams, Scope::History);
    let preview = ledger.preview(OWNER, NOW, &history).unwrap();
    for (owner, now, request) in [
        (OWNER + 1, NOW, history.clone()),
        (OWNER, NOW, selection(&streams[..1], Scope::History)),
        (OWNER, NOW, selection(&streams, Scope::Future)),
        (OWNER, NOW + 901, history.clone()),
        (OWNER, NOW - 1, history.clone()),
    ] {
        assert_eq!(
            ledger.confirm(&preview, owner, now, &request, true),
            Err(Error::StalePreview)
        );
    }
    assert_eq!(
        ledger.confirm(&preview, OWNER, NOW, &history, false),
        Err(Error::NotApproved)
    );
    let midnight = ledger.preview(OWNER, NOW + 86399, &history).unwrap();
    assert_eq!(
        ledger.confirm(&midnight, OWNER, NOW + 86400, &history, true),
        Err(Error::StalePreview)
    );
    assert_eq!(
        mirrored(&streams).confirm(&preview, OWNER, NOW, &history, true),
        Err(Error::StalePreview)
    );
    ledger.upsert(&stream("third", None), usd(1, 9.0)).unwrap();
    assert_eq!(
        ledger.confirm(&preview, OWNER, NOW, &history, true),
        Err(Error::StalePreview)
    );
    assert!(ledger.group(&streams[0], 3).is_none());

    apply(&mut ledger, &streams, Scope::History);
    let split = selection(&streams[..1], Scope::Future);
    let proposal = ledger.preview(OWNER, NOW, &split).unwrap();
    let before = ledger.report("grass", 3);
    ledger.upsert(&streams[1], usd(2, 50.0)).unwrap(); // hidden behind server
    assert_eq!(before, ledger.report("grass", 3));
    assert_eq!(
        ledger.confirm(&proposal, OWNER, NOW, &split, true),
        Err(Error::StalePreview)
    );
}

#[test]
fn future_link_retains_exports_and_counts_first_mapped_gain_once() {
    let streams = pair();
    let mut ledger = mirrored(&streams);
    let before = ledger.report("grass", 3);
    let selected = selection(&streams, Scope::Future);
    let preview = ledger.preview(OWNER, NOW, &selected).unwrap();
    assert_eq!(preview.review().effective_day, 4);
    assert!(preview.review().changes.is_empty());
    assert_eq!(preview.review().before, preview.review().after);
    ledger
        .confirm(&preview, OWNER, NOW, &selected, true)
        .unwrap();
    assert_eq!(ledger.report("grass", 3), before);
    for s in &streams {
        assert!(ledger.group(s, 3).is_none());
        assert!(ledger.group(s, 4).is_some());
        ledger.upsert(s, usd(4, 13.0)).unwrap();
    }
    let linked = ledger.report("grass", 4);
    assert_eq!(linked.latest(None), Some(13.0));
    assert_eq!(linked.previous["USD"], 0.0);
    assert_eq!(linked.total.accrued_usd, Some(5.0));
    assert!(linked.steps.starts_with(&before.steps));
    ledger.upsert(&streams[0], usd(0, 8.0)).unwrap();
    assert_eq!(ledger.report("grass", 4).total.accrued_usd, Some(7.0));
    assert_eq!(ledger.report("grass", 4).latest(None), Some(13.0));
}

#[test]
fn future_split_uses_yesterdays_winner_on_both_sides() {
    for index in [0, 1] {
        let streams = pair();
        let mut ledger = mirrored(&streams);
        apply(&mut ledger, &streams, Scope::History);
        apply(&mut ledger, &streams[index..=index], Scope::Future);
        for s in [&streams[index], &streams[1 - index]] {
            ledger.upsert(s, usd(4, 13.0)).unwrap();
        }
        let split = ledger.report("grass", 4);
        assert_eq!(split.latest(None), Some(26.0));
        assert_eq!(split.previous["USD"], 12.0);
        assert_eq!(split.total.accrued_usd, Some(4.0));
        assert_eq!(split.days[&4].accrued_usd, Some(2.0));
    }
}

#[test]
fn delayed_observer_after_split_starts_from_the_boundary_reading() {
    // Index 1 separates the observer that lost day 1 to the server, so its
    // boundary reading was supplied by the other observer.
    for index in [0, 1] {
        let streams = pair();
        let (moved, stays) = (&streams[index], &streams[1 - index]);
        let mut ledger = Ledger::default();
        for s in &streams {
            ledger.upsert(s, counter(1, 10.0)).unwrap();
        }
        let now = 86_400;
        for (chosen, scope) in [
            (&streams[..], Scope::History),
            (&streams[index..=index], Scope::Future),
        ] {
            let selected = selection(chosen, scope);
            let preview = ledger.preview(OWNER, now, &selected).unwrap();
            ledger
                .confirm(&preview, OWNER, now, &selected, true)
                .unwrap();
        }
        assert_ne!(ledger.group(moved, 2), ledger.group(stays, 2));
        ledger.upsert(stays, counter(2, 11.0)).unwrap();
        ledger.upsert(stays, counter(3, 12.0)).unwrap();
        ledger.upsert(moved, counter(4, 13.0)).unwrap();
        let report = ledger.report("grass", 4);
        assert_eq!(report.total.accrued_usd, Some(5.0));
        assert_eq!(report.days[&4].accrued_usd, Some(3.0));
        assert_eq!(
            report
                .steps
                .iter()
                .map(|s| (s.since, s.amount))
                .collect::<Vec<_>>(),
            [(1, 1.0), (2, 1.0), (1, 3.0)]
        );
        assert_eq!(report.latest(None), Some(25.0));
        // Later readings of the continuing group do not move the baseline.
        ledger.upsert(stays, counter(4, 14.0)).unwrap();
        let report = ledger.report("grass", 4);
        assert_eq!(report.total.accrued_usd, Some(7.0));
        assert_eq!(report.days[&4].accrued_usd, Some(5.0));
    }
}

#[test]
fn history_replaces_pending_rule_and_includes_older_backfills() {
    let streams = pair();
    let mut ledger = mirrored(&streams);
    apply(&mut ledger, &streams, Scope::Future);
    let old = ledger.group(&streams[0], 4);
    apply(&mut ledger, &streams, Scope::History);
    assert_ne!(ledger.group(&streams[0], 4), old);
    for s in &streams {
        ledger.upsert(s, usd(0, 9.0)).unwrap();
        assert_eq!(ledger.group(s, 0), ledger.group(s, 4));
    }
    assert_eq!(ledger.report("grass", 4).total.accrued_usd, Some(3.0));
}

#[test]
fn legacy_sources_retain_independent_gains_and_can_be_linked_without_retagging() {
    let streams = [stream("server", None), stream("desktop", None)];
    let mut ledger = mirrored(&streams);
    let old = ledger.report("grass", 3);
    assert_eq!(old.latest(None), Some(12.0));
    assert_eq!(old.total.accrued_usd, Some(4.0));
    apply(&mut ledger, &streams, Scope::History);
    assert_eq!(ledger.report("grass", 3).total.accrued_usd, Some(2.0));
    for s in &streams {
        assert_eq!(ledger.raw(s).count(), 3);
        assert_eq!(s.account_id(), None);
    }
}

#[test]
fn introduction_of_ids_and_collector_rotation_do_not_add_old_holdings() {
    let mut ledger = Ledger::default();
    let old = stream("server", None);
    let first = stream("server", Some(A));
    let second = stream("server", Some(B));
    ledger.upsert(&old, usd(1, 99.0)).unwrap();
    ledger.upsert(&first, usd(1, 10.0)).unwrap();
    assert_eq!(ledger.report("grass", 1).latest(None), Some(10.0));
    ledger.retire(&first).unwrap();
    assert_eq!(ledger.upsert(&first, usd(2, 90.0)), Err(Error::Retired));
    ledger.upsert(&second, usd(2, 50.0)).unwrap();
    let report = ledger.report("grass", 2);
    assert_eq!(report.latest(None), Some(50.0));
    assert!(report.steps.is_empty());
    assert_eq!(ledger.raw(&first).next().unwrap().balance, 10.0);
    assert_eq!(ledger.raw(&old).next().unwrap().balance, 99.0);
}

#[test]
fn restore_preserves_rule_boundaries_and_invalidates_pending_reviews() {
    let streams = pair();
    let [a, b] = streams.clone();
    let mut ledger = mirrored(&streams);
    let selected = selection(&streams, Scope::History);
    let pending = ledger.preview(OWNER, NOW, &selected).unwrap();
    ledger
        .restore_rules([
            (a.clone(), 4, "split".into()),
            (b.clone(), 1, "same".into()),
            (a.clone(), 1, "same".into()),
        ])
        .unwrap();
    assert_eq!(ledger.group(&a, 0), None);
    assert_eq!(ledger.group(&a, 3), ledger.group(&b, 3));
    assert_ne!(ledger.group(&a, 4), ledger.group(&b, 4));
    let report = ledger.report("grass", 3);
    assert_eq!(report.latest(None), Some(12.0));
    assert_eq!(report.total.accrued_usd, Some(2.0));
    assert_eq!(
        ledger.confirm(&pending, OWNER, NOW, &selected, true),
        Err(Error::StalePreview)
    );
    assert_eq!(
        ledger.restore_rules([(a.clone(), 5, "overwrite".into())]),
        Err(Error::InvalidSelection)
    );
    let previous = ledger.group(&a, 4);
    apply(&mut ledger, &streams, Scope::Future);
    assert_ne!(ledger.group(&a, 4), previous);
    assert_eq!(ledger.group(&a, 4), ledger.group(&b, 4));
}

#[test]
fn invalid_persisted_rule_does_not_install_a_prefix() {
    let streams = pair();
    let [a, b] = streams.clone();
    let mut ledger = mirrored(&streams);
    for invalid in [
        (a.clone(), 1, "second"),
        (b, 1, ""),
        (stream("unknown", None), 2, "same"),
    ] {
        assert!(
            ledger
                .restore_rules([
                    (a.clone(), 1, "same".into()),
                    (invalid.0, invalid.1, invalid.2.into())
                ])
                .is_err()
        );
        assert_eq!(ledger.group(&a, 3), None);
        assert_eq!(ledger.report("grass", 3).latest(None), Some(24.0));
    }
}

#[test]
fn latest_day_tracks_current_holdings_per_unit_even_before_the_epoch() {
    let [local, remote] = pair();
    let mut ledger = Ledger::default();
    ledger.upsert(&local, usd(-3, 10.0)).unwrap();
    ledger.upsert(&remote, usd(-2, 20.0)).unwrap();
    let mut changed = usd(-1, 1.0);
    changed.currency = "EUR".into();
    ledger.upsert(&remote, changed).unwrap();
    assert_eq!(ledger.report("grass", -2).latest_day("usd"), Some(-2));
    let report = ledger.report("grass", 0);
    assert_eq!(report.latest_day("USD"), Some(-3));
    assert_eq!(report.latest_day("EUR"), Some(-1));
    ledger.retire(&remote).unwrap();
    let retired = ledger.report("grass", 0);
    assert_eq!(retired.latest_day("EUR"), None);
    assert_eq!(retired.latest_day("USD"), Some(-3));
    assert_eq!(retired.days[&-1].balances["EUR"], 1.0);
}
