//! Interpret one ordered listing of check runs and commit statuses.
use crate::config::SignOffHold;
use crate::github::{Check, Conclusion};

/// What a check's conclusion means for CI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    Pending,
    Passed,
    Failed,
}

/// One successful read. A pending listing can already contain failures.
pub(crate) struct Listing<'a> {
    checks: &'a [Check],
    running: usize,
    failed: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    Empty,
    Pending {
        running: usize,
    },
    Passed,
    /// All checks have settled and at least one failed.
    Red,
}

impl<'a> Listing<'a> {
    pub(crate) fn new(checks: &'a [Check]) -> Self {
        let mut running = 0;
        let mut failed = Vec::new();
        for (index, check) in checks.iter().enumerate() {
            match reading(check) {
                Reading::Pending => running += 1,
                Reading::Passed => {}
                Reading::Failed => failed.push(index),
            }
        }
        Self {
            checks,
            running,
            failed,
        }
    }

    pub(crate) fn state(&self) -> State {
        if self.checks.is_empty() {
            State::Empty
        } else if self.running > 0 {
            State::Pending {
                running: self.running,
            }
        } else if self.has_failures() {
            State::Red
        } else {
            State::Passed
        }
    }

    pub(crate) fn has_failures(&self) -> bool {
        !self.failed.is_empty()
    }

    pub(super) fn failures(&self) -> Vec<Check> {
        self.failed
            .iter()
            .map(|&index| self.checks[index].clone())
            .collect()
    }

    /// The caller still verifies the label on the checked head.
    pub(crate) fn only_sign_off_is_red(&self, hold: &SignOffHold) -> bool {
        self.state() == State::Red && self.failed.len() == 1 && self.sign_off_check(hold).is_some()
    }

    /// CI watch can recognize one held check alongside other failures.
    pub(super) fn sign_off_check(&self, hold: &SignOffHold) -> Option<usize> {
        let mut candidates = self
            .failed
            .iter()
            .copied()
            .filter(|&index| self.checks[index].name == hold.check);
        let index = candidates.next()?;
        candidates.next().is_none().then_some(index)
    }

    /// Base branch maintenance defers while anything is running. Once settled,
    /// it owns every failure, including a failed tip push missing from the list.
    pub(crate) fn base_failures(&self, failed_push: Option<(u64, &str)>) -> Option<Vec<Check>> {
        if self.running > 0 {
            return None;
        }
        let mut failures = self.failures();
        if let Some((id, url)) = failed_push
            && !failures.iter().any(|check| {
                let workflow = check
                    .workflow_run
                    .map(|run| run.id)
                    .or_else(|| check.job.map(|job| job.workflow_run));
                workflow == Some(id)
            })
        {
            failures.push(Check {
                name: "push workflow".into(),
                conclusion: Conclusion::Failure,
                url: Some(url.into()),
                job: None,
                workflow_run: None,
            });
        }
        Some(failures)
    }
}

/// Interpret a check consistently for selection and CI watch.
pub(super) fn reading(check: &Check) -> Reading {
    match &check.conclusion {
        Conclusion::Unfinished | Conclusion::Pending => Reading::Pending,
        Conclusion::Success | Conclusion::Neutral | Conclusion::Skipped => Reading::Passed,
        Conclusion::Failure
        | Conclusion::Cancelled
        | Conclusion::TimedOut
        | Conclusion::ActionRequired
        | Conclusion::Stale
        | Conclusion::StartupFailure
        | Conclusion::Error
        | Conclusion::Unrecognised(_) => Reading::Failed,
    }
}

pub(super) fn is_failed(check: &Check) -> bool {
    reading(check) == Reading::Failed
}
