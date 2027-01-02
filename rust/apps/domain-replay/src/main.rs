//! One offline batch on stdin, one JSON observation on stdout.
#![forbid(unsafe_code)]

use cashpilot_notifications::{LocalTime, Preferences, PushDecision, group_of};
use cashpilot_scheduler::{
    Action, Clock, Config, MISFIRE_GRACE, Origin, Outcome, Restored, Scheduler,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io};

type Cases = BTreeMap<String, (Value, Option<(u8, u8, u8)>)>;

fn policy(raw: &Value, now: Option<LocalTime>, kinds: &[String]) -> Value {
    let prefs = match Preferences::normalize(raw) {
        Ok(prefs) => prefs,
        Err(error) => return json!({"error": error}),
    };
    let mut rows = json!({});
    for kind in kinds {
        let decision = |urgent| match prefs.decision(kind, now, urgent) {
            PushDecision::Send => "send",
            PushDecision::Suppress => "suppress",
            PushDecision::Defer => "defer",
        };
        rows[kind.as_str()] = json!({
            "group": group_of(kind).map(|g| g.id),
            "clock": prefs.needs_clock(kind),
            "auto": decision(None),
            "normal": decision(Some(false)),
            "urgent": decision(Some(true)),
        });
    }
    json!({
        "settings": prefs,
        "quiet": now.map(|time| prefs.in_quiet_hours(time)),
        "badge_off": prefs.badge_off_kinds(),
        "kinds": rows,
    })
}

fn schedule() -> Vec<Value> {
    let config = Config::default();
    let zero = Clock::default();
    let mut jobs = Vec::new();
    for spec in config.jobs() {
        // Give each timer a fresh scheduler and clear startup locks without
        // recording successes, cooldowns or triggering the first collection.
        let (mut scheduler, startup) = Scheduler::start(config, zero, zero, Restored::default());
        for action in startup {
            if let Action::Run(run) = action {
                scheduler.finish(run, zero, Outcome::Cancelled);
            }
        }

        let first = scheduler.next_at(spec.job);
        let latest = spec.first + spec.interval * 2;
        let at = |wall| Clock {
            wall,
            monotonic: wall,
        };
        let due: Vec<_> = scheduler
            .tick(at(latest))
            .into_iter()
            .filter(|action| match action {
                Action::Run(run) | Action::BeginCollection(run) => run.job == spec.job,
                Action::Missed { job, .. } | Action::Overlap(job) => *job == spec.job,
                _ => false,
            })
            .collect();
        let next = latest + spec.interval;
        let coalesce = matches!(due.as_slice(),
            [Action::Run(run) | Action::BeginCollection(run)]
                if run.origin == (Origin::Interval { scheduled_at: latest })
        ) && scheduler.next_at(spec.job) == Some(next);
        let overlap = scheduler
            .tick(at(next))
            .contains(&Action::Overlap(spec.job));
        jobs.push(json!({
            "id": spec.job.id(),
            "interval_s": spec.interval.as_secs(),
            "first_s": first.map(|delay| delay.as_secs()),
            "grace_s": MISFIRE_GRACE.as_secs(),
            "coalesce": coalesce,
            "single_instance": overlap,
        }));
    }
    jobs
}

fn replay((kinds, cases): (Vec<String>, Cases)) -> Result<Value, Box<dyn std::error::Error>> {
    let mut observations = json!({});
    for (name, (raw, time)) in cases {
        let now = time
            .map(|(d, h, m)| LocalTime::new(d, h, m).ok_or("invalid local time"))
            .transpose()?;
        observations[name.as_str()] = policy(&raw, now, &kinds);
    }
    Ok(json!({"jobs": schedule(), "policy": observations}))
}

#[cfg(test)]
fn compare_recording(change: impl FnOnce(&mut Value)) {
    let inputs = serde_json::from_str(include_str!("../../../compat/domain/inputs.json")).unwrap();
    type PolicyGroup = (Vec<String>, Value);
    let (jobs, groups): (Vec<Value>, Vec<PolicyGroup>) =
        serde_json::from_str(include_str!("../../../compat/domain/expected.json")).unwrap();
    let mut expected = BTreeMap::new();
    for (names, decision) in groups {
        for name in names {
            assert!(expected.insert(name, decision.clone()).is_none());
        }
    }
    assert_eq!(jobs.len(), 19);
    assert_eq!(expected.len(), 18);
    let mut actual = replay(inputs).unwrap();
    change(&mut actual);
    assert!(actual["jobs"] == json!(jobs), "job registration changed");
    assert!(
        actual["policy"] == json!(expected),
        "notification policy changed"
    );
}

#[test]
fn recorded_jobs_and_policy() {
    compare_recording(|_| {});
}

#[test]
#[should_panic(expected = "job registration changed")]
fn rejects_changed_interval() {
    compare_recording(|reply| reply["jobs"][0]["interval_s"] = json!(1));
}

#[test]
#[should_panic(expected = "notification policy changed")]
fn rejects_changed_push_decision() {
    compare_recording(|reply| {
        reply["policy"]["no-clock"]["kinds"]["collector"]["normal"] = json!("defer")
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = replay(serde_json::from_reader(io::stdin().lock())?)?;
    serde_json::to_writer(io::stdout().lock(), &output)?;
    Ok(())
}
