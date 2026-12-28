//! `--check`: what the next start would do, found out without writing anything.

use super::failure::{Earning, Failure, Phase};
use super::flow::{self, Plan};
use super::helpers::{note_on_other_accounts, old_helpers};
use super::preflight::{self, Preflight};
use super::start::DataState;
use super::{Stop, guard, old_vm, work};
use crate::takeover::{TakeoverContext, available_disk_space};
use crate::task_read::Step;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckFinding {
    pub level: String,
    pub code: String,
    pub message: String,
}

/// Output of `cashpilot-desktop --check [--upgrade] [--json]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    /// 0 = ready, 1 = refuse, 2 = warnings.
    pub exit_code: u8,
    pub app_dir: String,
    /// The next start copies the folder before it changes anything.
    pub backup_needed: bool,
    pub planned_steps: Vec<String>,
    pub findings: Vec<CheckFinding>,
}

/// Look at the folder the way the next start will.
pub fn run_check(ctx: &TakeoverContext<'_>) -> CheckReport {
    // One read of the task for the whole report, only because nothing here writes.
    let _step = Step::open();
    let mut steps = Vec::new();
    let mut findings = Vec::new();
    let mut backup_needed = false;
    if let Err(stop) = look(ctx, &mut steps, &mut backup_needed) {
        let earning = match old_helpers(ctx) {
            Ok(found) if !found.is_empty() => Earning::OldVersionRuns,
            _ => Earning::Unknown,
        };
        findings.push(CheckFinding {
            level: "refuse".to_owned(),
            code: stop.reason.to_owned(),
            message: Failure {
                phase: Phase::BeforeChange,
                earning,
                daemon_retries: false,
                cause: stop.cause,
                next: stop.next,
                copy: None,
                older_copy: None,
            }
            .message(),
        });
    }
    if let Some(message) = old_vm::notice(ctx.vm_host) {
        findings.push(CheckFinding {
            level: "warn".to_owned(),
            code: "old_secure_vm".to_owned(),
            message,
        });
    }
    if let Some(message) = note_on_other_accounts(ctx.processes, ctx.os, ctx.app_dir) {
        findings.push(CheckFinding {
            level: "warn".to_owned(),
            code: "other_account".to_owned(),
            message,
        });
    }
    if let Some(message) = flow::earning_note(ctx) {
        findings.push(CheckFinding {
            level: "warn".to_owned(),
            code: "earning_uses_another_copy".to_owned(),
            message,
        });
    }
    CheckReport {
        exit_code: exit_code(&findings),
        app_dir: ctx.app_dir.display().to_string(),
        backup_needed,
        planned_steps: steps,
        findings,
    }
}

fn exit_code(findings: &[CheckFinding]) -> u8 {
    if findings.iter().any(|f| f.level == "refuse") {
        1
    } else if findings.is_empty() {
        0
    } else {
        2
    }
}

fn look(
    ctx: &TakeoverContext<'_>,
    steps: &mut Vec<String>,
    backup_needed: &mut bool,
) -> Result<(), Stop> {
    let found = guard::look(ctx.app_dir, ctx.env, ctx.vm_host)?;
    let plan = flow::plan(ctx, &found)?;
    for node in &plan.identities {
        steps.push(format!(
            "keep a copy of the identity of {} in backups/, unless there is one",
            node.slug()
        ));
    }
    if plan.is_direct() {
        steps.push(
            if plan.data == DataState::Fresh {
                "set up a new data folder"
            } else {
                "start with the data as it is"
            }
            .to_owned(),
        );
        return Ok(());
    }
    describe(&plan, steps);
    *backup_needed = plan.data != DataState::Fresh;
    let free = |path: &Path| match &ctx.free_disk_bytes_override {
        Some(free) => free.clone(),
        None => available_disk_space(path),
    };
    if let Ok(bytes @ 1..) = work::reclaimable_bytes(ctx.app_dir) {
        steps.push(format!(
            "remove what an earlier try left behind ({bytes} bytes)"
        ));
    }
    preflight::check(&Preflight {
        app_dir: ctx.app_dir,
        keychain: Some(ctx.keychain),
        free: &free,
        read_only: true,
    })?;
    steps.push("this check has not tried to write; the start does that first".to_owned());
    Ok(())
}

fn describe(plan: &Plan, steps: &mut Vec<String>) {
    if plan.unfinished {
        steps.push("finish the takeover an earlier start began".to_owned());
    }
    if let Some(exe) = &plan.old_registration {
        steps.push(format!(
            "set up background earning with this version, not {exe}"
        ));
    }
    if let Some(exe) = &plan.loaded_job
        && plan.old_registration.is_none()
    {
        steps.push(format!(
            "unload the background job of the earlier version, which macOS still has loaded ({exe}), and set up background earning with this version"
        ));
    }
    for helper in &plan.helpers {
        steps.push(format!(
            "stop the background helper of the earlier version ({}, process {})",
            helper.process.exe_path, helper.pid
        ));
    }
    for node in &plan.nodes {
        steps.push(format!(
            "keep a copy of the identity of {0} in backups/, and stop {0} as the last step; this version starts it again unless you had stopped it",
            node.slug()
        ));
    }
    if plan.data != DataState::Fresh {
        steps.push("copy the data folder into backups/ and test the copy".to_owned());
    }
    if let DataState::NeedsUpdate(reasons) = &plan.data {
        steps.extend(reasons.iter().map(|why| format!("update the data: {why}")));
    }
}
