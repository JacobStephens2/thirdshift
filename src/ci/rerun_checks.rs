//! What a Check re-run or an Abandoned job re-run has seen across polls.
//!
//! One listing cannot tell a job still waiting to start from an attempt that
//! disappeared. [`RerunChecks`] keeps the history that can: the failures a
//! Repair saw, workflow runs already superseded by a newer run of the same
//! workflow, the attempts listed when the request was made, the workflow runs
//! GitHub accepted, and which fresh attempts have been seen. Each polling
//! phase hands it every successful listing through one operation and gets
//! back only what that listing proves.

use std::collections::HashSet;

use anyhow::{Result, ensure};

use super::{
    FailedChecks, Reading, check_rerun_workflow, checks_disappeared, is_failed, jobs_of, reading,
    replaces_workflow, same_check_origin, same_workflow_check,
};
use crate::github::{Check, WorkflowRun};

/// Known failed checks during a Check re-run or a re-run of Abandoned jobs.
/// Requested jobs may be absent until their new attempts first appear;
/// afterwards those attempts must stay listed.
pub(super) struct RerunChecks {
    /// The branch's own and Inherited failures, then failed jobs first seen
    /// in a replacement workflow run.
    checks: Vec<Check>,
    own_workflows: Vec<WorkflowRun>,
    /// Workflow runs that a fresh observation has already superseded.
    replaced: Vec<WorkflowRun>,
    /// When set, settlement learns replacement workflow runs before it
    /// requires known checks to stay listed. A failure that was not accepted
    /// for re-run stays listed only from the same origin either way.
    require_check_identity: bool,
    /// Check runs listed before the request, and those of the failures.
    previous_attempt: Vec<u64>,
    /// Workflow runs GitHub accepted a re-run of.
    accepted: Vec<u64>,
    /// Indices into `checks` whose replacements have appeared, including
    /// during the start grace. Losing one afterwards cannot establish green.
    observed: HashSet<usize>,
    /// Whether GitHub accepted every workflow run asked for, none refused.
    all_accepted: bool,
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
    pub(super) fn observing(failed: &FailedChecks) -> Self {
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
            require_check_identity: false,
            previous_attempt: Vec::new(),
            accepted: Vec::new(),
            observed: HashSet::new(),
            all_accepted: false,
        }
    }

    /// For reassessing an unchanged head before any request: each failure
    /// must stay listed with its origin, and settlement learns replacements.
    pub(super) fn reassessing(failed: &FailedChecks) -> Self {
        Self {
            require_check_identity: true,
            ..Self::observing(failed)
        }
    }

    /// Keep following the workflow runs a reassessment saw superseded.
    pub(super) fn following(mut self, replaced: Vec<WorkflowRun>) -> Self {
        self.replaced = replaced;
        self
    }

    /// The workflow runs this observation saw superseded, to carry forward.
    pub(super) fn into_replaced(self) -> Vec<WorkflowRun> {
        self.replaced
    }

    /// Whether `check` belongs to a newer run of a superseded workflow.
    pub(super) fn is_replacement(&self, check: &Check) -> bool {
        self.replaced
            .iter()
            .any(|old| replaces_workflow(check, *old))
    }

    /// Whether `check`'s workflow run has been superseded.
    pub(super) fn is_superseded(&self, check: &Check) -> bool {
        check
            .workflow_run
            .is_some_and(|run| self.replaced.contains(&run))
    }

    /// Before a request: learn replacements and failed replacement jobs from
    /// `checks`, then return how many replacement checks are still pending.
    /// Fails if a replacement seen before has disappeared.
    pub(super) fn before_request(&mut self, checks: &[Check], sha: &str) -> Result<usize> {
        self.remember_replacements(checks);
        self.require_replacements(checks, sha)?;
        Ok(checks
            .iter()
            .filter(|check| reading(check) == Reading::Pending && self.is_replacement(check))
            .count())
    }

    /// Record the request: the attempts listed in `before`, the final
    /// pre-request listing, and the workflow runs GitHub `accepted` of those
    /// it was `asked` for.
    pub(super) fn record_request(&mut self, before: &[Check], asked: &[u64], accepted: Vec<u64>) {
        self.previous_attempt = jobs_of(before)
            .chain(self.checks.iter().filter_map(|check| check.job))
            .map(|job| job.check_run)
            .collect();
        // GitHub re-runs every failed job of a workflow run, so an Inherited
        // failure that shares one with the branch's own gets a new attempt too.
        self.all_accepted = asked.iter().all(|run| accepted.contains(run));
        self.accepted = accepted;
    }

    /// Whether GitHub accepted any requested workflow run.
    pub(super) fn any_accepted(&self) -> bool {
        !self.accepted.is_empty()
    }

    /// Whether GitHub accepted every workflow run it was asked for.
    pub(super) fn all_accepted(&self) -> bool {
        self.all_accepted
    }

    /// During the start grace: remember the fresh attempts in `checks`, and
    /// return whether this listing shows one, or a qualifying replacement,
    /// for every accepted workflow run. Replacements are not learned here.
    pub(super) fn during_start_grace(&mut self, checks: &[Check], sha: &str) -> Result<bool> {
        self.require_replacements(checks, sha)?;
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
    /// accepted jobs still awaiting new attempts. Under identity-sensitive
    /// reassessment, replacements are learned from `checks` first.
    pub(super) fn settling(&mut self, checks: &[Check], sha: &str) -> Result<Awaiting> {
        if self.require_check_identity {
            self.remember_replacements(checks);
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
        // A replacement can list a failed job while other jobs are pending.
        // Keep that failure as evidence even if a later poll omits the job.
        for check in checks {
            if is_failed(check)
                && self.is_replacement(check)
                && !self
                    .checks
                    .iter()
                    .any(|known| known.name == check.name && same_check_origin(known, check))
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
        checks.iter().any(|check| {
            check.name == expected.name
                && if self.is_accepted(expected) {
                    same_workflow_check(check, expected) && !self.is_previous_attempt(check)
                } else {
                    // A failure GitHub did not accept for re-run is still
                    // listed only from the same origin. A same-named result
                    // from elsewhere cannot clear it.
                    same_check_origin(check, expected)
                }
        })
    }
}
