//! Select and request workflow re-runs, then interpret their results.
//!
//! [`Watch::request_rerun`] returns the polling phase and the evidence it
//! needs. [`RerunChecks`] follows replacements across listings and records
//! which workflow runs GitHub accepted, so only those runs owe new attempts.

use std::collections::HashSet;

use anyhow::{Result, ensure};

use super::listing::{Reading, reading};
use super::{
    FailedChecks, Outside, Watch, check_names, checks_disappeared, failed_on_base, is_failed,
    same_check, short, until,
};
use crate::github::{Check, Conclusion, WorkflowRun};
use crate::poll;

pub(super) enum Request {
    /// The optional reassessment may already have seen a newer workflow run.
    Check(Option<RerunChecks>),
    Abandoned,
}

pub(super) enum Decision {
    KeepRed,
    Settle(RerunChecks),
    WatchNewAttempts(RerunChecks),
}

impl Watch<'_> {
    pub(super) fn request_rerun(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        base_commit: Option<&str>,
        failed: &FailedChecks,
        request: Request,
    ) -> Result<Decision> {
        let mut evidence = RerunChecks::observing(failed);
        let abandoned = matches!(request, Request::Abandoned);
        let before;
        let targets = match request {
            Request::Check(reassessment) => {
                if let Some(previous) = reassessment {
                    // Reclassification can change which failures are our own.
                    // Keep following runs the reassessment saw superseded.
                    evidence.replaced = previous.replaced;
                }
                before = self.checks_before_rerun(outside, sha, &mut evidence)?;
                let Some(targets) = evidence.check_targets(
                    self,
                    outside,
                    sha,
                    base_commit,
                    &failed.own,
                    &before,
                )?
                else {
                    return Ok(Decision::KeepRed);
                };
                targets
            }
            Request::Abandoned => {
                if !can_rerun_abandoned(outside, sha, &failed.own) {
                    return Ok(Decision::KeepRed);
                }
                before = self.read_checks(outside, sha, None)?.checks;
                evidence.remember_failures(&before);
                failed.own.iter().collect()
            }
        };
        self.submit_reruns(outside, sha, &before, targets, &mut evidence)?;
        Ok(if abandoned && evidence.asked != evidence.accepted {
            Decision::KeepRed
        } else if !abandoned && evidence.accepted.is_empty() {
            // Only a Check re-run skips the start grace after zero requests
            // succeed. A held Abandoned workflow still gets its initial read.
            Decision::Settle(evidence)
        } else {
            Decision::WatchNewAttempts(evidence)
        })
    }

    /// Follow replacements already visible before the request. Keep observing
    /// a replacement once seen, even if the next listing omits it.
    fn checks_before_rerun(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        rerun_checks: &mut RerunChecks,
    ) -> Result<Vec<Check>> {
        let mut waiting_line = poll::WaitingLine::new();
        until(outside, |outside| {
            let observation = self.read_checks(outside, sha, None)?;
            let pending = rerun_checks.before_request(&observation.checks, sha)?;
            if pending == 0 {
                return Ok((Some(observation.checks), (observation.head, Vec::new())));
            }
            if waiting_line.should_report(pending) {
                outside.step(format!(
                    "CI on {}: waiting for replacement workflow runs ({pending} pending checks)",
                    short(sha)
                ));
            }
            Ok((None, (observation.head, observation.checks)))
        })
    }

    /// Recheck the label even with no targets. One held job protects its
    /// entire workflow. Stop at the first refusal and keep earlier successes.
    fn submit_reruns(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        before: &[Check],
        targets: Vec<&Check>,
        evidence: &mut RerunChecks,
    ) -> Result<()> {
        let mut workflow_runs: Vec<_> = targets
            .into_iter()
            .filter_map(check_rerun_workflow)
            .collect();
        workflow_runs.sort_unstable();
        workflow_runs.dedup();
        if let Some((index, hold)) = self.recognize_sign_off_hold(outside, sha, before)?
            && let Some(held_workflow) = before[index].workflow_run.map(|run| run.id)
            && workflow_runs.contains(&held_workflow)
        {
            // GitHub re-runs every failed job in a requested workflow run.
            workflow_runs.retain(|run| *run != held_workflow);
            outside.step(format!(
                "skipping Check re-run of workflow run {held_workflow} with {hold}"
            ));
        }
        evidence.previous_attempt = before
            .iter()
            .chain(&evidence.checks)
            .filter_map(|check| check.job)
            .map(|job| job.check_run)
            .collect();
        for workflow_run in workflow_runs {
            evidence.asked.push(workflow_run);
            if let Err(error) = outside.rerun_failed_jobs(workflow_run) {
                outside.step(format!(
                    "the failed checks on {} were not re-run: {error:#}",
                    short(sha)
                ));
                break;
            }
            evidence.accepted.push(workflow_run);
        }
        Ok(())
    }
}

/// Check the job's scope before reading fresh attempts for an Abandoned job.
fn can_rerun_abandoned(outside: &mut impl Outside, sha: &str, own: &[Check]) -> bool {
    let short = short(sha);
    let off_commit = own
        .iter()
        .filter(|check| scoped_workflow_run(check).is_none());
    let off_commit = check_names(off_commit);
    if !off_commit.is_empty() {
        outside.step(format!(
            "the failed checks on {short} can't be re-run: no workflow run on {short} for: {off_commit}"
        ));
        return false;
    }
    let (lost, them) = match own.len() {
        1 => ("its runner", "it"),
        _ => ("their runners", "them"),
    };
    outside.step(format!(
        "{} lost {lost} on {short}; re-running {them}",
        check_names(own),
    ));
    true
}

/// Known failed checks during a Check re-run or a re-run of Abandoned jobs.
/// Requested jobs may be absent until their new attempts first appear;
/// afterwards those attempts must stay listed.
pub(super) struct RerunChecks {
    /// The branch's own and Inherited failures, then failures first seen
    /// while preparing or watching the request.
    checks: Vec<Check>,
    own_workflows: Vec<WorkflowRun>,
    /// Workflow runs that a fresh observation has already superseded.
    replaced: Vec<WorkflowRun>,
    /// When set, settlement learns replacement workflow runs before it
    /// requires known checks to stay listed.
    learn_replacements: bool,
    /// Check runs listed before the request, and those of the failures.
    previous_attempt: Vec<u64>,
    /// Requests sent, through the first refusal, in submission order.
    asked: Vec<u64>,
    /// Workflow runs GitHub accepted a re-run of.
    accepted: Vec<u64>,
    /// Indices into `checks` whose replacements have appeared, including
    /// during the start grace. Losing one afterwards cannot establish green.
    observed: HashSet<usize>,
}

/// Accepted failed jobs of a re-run whose new attempts are not yet listed.
#[derive(Clone, Copy, Default)]
pub(super) struct Awaiting {
    /// Listed with the attempt before the re-run.
    pub(super) old: usize,
    /// Not listed at all, never yet replaced.
    pub(super) absent: usize,
}

impl Awaiting {
    pub(super) fn total(self) -> usize {
        self.old + self.absent
    }
}

impl RerunChecks {
    /// Seeded from the branch's own and Inherited failures, which GitHub
    /// re-runs together when they share a workflow run.
    fn observing(failed: &FailedChecks) -> Self {
        Self {
            checks: failed
                .own
                .iter()
                .chain(&failed.inherited)
                .cloned()
                .collect(),
            own_workflows: failed
                .own
                .iter()
                .filter_map(|check| check.workflow_run)
                .collect(),
            replaced: Vec::new(),
            learn_replacements: false,
            previous_attempt: Vec::new(),
            asked: Vec::new(),
            accepted: Vec::new(),
            observed: HashSet::new(),
        }
    }

    /// For reassessing an unchanged head before any request. Settlement
    /// learns replacement workflow runs before it requires known checks
    /// to stay listed.
    pub(super) fn reassessing(failed: &FailedChecks) -> Self {
        Self {
            learn_replacements: true,
            ..Self::observing(failed)
        }
    }

    /// Only cancelled replacements can become new targets. An unsupported
    /// failure of our own blocks the whole Check re-run.
    fn check_targets<'a>(
        &self,
        watch: &mut Watch<'_>,
        outside: &mut impl Outside,
        sha: &str,
        base_commit: Option<&str>,
        own: &'a [Check],
        before: &'a [Check],
    ) -> Result<Option<Vec<&'a Check>>> {
        let short = short(sha);
        let ineligible = |check: &Check| check_rerun_workflow(check).is_none();
        let known_own = |check: &Check| own.iter().any(|old| same_check(old, check));
        let mut blocked: Vec<_> = own
            .iter()
            .filter(|check| {
                ineligible(check)
                    && !self.is_superseded(check)
                    && !before.iter().any(|listed| same_check(listed, check))
            })
            .collect();
        let unsupported: Vec<_> = before
            .iter()
            .filter(|check| is_failed(check) && ineligible(check))
            .collect();
        let held = if unsupported.is_empty() {
            None
        } else {
            watch
                .recognize_sign_off_hold(outside, sha, before)?
                .map(|(index, _)| &before[index])
        };
        let cancelled: Vec<_> = before
            .iter()
            .filter(|check| {
                check.conclusion == Conclusion::Cancelled
                    && !ineligible(check)
                    && self.is_replacement(check)
            })
            .collect();
        let on_base = match base_commit {
            Some(base)
                if !cancelled.is_empty() || unsupported.iter().any(|check| !known_own(check)) =>
            {
                watch.read_checks(outside, base, None)?.checks
            }
            _ => Vec::new(),
        };
        blocked.extend(unsupported.into_iter().filter(|check| {
            held != Some(*check) && (known_own(check) || !failed_on_base(check, &on_base))
        }));
        if !blocked.is_empty() {
            let not_jobs = check_names(blocked.iter().copied().filter(|check| check.job.is_none()));
            let reason = if not_jobs.is_empty() {
                format!("no workflow run on {short} for: {}", check_names(blocked))
            } else {
                format!("not GitHub Actions jobs: {not_jobs}")
            };
            outside.step(format!(
                "the failed checks on {short} can't be re-run: {reason}"
            ));
            return Ok(None);
        }
        let mut targets: Vec<_> = own
            .iter()
            .filter(|check| {
                !ineligible(check) && !self.is_replacement(check) && !self.is_superseded(check)
            })
            .collect();
        if !cancelled.is_empty() && !outside.head_moved(sha)? {
            targets.extend(
                cancelled
                    .into_iter()
                    .filter(|check| !failed_on_base(check, &on_base)),
            );
        }
        if !targets.is_empty() {
            outside.step(format!(
                "re-running the failed checks on {short}: {}",
                check_names(targets.iter().copied())
            ));
        }
        Ok(Some(targets))
    }

    /// Whether `check` belongs to a newer run of a superseded workflow.
    fn is_replacement(&self, check: &Check) -> bool {
        self.replaced
            .iter()
            .any(|old| replaces_workflow(check, *old))
    }

    /// Whether `check`'s workflow run has been superseded.
    fn is_superseded(&self, check: &Check) -> bool {
        check
            .workflow_run
            .is_some_and(|run| self.replaced.contains(&run))
    }

    /// Before a request: learn replacements and failed replacement jobs from
    /// `checks`, then return how many replacement checks are still pending.
    /// Fails if a replacement seen before has disappeared.
    fn before_request(&mut self, checks: &[Check], sha: &str) -> Result<usize> {
        self.remember_replacements(checks);
        self.require_replacements(checks, sha)?;
        Ok(checks
            .iter()
            .filter(|check| reading(check) == Reading::Pending && self.is_replacement(check))
            .count())
    }

    /// During the start grace: remember the fresh attempts in `checks`, and
    /// return whether this listing shows one, or a qualifying replacement,
    /// for every accepted workflow run. Replacements are not learned here.
    pub(super) fn during_start_grace(&mut self, checks: &[Check], sha: &str) -> Result<bool> {
        self.require_replacements(checks, sha)?;
        self.remember_failures(checks);
        self.observe(checks);
        Ok(self.accepted.iter().all(|run| {
            self.checks.iter().any(|check| {
                check_rerun_workflow(check) == Some(*run)
                    && if check.job.is_none() {
                        checks.iter().any(|listed| {
                            check
                                .workflow_run
                                .is_some_and(|run| replaces_workflow(listed, run))
                                || (listed.workflow_run == check.workflow_run
                                    && !self.is_previous_attempt(listed)
                                    && (listed.job.is_some() || !is_failed(listed)))
                        })
                    } else {
                        self.check_is_listed(check, checks)
                    }
            })
        }))
    }

    /// While watching to the end: verify every known check is still listed,
    /// and that no attempt already observed has been lost, then return the
    /// accepted jobs still awaiting new attempts. A reassessment learns
    /// replacement workflow runs from `checks` first.
    pub(super) fn settling(&mut self, checks: &[Check], sha: &str) -> Result<Awaiting> {
        if self.learn_replacements {
            self.remember_replacements(checks);
        } else {
            self.remember_failures(checks);
        }
        self.require_replacements(checks, sha)?;
        ensure!(self.listed_in(checks), checks_disappeared(sha));
        Ok(self.awaiting_attempts(checks))
    }

    fn is_accepted(&self, check: &Check) -> bool {
        check_rerun_workflow(check).is_some_and(|run| self.accepted.contains(&run))
    }

    fn remember_replacements(&mut self, checks: &[Check]) {
        for old in &self.own_workflows {
            if !self.replaced.contains(old)
                && checks.iter().any(|check| replaces_workflow(check, *old))
            {
                self.replaced.push(*old);
            }
        }
        self.remember_failures(checks);
    }

    /// A partial listing can expose a failure outside the workflows we
    /// re-run. Its disappearance from a later listing cannot clear it.
    fn remember_failures(&mut self, checks: &[Check]) {
        for check in checks {
            if is_failed(check)
                && !self.is_accepted(check)
                && !self.checks.iter().any(|known| same_check(known, check))
            {
                self.checks.push(check.clone());
            }
        }
    }

    fn require_replacements(&self, checks: &[Check], sha: &str) -> Result<()> {
        ensure!(
            self.replaced
                .iter()
                .all(|old| checks.iter().any(|check| replaces_workflow(check, *old))),
            checks_disappeared(sha)
        );
        Ok(())
    }

    fn listed_in(&mut self, checks: &[Check]) -> bool {
        self.observe(checks);
        self.checks.iter().enumerate().all(|(index, expected)| {
            self.check_is_listed(expected, checks)
                || (self.is_accepted(expected) && !self.observed.contains(&index))
        })
    }

    fn observe(&mut self, checks: &[Check]) {
        for (index, expected) in self.checks.iter().enumerate() {
            if self.check_is_listed(expected, checks) {
                self.observed.insert(index);
            }
        }
    }

    /// How many accepted failed jobs still await their new attempts on
    /// `checks`: old attempts still listed, and jobs absent from the listing.
    /// Either may last until the jobs a dependent job needs have finished.
    fn awaiting_attempts(&self, checks: &[Check]) -> Awaiting {
        let old = checks
            .iter()
            .filter(|check| {
                self.is_accepted(check)
                    && self.is_previous_attempt(check)
                    && self
                        .checks
                        .iter()
                        .any(|expected| same_workflow_check(check, expected))
            })
            .count();
        let absent = self
            .checks
            .iter()
            .filter(|expected| {
                self.is_accepted(expected)
                    && !self.check_is_listed(expected, checks)
                    && !checks
                        .iter()
                        .any(|check| same_workflow_check(check, expected))
            })
            .count();
        Awaiting { old, absent }
    }

    fn is_previous_attempt(&self, check: &Check) -> bool {
        check
            .job
            .is_some_and(|job| self.previous_attempt.contains(&job.check_run))
    }

    fn check_is_listed(&self, expected: &Check, checks: &[Check]) -> bool {
        // checks_on lists only the latest run of each workflow. Its jobs
        // replace the old run's requirements, even if job names changed.
        if expected
            .workflow_run
            .is_some_and(|old| checks.iter().any(|check| replaces_workflow(check, old)))
        {
            return true;
        }
        if expected.job.is_none() && self.is_accepted(expected) {
            return checks
                .iter()
                .any(|check| check.workflow_run == expected.workflow_run);
        }
        if self.is_accepted(expected) {
            checks.iter().any(|check| {
                same_workflow_check(check, expected) && !self.is_previous_attempt(check)
            })
        } else {
            // A same-named result from elsewhere cannot clear a known failure.
            checks.iter().any(|check| same_check(check, expected))
        }
    }
}

/// The workflow run a re-run of `check` may target: the run the check run
/// belongs to on the watched commit, as the commit's workflow-run listing
/// reports it. The job's run id comes from the check run's details URL,
/// which can name any run in the repository, so a run the listing does not
/// confirm for this commit is never re-run.
fn scoped_workflow_run(check: &Check) -> Option<u64> {
    let job = check.job?;
    let run = check.workflow_run?;
    (run.id == job.workflow_run).then_some(run.id)
}

/// A cancelled run can be listed before any of its jobs. Its run identity
/// comes from the Actions listing for this head, just like a scoped job's.
fn check_rerun_workflow(check: &Check) -> Option<u64> {
    if check.job.is_none() && check.conclusion == Conclusion::Cancelled {
        return check.workflow_run.map(|run| run.id);
    }
    scoped_workflow_run(check)
}

fn replaces_workflow(check: &Check, old: WorkflowRun) -> bool {
    check
        .workflow_run
        .is_some_and(|run| run.workflow_id == old.workflow_id && run.id != old.id)
}

fn same_workflow_check(check: &Check, expected: &Check) -> bool {
    check.name == expected.name && scoped_workflow_run(check) == scoped_workflow_run(expected)
}
