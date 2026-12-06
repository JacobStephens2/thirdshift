//! Account for Delivery and its adjacent Self-merge on an Issue or Spec branch.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};

use super::{IssueRun, Prepared, ResolvedStep, continuation};
use crate::child_run::ChildAsks;
use crate::failed_run::FailedRun;
use crate::run::{Goal, Resolution, ReviewHold};
use crate::{delivery, progress};

pub(super) enum Decision {
    Continue,
    Stop(String),
}

enum Outcome<'a> {
    Published(Resolution),
    MergeForbidden(Resolution, &'a ResolvedStep),
    MergeFailed(FailedRun, &'a ResolvedStep),
    DeliveryFailed(FailedRun),
}

/// Run the shared Delivery once, then finish the required Steps in catalogue order.
pub(super) fn run(
    prepared: &Prepared,
    step: &ResolvedStep,
    merge_step: Option<&ResolvedStep>,
    issue_run: &mut IssueRun<'_>,
    mut finish: impl FnMut(&ResolvedStep, Duration, DateTime<Utc>, Result<String>) -> Result<()>,
) -> Result<Decision> {
    let started = Instant::now();
    let began_at = Utc::now();
    let outcome = publish(prepared, step, merge_step, issue_run);
    let mut finish_delivery = |outcome| finish(step, started.elapsed(), began_at, outcome);
    match outcome {
        Outcome::Published(resolution) => {
            let decision = match resolution.review_hold() {
                Some(hold @ ReviewHold::SelfMergeCheck(_)) => Decision::Stop(hold.to_string()),
                _ => Decision::Continue,
            };
            let url = record_publication(prepared, issue_run, resolution);
            finish_delivery(Ok(url.clone()))?;
            if let Some(step) = merge_step {
                finish(step, Duration::ZERO, Utc::now(), Ok(url))?;
            }
            Ok(decision)
        }
        Outcome::MergeForbidden(resolution, step) => {
            let url = record_publication(prepared, issue_run, resolution);
            finish_delivery(Ok(url))?;
            finish(
                step,
                Duration::ZERO,
                Utc::now(),
                Err(anyhow!(
                    "self_merge = false holds the Self-merge; the pull request stays ready for review"
                )),
            )?;
            Ok(Decision::Continue)
        }
        Outcome::MergeFailed(failed, step) => {
            let url = failed.pr_url.clone().unwrap_or_default();
            issue_run.delivered = true;
            let failure = issue_run.failure.insert(failed);
            finish_delivery(Ok(url))?;
            finish(step, Duration::ZERO, Utc::now(), Err(step_error(failure)))?;
            Ok(Decision::Continue)
        }
        Outcome::DeliveryFailed(mut failed) => {
            if let Some(recovery) = &mut failed.recovery {
                recovery.add_command_context(continuation(issue_run), issue_run.on_origin);
            }
            let failure = issue_run.failure.insert(failed);
            finish_delivery(Err(step_error(failure)))?;
            Ok(Decision::Continue)
        }
    }
}

fn publish<'a>(
    prepared: &Prepared,
    step: &ResolvedStep,
    merge_step: Option<&'a ResolvedStep>,
    issue_run: &mut IssueRun<'_>,
) -> Outcome<'a> {
    let Some(checkout) = issue_run.checkout.take() else {
        return Outcome::DeliveryFailed(anyhow!("the Issue-branch worktree is gone").into());
    };
    let asked = prepared.goal == Goal::Merged;
    let forbid = prepared.limits.forbid_self_merge;
    let requested_merge = merge_step.filter(|_| asked && !forbid);
    progress::step(format_args!(
        "running step {} with {choice}",
        step.name,
        choice = step.choice
    ));
    if let Some(merge_step) = requested_merge {
        progress::step(format_args!("running step {}", merge_step.name));
    }
    let child_asks = ChildAsks {
        harness: step.choice.clone(),
        security_fix: prepared.security_fix,
        delivery_limits: delivery::Limits {
            repair_cap: prepared.limits.repair_cap,
            protected_paths: prepared.limits.protected_paths.clone(),
        },
        ..issue_run.child_asks.clone()
    };
    let (goal, protected_paths) = if requested_merge.is_some() {
        (Goal::Merged, prepared.limits.protected_paths.as_slice())
    } else {
        (Goal::ReadyForReview, [].as_slice())
    };
    let published = (delivery::Delivery {
        security_review: false,
        scope: issue_run.scope,
        child_asks: &child_asks,
        issue: prepared
            .issue_author()
            .expect("Delivery has an issue worktree"),
        base: issue_run.base,
        goal,
        merge_label: None,
        base_fix: issue_run.base_fix,
        logs: issue_run.logs,
        started: prepared.started,
        repair_cap: prepared.limits.repair_cap,
        protected_paths,
    })
    .publish(
        checkout,
        &mut issue_run.pull_request,
        &issue_run.reviews,
        issue_run
            .spec_tickets
            .as_ref()
            .map(|tickets| tickets.checklist.as_str()),
    );
    match published {
        Ok(resolution) => match merge_step {
            Some(step) if asked && forbid => Outcome::MergeForbidden(resolution, step),
            _ => Outcome::Published(resolution),
        },
        Err(failed) => match requested_merge {
            Some(step) if failed.held() => Outcome::MergeFailed(failed, step),
            _ => Outcome::DeliveryFailed(failed),
        },
    }
}

fn record_publication(
    prepared: &Prepared,
    issue_run: &mut IssueRun<'_>,
    resolution: Resolution,
) -> String {
    let url = resolution.url().to_owned();
    issue_run.delivered = true;
    issue_run.merged = resolution.goal() == Some(Goal::Merged);
    prepared
        .completed
        .lock()
        .expect("completed Runs")
        .resolutions
        .push(resolution);
    url
}

fn step_error(failed: &mut FailedRun) -> anyhow::Error {
    // The Step result carries the typed cause. Keep the failure facts and
    // the diagnostic used by direct Process Recovery in the Failed run.
    let diagnostic = anyhow!("{:#}", failed.error);
    std::mem::replace(&mut failed.error, diagnostic)
}
