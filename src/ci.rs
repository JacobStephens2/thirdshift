//! Watching CI on the Issue branch's head commit.
//!
//! What it reads of GitHub and asks of it, how it waits, and its progress
//! lines all go through [`Outside`]: [`OnGitHub`] does each through `gh`, the
//! poll module and the progress lines; `InMemory`, in tests, from a script,
//! recording each re-run request and progress line.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use crate::config::SignOffHold;
use crate::github::{ActionsJob, Check, Conclusion, GitHub, JobRun, WorkflowRun};
use crate::issue::IssueUrl;
use crate::poll;
use crate::process::Interruption;
use crate::progress;

/// How CI on a commit ended.
pub enum Ci {
    /// No check or status appeared within the grace period: no CI, which
    /// counts as passing.
    Absent,
    Passed,
    SignOffHold(SignOffHold),
    /// Only cancelled checks were red, and origin now has a different head.
    Superseded,
    /// Red, with the checks that failed.
    Failed(FailedChecks),
}

impl Ci {
    /// Whether it is red on a check that is the branch's own to fix.
    fn has_own_failures(&self) -> bool {
        matches!(self, Ci::Failed(failed) if !failed.own.is_empty())
    }
}

/// The checks that failed on a commit, at least one, split by whether the
/// branch is the one to fix them.
pub struct FailedChecks {
    /// The branch's own failures, for a CI-fix Repair.
    pub own: Vec<Check>,
    /// Inherited failures: checks that also failed on the Base branch commit,
    /// as did every check there of the same name.
    pub inherited: Vec<Check>,
    /// Where the Inherited failures fail on the Base branch commit: its own
    /// checks of those names, with their URLs there. Every one failed there
    /// and shares its name with an Inherited failure; empty exactly when
    /// `inherited` is.
    pub on_base: Vec<Check>,
}

impl FailedChecks {
    /// Whether the branch's own failures, at least one, are all Abandoned
    /// jobs, whatever the Inherited failures are.
    fn own_failures_all_abandoned(&self) -> bool {
        !self.own.is_empty()
            && self
                .own
                .iter()
                .all(|check| check.job.is_some_and(|job| job.abandoned))
    }
}

/// What CI watch does with a configured Sign-off hold when a CI-fix Repair
/// leaves the head unchanged.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UnchangedRepair {
    /// Reassess the head before any Check re-run, as Delivery does.
    Reassess,
    /// Keep the ordinary Check re-run, against the Base checks the Repair
    /// saw, unless the hold can now apply to this head, as Review does.
    RerunUnlessHeld,
}

/// CI watch for one issue's complete Delivery. A new Delivery, including a
/// Continuation, starts a new watch; rounds, Base fixes and refused
/// Self-merges keep this one and its full-head re-run allowances.
pub struct Watch<'a> {
    issue: &'a IssueUrl,
    sign_off_hold: Option<&'a SignOffHold>,
    unchanged_repair: UnchangedRepair,
    // The verified check must remain observable on this head, even when
    // the label is withdrawn or the check stops failing.
    observed_hold: Option<(String, Check)>,
    handed_to_repair: Option<(String, FailedChecks)>,
    consumed: HashSet<String>,
    abandoned_jobs_rerun: HashSet<String>,
    recovery_baseline_seconds: u64,
    resume_cutoff: Option<Instant>,
}

impl<'a> Watch<'a> {
    pub fn new(issue: &'a IssueUrl) -> Self {
        Self {
            issue,
            sign_off_hold: None,
            unchanged_repair: UnchangedRepair::Reassess,
            observed_hold: None,
            handed_to_repair: None,
            consumed: HashSet::new(),
            abandoned_jobs_rerun: HashSet::new(),
            recovery_baseline_seconds: 0,
            resume_cutoff: None,
        }
    }

    pub fn with_sign_off_hold(mut self, hold: Option<&'a SignOffHold>) -> Self {
        self.sign_off_hold = hold;
        self
    }

    pub fn for_review(issue: &'a IssueUrl, hold: Option<&'a SignOffHold>) -> Self {
        Self {
            unchanged_repair: UnchangedRepair::RerunUnlessHeld,
            ..Self::new(issue).with_sign_off_hold(hold)
        }
    }

    /// Record the full head and failed checks handed to a CI-fix Repair,
    /// only after the session and its pull request postcheck succeeded.
    /// Keep them until assessment, after the next successful Base merge,
    /// even if conflict Repairs intervene.
    pub fn after_repair(&mut self, head: String, failed: FailedChecks) {
        self.handed_to_repair = Some((head, failed));
    }

    /// Observe CI against this assessment's selected Base commit, including
    /// eligible Abandoned job re-runs and Check re-runs. With no Base commit
    /// every failure is the branch's own. An unchanged CI-fix Repair head
    /// consumes its Check re-run before requesting it, unless a moved origin
    /// superseded its cancellations; later own failures on that head fail as
    /// the same Declined CI fix. Other heads are observed afresh.
    /// `actionable` is borrowed only for this assessment and gates each check
    /// observation once, and every re-run immediately before requesting it.
    /// With a label, it returns the head only when the PR carries that label.
    pub fn assess(
        &mut self,
        head: &str,
        base_commit: Option<&str>,
        actionable: &mut dyn FnMut(Option<&str>) -> Result<Option<String>>,
        head_moved: &mut dyn FnMut(&str) -> Result<bool>,
    ) -> Result<Ci> {
        self.assess_through(
            &mut OnGitHub {
                issue: self.issue,
                actionable,
                head_moved,
            },
            head,
            base_commit,
        )
    }

    fn assess_through(
        &mut self,
        outside: &mut impl Outside,
        head: &str,
        base_commit: Option<&str>,
    ) -> Result<Ci> {
        self.recovery_baseline_seconds = outside.suspension().0;
        self.resume_cutoff = None;
        if let Some((observed_head, _)) = &self.observed_hold
            && observed_head != head
        {
            self.observed_hold = None;
        }
        let mut unchanged = self
            .handed_to_repair
            .take()
            .filter(|(handed, _)| handed == head);
        let mut replaced = Vec::new();
        // A push can supersede cancellations, and a label can change after
        // the Repair started without a new head. Reassess before a re-run.
        if let Some((_, failed)) = &unchanged
            && (self.reassess_after_repair_for_hold(outside, head, failed)?
                || outside.head_moved(head)?)
        {
            // An unchanged head still owes results for the failures the
            // Repair saw. Refreshing the label cannot excuse a missing check.
            let mut expected = self.sign_off_hold.map(|_| RerunChecks {
                require_check_identity: true,
                base_checks_before_repair: (self.unchanged_repair
                    == UnchangedRepair::RerunUnlessHeld)
                    .then_some(failed.on_base.as_slice()),
                ..RerunChecks::observing(failed)
            });
            match self.watch_to_end(outside, head, base_commit, expected.as_mut())? {
                Ci::Failed(failed) if !failed.own.is_empty() => {
                    if let Some(expected) = expected {
                        replaced = expected.replaced;
                    }
                    unchanged = Some((head.to_string(), failed));
                }
                ci @ (Ci::Absent
                | Ci::Passed
                | Ci::SignOffHold(_)
                | Ci::Superseded
                | Ci::Failed(_)) => {
                    return Ok(ci);
                }
            }
        }
        let ci = match unchanged {
            Some((_, failed)) if self.consumed.insert(head.to_string()) => {
                self.rerun_through(outside, head, base_commit, &failed, replaced)?
            }
            _ => {
                let watched = self.watch_through(outside, head, base_commit)?;
                Some(self.rerun_abandoned_jobs_once(outside, head, base_commit, watched)?)
            }
        };
        match ci {
            Some(ci) if !(self.consumed.contains(head) && ci.has_own_failures()) => Ok(ci),
            _ => bail!(
                "CI red on {} and the Repair found nothing to fix on the branch",
                short(head)
            ),
        }
    }

    fn reassess_after_repair_for_hold(
        &mut self,
        outside: &mut impl Outside,
        head: &str,
        failed: &FailedChecks,
    ) -> Result<bool> {
        let Some(hold) = self.sign_off_hold else {
            return Ok(false);
        };
        if self.unchanged_repair == UnchangedRepair::Reassess {
            return Ok(true);
        }
        if outside.labelled_head(&hold.label)?.as_deref() != Some(head) {
            return Ok(false);
        }
        if self.observed_hold.is_some()
            || failed
                .own
                .iter()
                .chain(&failed.inherited)
                .any(|check| check.name == hold.check)
        {
            return Ok(true);
        }
        Ok(sign_off_check(&self.read_checks(outside, head, None)?.checks, hold).is_some())
    }

    /// A refused or unseen Abandoned job re-run retains the original red
    /// assessment. Its separate allowance is spent before the request, and
    /// is never available after a Check re-run has been consumed.
    fn rerun_abandoned_jobs_once(
        &mut self,
        outside: &mut impl Outside,
        head: &str,
        base_commit: Option<&str>,
        ci: Ci,
    ) -> Result<Ci> {
        let Ci::Failed(failed) = &ci else {
            return Ok(ci);
        };
        if !failed.own_failures_all_abandoned()
            || self.consumed.contains(head)
            || !self.abandoned_jobs_rerun.insert(head.to_string())
        {
            return Ok(ci);
        }
        Ok(self
            .rerun_abandoned_through(outside, head, base_commit, failed)?
            .unwrap_or(ci))
    }

    fn recognize_sign_off_hold(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        checks: &[Check],
    ) -> Result<Option<(usize, SignOffHold)>> {
        let Some(hold) = self.sign_off_hold else {
            return Ok(None);
        };
        let Some(index) = sign_off_check(checks, hold) else {
            return Ok(None);
        };
        if outside.labelled_head(&hold.label)?.as_deref() != Some(sha) {
            return Ok(None);
        }
        self.observed_hold = Some((sha.to_owned(), checks[index].clone()));
        Ok(Some((index, hold.clone())))
    }

    fn read_checks(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        phase_deadline: Option<Instant>,
    ) -> Result<CheckObservation> {
        let observation = retry_check_read(
            outside,
            sha,
            |outside, cutoff| outside.checks_on(sha, cutoff),
            Outside::now,
            |outside| {
                self.sample_resume(outside);
                self.resume_cutoff
                    .filter(|cutoff| outside.now() < *cutoff)
                    .map(|cutoff| phase_deadline.map_or(cutoff, |phase| phase.min(cutoff)))
            },
            |outside, message, delay| {
                outside.step(message);
                outside.retry_pause(delay)
            },
        )?;
        // Date the window even when this observation succeeded so a later
        // unrelated outage cannot start recovery for an old suspension.
        self.sample_resume(outside);
        if let Some((held_head, held)) = &self.observed_hold
            && held_head == sha
        {
            ensure!(
                observation
                    .checks
                    .iter()
                    .any(|check| check.name == held.name && same_check_origin(check, held)),
                "CI checks disappeared on {}; cannot verify CI (Sign-off hold check {:?})",
                short(sha),
                held.name,
            );
        }
        Ok(observation)
    }
    fn sample_resume(&mut self, outside: &mut impl Outside) {
        let now = outside.now();
        let (suspended, since_resume) = outside.suspension();
        if suspended > self.recovery_baseline_seconds {
            self.recovery_baseline_seconds = suspended;
            self.resume_cutoff =
                since_resume.map(|age| now + outside.grace_period().saturating_sub(age));
        }
    }
}

/// The checks together with the PR head seen by their actionability gate.
/// Keeping the observation intact lets either change reset a pending wait.
#[derive(PartialEq, Eq)]
struct CheckObservation {
    head: Option<String>,
    checks: Vec<Check>,
}

/// What the CI watch reads of GitHub and asks of it, how it waits, and
/// where its progress lines go.
trait Outside {
    /// Observe the checks and statuses on the commit `sha`, with the
    /// post-resume cutoff when one applies.
    fn checks_on(&mut self, sha: &str, cutoff: Option<Instant>) -> Result<CheckObservation>;
    /// The full head from a fresh actionable PR observation carrying `label`.
    fn labelled_head(&mut self, label: &str) -> Result<Option<String>>;
    /// Whether the Issue branch on origin no longer points at `sha`.
    fn head_moved(&mut self, sha: &str) -> Result<bool>;
    /// The GitHub Actions job whose check run is `check_run`, with its
    /// steps, or why it could not be read. Fails only if the Run is not to
    /// go on.
    fn job_run(&mut self, check_run: u64) -> Result<Result<JobRun>>;
    /// Ask GitHub to re-run the failed jobs of the workflow run
    /// `workflow_run`.
    fn rerun_failed_jobs(&mut self, workflow_run: u64) -> Result<()>;
    /// Wait one poll interval. Fails with `interrupted` as soon as the Run
    /// is interrupted.
    fn pause(&mut self, delay: Duration) -> Result<()>;
    /// Wait a check-read retry delay, interruptibly, without polling CI.
    fn retry_pause(&mut self, delay: Duration) -> Result<()>;
    fn now(&mut self) -> Instant;
    fn grace_period(&self) -> Duration;
    /// Sample cumulative Suspended time and the age of the most recent resume.
    fn suspension(&mut self) -> (u64, Option<Duration>);
    fn start_grace(&mut self) -> (Duration, Instant) {
        let grace = self.grace_period();
        (grace, self.now() + grace)
    }
    /// Hand on the progress line `line`.
    fn step(&mut self, line: String);
}

/// GitHub through `gh`, for `issue`'s repository, with the poll module's
/// interval and grace period.
struct OnGitHub<'a> {
    issue: &'a IssueUrl,
    actionable: &'a mut dyn FnMut(Option<&str>) -> Result<Option<String>>,
    head_moved: &'a mut dyn FnMut(&str) -> Result<bool>,
}

impl Outside for OnGitHub<'_> {
    fn checks_on(&mut self, sha: &str, cutoff: Option<Instant>) -> Result<CheckObservation> {
        let mut observe = || {
            let head = (self.actionable)(None)?;
            let checks = GitHub::new().checks_on(self.issue, sha)?;
            Ok(CheckObservation { head, checks })
        };
        match cutoff {
            Some(cutoff) => crate::github::check_read_before(cutoff, observe),
            None => observe(),
        }
    }

    fn labelled_head(&mut self, label: &str) -> Result<Option<String>> {
        (self.actionable)(Some(label))
    }

    fn job_run(&mut self, check_run: u64) -> Result<Result<JobRun>> {
        let job_run = GitHub::new().job_run(self.issue, check_run);
        Interruption::Ordinary.check()?;
        Ok(job_run)
    }

    fn head_moved(&mut self, sha: &str) -> Result<bool> {
        (self.head_moved)(sha)
    }

    fn rerun_failed_jobs(&mut self, workflow_run: u64) -> Result<()> {
        (self.actionable)(None)?;
        GitHub::new().rerun_failed_jobs(self.issue, workflow_run)
    }

    fn pause(&mut self, delay: Duration) -> Result<()> {
        poll::sleep(delay)
    }

    fn retry_pause(&mut self, delay: Duration) -> Result<()> {
        poll::sleep(delay)
    }

    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn grace_period(&self) -> Duration {
        poll::grace_period()
    }

    fn suspension(&mut self) -> (u64, Option<Duration>) {
        crate::logs::suspension()
    }

    fn step(&mut self, line: String) {
        progress::step(line);
    }
}

/// Read the settled checks for a Fix's existing head, with CI watch's retry
/// policy and without starting a watch or re-running jobs.
pub(crate) fn checks_with_retry(issue: &IssueUrl, sha: &str) -> Result<Vec<Check>> {
    let mut github = GitHub::new();
    retry_check_read(
        &mut github,
        sha,
        |github, _| github.checks_on(issue, sha),
        |_| Instant::now(),
        |_| None,
        |_, message, delay| {
            progress::step(message);
            poll::sleep(delay)
        },
    )
}

/// Retry the whole observation on the same full commit. Only transient errors
/// retry, normally with three attempts. A suspension can provide extra attempts
/// when `start_recovery` returns a deadline for the remaining observations.
fn retry_check_read<C, T>(
    context: &mut C,
    sha: &str,
    mut observe: impl FnMut(&mut C, Option<Instant>) -> Result<T>,
    mut now: impl FnMut(&mut C) -> Instant,
    mut start_recovery: impl FnMut(&mut C) -> Option<Instant>,
    mut pause: impl FnMut(&mut C, String, Duration) -> Result<()>,
) -> Result<T> {
    let expired = |error: anyhow::Error| {
        Err(error).with_context(|| format!("CI check read on {sha} exhausted post-resume recovery"))
    };
    let mut failures = Vec::new();
    let mut attempt = 1;
    let mut recovery: Option<(Instant, anyhow::Error)> = None;
    loop {
        let cutoff = recovery.as_ref().map(|(cutoff, _)| *cutoff);
        let error = match observe(context, cutoff) {
            Ok(checks) => return Ok(checks),
            Err(error) if error.is::<crate::process::TimedOut>() => {
                return match recovery {
                    Some((_, cause)) => expired(cause),
                    None => Err(error),
                };
            }
            Err(error) => error,
        };
        if !crate::github::check_read_is_transient(&error) {
            return Err(error);
        }
        let delay = Duration::from_secs(attempt.min(2));
        if let Some(cutoff) = cutoff.or_else(|| start_recovery(context)) {
            let remaining = cutoff.saturating_duration_since(now(context));
            if !remaining.is_zero() {
                let wait = if delay < remaining {
                    format!("retrying in {:.1}s", delay.as_secs_f64())
                } else {
                    "waiting for the recovery cutoff".to_owned()
                };
                let message = format!(
                    "CI check read on {} failed after host suspension: {error:#}; {wait} ({:.1}s left for recovery)",
                    short(sha),
                    remaining.as_secs_f64(),
                );
                pause(context, message, delay.min(remaining))?;
            }
            if now(context) >= cutoff {
                return expired(error);
            }
            recovery = Some((cutoff, error));
        } else {
            if attempt == 3 {
                return Err(error).with_context(|| {
                    format!(
                        "CI check read on {sha} exhausted 3 attempts; earlier failures: {}",
                        failures.join("; ")
                    )
                });
            }
            failures.push(format!("attempt {attempt}: {error:#}"));
            pause(
                context,
                format!(
                    "CI check read on {} failed (attempt {attempt}/3): {error:#}; retrying in {}s",
                    short(sha),
                    delay.as_secs()
                ),
                delay,
            )?;
        }
        attempt += 1;
    }
}

impl Watch<'_> {
    /// Wait for checks to appear, then observe them to completion.
    fn watch_through(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        base_commit: Option<&str>,
    ) -> Result<Ci> {
        let (grace, deadline) = outside.start_grace();
        let short = short(sha);
        outside.step(format!(
            "waiting up to {}s for CI on {short}",
            grace.as_secs()
        ));
        let appeared = within(outside, deadline, |outside| {
            let observation = self.read_checks(outside, sha, Some(deadline))?;
            Ok(((!observation.checks.is_empty()).then_some(()), observation))
        })?;
        if appeared.is_none() {
            outside.step(format!(
                "no CI checks appeared on {short}; counting that as passing"
            ));
            return Ok(Ci::Absent);
        }
        self.watch_to_end(outside, sha, base_commit, None)
    }

    /// Request the Check re-run, observing fresh checks even after refusal.
    /// Successful requests require new attempts; non-Actions checks or unseen
    /// attempts return `None`, and read errors cannot establish green CI.
    fn rerun_through(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        base_commit: Option<&str>,
        failed: &FailedChecks,
        replaced: Vec<WorkflowRun>,
    ) -> Result<Option<Ci>> {
        let short = short(sha);
        let mut rerun_checks = RerunChecks {
            replaced,
            ..RerunChecks::observing(failed)
        };
        let before = self.checks_before_rerun(outside, sha, &mut rerun_checks)?;
        let ineligible = |check: &Check| check_rerun_workflow(check).is_none();
        let known_own = |check: &Check| {
            failed
                .own
                .iter()
                .any(|old| old.name == check.name && same_check_origin(old, check))
        };
        let mut blocked: Vec<_> = failed
            .own
            .iter()
            .filter(|check| {
                ineligible(check)
                    && !rerun_checks.has_replacement(check)
                    && !before
                        .iter()
                        .any(|listed| listed.name == check.name && same_check_origin(listed, check))
            })
            .collect();
        let unsupported: Vec<_> = before
            .iter()
            .filter(|check| is_failed(check) && ineligible(check))
            .collect();
        let held = if unsupported.is_empty() {
            None
        } else {
            self.recognize_sign_off_hold(outside, sha, &before)?
                .map(|(index, _)| &before[index])
        };
        let cancelled: Vec<_> = before
            .iter()
            .filter(|check| {
                check.conclusion == Conclusion::Cancelled
                    && !ineligible(check)
                    && rerun_checks.is_replacement(check)
            })
            .collect();
        let on_base = match base_commit {
            Some(base)
                if !cancelled.is_empty() || unsupported.iter().any(|check| !known_own(check)) =>
            {
                self.read_checks(outside, base, None)?.checks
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
        let mut targets: Vec<_> = failed
            .own
            .iter()
            .filter(|check| {
                !ineligible(check)
                    && !rerun_checks.is_replacement(check)
                    && !rerun_checks.has_replacement(check)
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
        self.request_reruns(outside, sha, &before, targets, &mut rerun_checks)?;
        if rerun_checks.requested.is_empty() {
            return self
                .watch_to_end(outside, sha, base_commit, Some(&mut rerun_checks))
                .map(Some);
        }
        self.watch_new_attempts(outside, sha, base_commit, &mut rerun_checks)
    }

    /// Follow replacements already visible before the request. Keep observing
    /// a replacement once seen, even if the next listing omits it.
    fn checks_before_rerun(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        rerun_checks: &mut RerunChecks<'_>,
    ) -> Result<Vec<Check>> {
        let mut waiting_line = poll::WaitingLine::new();
        until(outside, |outside| {
            let observation = self.read_checks(outside, sha, None)?;
            rerun_checks.remember_replacements(&observation.checks);
            rerun_checks.require_replacements(&observation.checks, sha)?;
            let pending = observation
                .checks
                .iter()
                .filter(|check| {
                    reading(check) == Reading::Pending && rerun_checks.is_replacement(check)
                })
                .count();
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

    /// Request the Abandoned job re-run with the Check re-run's attempt guard,
    /// returning `None` after any refusal or if no new attempt appears.
    fn rerun_abandoned_through(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        base_commit: Option<&str>,
        failed: &FailedChecks,
    ) -> Result<Option<Ci>> {
        let short = short(sha);
        let off_commit = failed
            .own
            .iter()
            .filter(|check| scoped_workflow_run(check).is_none());
        let off_commit = check_names(off_commit);
        if !off_commit.is_empty() {
            outside.step(format!(
                "the failed checks on {short} can't be re-run: no workflow run on {short} for: {off_commit}"
            ));
            return Ok(None);
        }
        let (lost, them) = match failed.own.len() {
            1 => ("its runner", "it"),
            _ => ("their runners", "them"),
        };
        outside.step(format!(
            "{} lost {lost} on {short}; re-running {them}",
            check_names(&failed.own),
        ));
        let before = self.read_checks(outside, sha, None)?.checks;
        let mut rerun_checks = RerunChecks::observing(failed);
        self.request_reruns(outside, sha, &before, &failed.own, &mut rerun_checks)?;
        if !rerun_checks.all_requested {
            return Ok(None);
        }
        self.watch_new_attempts(outside, sha, base_commit, &mut rerun_checks)
    }

    /// Ask GitHub to re-run the failed jobs of the selected workflow runs,
    /// stopping at the first refusal. Record the attempts the watch must see.
    fn request_reruns<'a>(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        before: &[Check],
        targets: impl IntoIterator<Item = &'a Check>,
        rerun_checks: &mut RerunChecks<'_>,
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
        rerun_checks.previous_attempt = jobs_of(before)
            .chain(rerun_checks.checks.iter().filter_map(|check| check.job))
            .map(|job| job.check_run)
            .collect();
        for workflow_run in &workflow_runs {
            if let Err(error) = outside.rerun_failed_jobs(*workflow_run) {
                outside.step(format!(
                    "the failed checks on {} were not re-run: {error:#}",
                    short(sha)
                ));
                break;
            }
            rerun_checks.requested.push(*workflow_run);
        }
        // GitHub re-runs every failed job of a workflow run, so an Inherited
        // failure that shares one with the branch's own gets a new attempt too.
        rerun_checks.all_requested = rerun_checks.requested.len() == workflow_runs.len();
        Ok(())
    }

    /// Wait up to the grace period for a new attempt in each requested workflow
    /// run on `sha`, then watch CI there to the end. Dependent jobs may get their
    /// new attempts later. Return `None`, told in a progress line, if a workflow
    /// run never starts.
    fn watch_new_attempts(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        base_commit: Option<&str>,
        rerun_checks: &mut RerunChecks<'_>,
    ) -> Result<Option<Ci>> {
        let (grace, deadline) = outside.start_grace();
        let new_attempt = within(outside, deadline, |outside| {
            let observation = self.read_checks(outside, sha, Some(deadline))?;
            rerun_checks.require_replacements(&observation.checks, sha)?;
            Ok((
                rerun_checks
                    .new_attempts_listed(&observation.checks)
                    .then_some(()),
                observation,
            ))
        })?;
        if new_attempt.is_none() {
            outside.step(format!(
                "no re-run appeared on {} within {}s",
                short(sha),
                grace.as_secs()
            ));
            return Ok(None);
        }
        self.watch_to_end(outside, sha, base_commit, Some(rerun_checks))
            .map(Some)
    }

    /// Watch once checks have appeared on `sha`, including a Check re-run
    /// whose unseen dependent jobs stay pending until their new attempts appear,
    /// or for a grace period once nothing else is running.
    fn watch_to_end(
        &mut self,
        outside: &mut impl Outside,
        sha: &str,
        base_commit: Option<&str>,
        mut rerun_checks: Option<&mut RerunChecks<'_>>,
    ) -> Result<Ci> {
        let short = short(sha);
        let mut waiting_line = poll::WaitingLine::new();
        // Set once only re-run jobs' new attempts are outstanding, with nothing
        // else running: they should follow soon after what they need finishes.
        let mut settle = None;
        let checks = until(outside, |outside| {
            let CheckObservation { head, checks } = self.read_checks(outside, sha, settle)?;
            if let Some(rerun) = rerun_checks.as_deref_mut() {
                if rerun.require_check_identity {
                    rerun.remember_replacements(&checks);
                }
                rerun.require_replacements(&checks, sha)?;
            }
            ensure!(
                !checks.is_empty()
                    && rerun_checks
                        .as_deref_mut()
                        .is_none_or(|rerun| rerun.listed_in(&checks)),
                "CI checks disappeared on {short}; cannot verify CI"
            );
            let running = checks
                .iter()
                .filter(|check| reading(check) == Reading::Pending)
                .count();
            let awaiting = rerun_checks.as_ref().map_or(Awaiting::default(), |rerun| {
                rerun.awaiting_attempts(&checks)
            });
            if running + awaiting.total() == 0 {
                return Ok((Some(checks), (head, Vec::new())));
            }
            if running > 0 {
                settle = None;
            } else if settle.is_none() {
                settle = Some(outside.start_grace().1);
            } else if settle.is_some_and(|deadline| outside.now() >= deadline) {
                // Old failed attempts now count as failed; an absent job cannot
                // establish green.
                ensure!(
                    awaiting.absent == 0,
                    "re-run checks never reappeared on {short}; cannot verify CI"
                );
                return Ok((Some(checks), (head, Vec::new())));
            }
            let pending = running + awaiting.old;
            if waiting_line.should_report((pending + awaiting.absent, checks.len())) {
                let absent = match awaiting.absent {
                    0 => String::new(),
                    absent => format!(", plus {absent} awaiting new attempts,"),
                };
                outside.step(format!(
                    "CI on {short}: {pending} still running{absent} out of {} checks listed so far",
                    checks.len()
                ));
            }
            Ok((None, (head, checks)))
        })?;
        let mut failed: Vec<Check> = checks.into_iter().filter(is_failed).collect();
        if failed.is_empty() {
            outside.step(format!("CI passed on {short}"));
            return Ok(Ci::Passed);
        }
        if failed
            .iter()
            .any(|check| check.conclusion == Conclusion::Cancelled)
            && outside.head_moved(sha)?
        {
            failed.retain(|check| check.conclusion != Conclusion::Cancelled);
            if failed.is_empty() {
                outside.step(format!("CI on {short} was superseded by a newer push"));
                return Ok(Ci::Superseded);
            }
        }
        if let Some((index, hold)) = self.recognize_sign_off_hold(outside, sha, &failed)? {
            failed.remove(index);
            if failed.is_empty() {
                return Ok(Ci::SignOffHold(hold));
            }
        }
        outside.step(format!("CI failed on {short}: {}", check_names(&failed)));
        let base_checks_before_repair = rerun_checks
            .as_ref()
            .and_then(|rerun| rerun.base_checks_before_repair);
        let on_base = match (base_checks_before_repair, base_commit) {
            (Some(checks), _) => checks.to_vec(),
            (None, Some(base_commit)) => self
                .read_checks(outside, base_commit, None)
                .map(|observation| observation.checks)
                .with_context(|| format!("CI red on {sha}:\n{}", check_list(&failed)))?,
            (None, None) => Vec::new(),
        };
        let mut failed = split(failed, on_base);
        mark_abandoned_jobs(outside, sha, &mut failed.own)?;
        Ok(Ci::Failed(failed))
    }
}

/// Known failed checks during a Check re-run or a re-run of Abandoned jobs.
/// Requested jobs may be absent until their new attempts first appear;
/// afterwards those attempts must stay listed.
struct RerunChecks<'a> {
    checks: Vec<Check>,
    own_workflows: Vec<WorkflowRun>,
    /// Workflow runs that a fresh observation has already superseded.
    replaced: Vec<WorkflowRun>,
    /// A fresh assessment before any request must still see the same
    /// checks. A same-named result from elsewhere cannot clear a failure.
    require_check_identity: bool,
    /// The Base checks the Repair saw, kept for the Check re-run instead of
    /// a fresh Base read, under [`UnchangedRepair::RerunUnlessHeld`].
    base_checks_before_repair: Option<&'a [Check]>,
    previous_attempt: Vec<u64>,
    requested: Vec<u64>,
    /// Indices into `checks` whose replacements have appeared, including
    /// during the start grace. Losing one afterwards cannot establish green.
    observed: HashSet<usize>,
    /// Whether every workflow run asked for was requested, none refused.
    all_requested: bool,
}

impl<'a> RerunChecks<'a> {
    fn observing(failed: &'a FailedChecks) -> Self {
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
            base_checks_before_repair: None,
            previous_attempt: Vec::new(),
            requested: Vec::new(),
            observed: HashSet::new(),
            all_requested: false,
        }
    }

    fn is_requested(&self, check: &Check) -> bool {
        check_rerun_workflow(check).is_some_and(|run| self.requested.contains(&run))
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

    fn is_replacement(&self, check: &Check) -> bool {
        self.replaced
            .iter()
            .any(|old| replaces_workflow(check, *old))
    }

    fn has_replacement(&self, check: &Check) -> bool {
        check
            .workflow_run
            .is_some_and(|run| self.replaced.contains(&run))
    }

    fn require_replacements(&self, checks: &[Check], sha: &str) -> Result<()> {
        ensure!(
            self.replaced
                .iter()
                .all(|old| checks.iter().any(|check| replaces_workflow(check, *old))),
            "CI checks disappeared on {}; cannot verify CI",
            short(sha)
        );
        Ok(())
    }

    fn new_attempts_listed(&mut self, checks: &[Check]) -> bool {
        self.observe(checks);
        self.requested.iter().all(|run| {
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
        })
    }

    fn listed_in(&mut self, checks: &[Check]) -> bool {
        self.observe(checks);
        self.checks.iter().enumerate().all(|(index, expected)| {
            self.check_is_listed(expected, checks)
                || (self.is_requested(expected) && !self.observed.contains(&index))
        })
    }

    fn observe(&mut self, checks: &[Check]) {
        for (index, expected) in self.checks.iter().enumerate() {
            if self.check_is_listed(expected, checks) {
                self.observed.insert(index);
            }
        }
    }

    /// How many requested failed jobs still await their new attempts on
    /// `checks`: old attempts still listed, and jobs absent from the listing.
    /// Either may last until the jobs a dependent job needs have finished.
    fn awaiting_attempts(&self, checks: &[Check]) -> Awaiting {
        let old = checks
            .iter()
            .filter(|check| {
                self.is_requested(check)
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
                self.is_requested(expected)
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
        if expected.job.is_none() && self.is_requested(expected) {
            return checks
                .iter()
                .any(|check| check.workflow_run == expected.workflow_run);
        }
        checks.iter().any(|check| {
            check.name == expected.name
                && if self.is_requested(expected) {
                    same_workflow_check(check, expected) && !self.is_previous_attempt(check)
                } else {
                    !(self.require_check_identity || self.is_replacement(expected))
                        || same_check_origin(check, expected)
                }
        })
    }
}

/// Requested failed jobs of a Check re-run whose new attempts are not yet
/// listed.
#[derive(Clone, Copy, Default)]
struct Awaiting {
    /// Listed with the attempt before the re-run.
    old: usize,
    /// Not listed at all, never yet replaced.
    absent: usize,
}

impl Awaiting {
    fn total(self) -> usize {
        self.old + self.absent
    }
}

/// Mark which of `own`, the branch's own failures on `sha`, are Abandoned
/// jobs. Only every one being abandoned changes anything, so nothing is read
/// unless each is a GitHub Actions job concluded `failure`, and reading stops
/// at the first that is not abandoned. A job whose steps cannot be read is
/// not one, told in a progress line, so that red CI is taken as it was.
fn mark_abandoned_jobs(outside: &mut impl Outside, sha: &str, own: &mut [Check]) -> Result<()> {
    let may_all_be_abandoned = own
        .iter()
        .all(|check| check.job.is_some() && check.conclusion == Conclusion::Failure);
    if !may_all_be_abandoned {
        return Ok(());
    }
    for check in own {
        let Some(job) = &mut check.job else {
            unreachable!("every own failure is a job")
        };
        match outside.job_run(job.check_run)? {
            Ok(job_run) => job.abandoned = is_abandoned(&job_run),
            Err(error) => outside.step(format!(
                "couldn't read the steps of {} on {}: {error:#}",
                check.name,
                short(sha)
            )),
        }
        if !job.abandoned {
            break;
        }
    }
    Ok(())
}

/// Ask `probe` every poll interval of `outside` until it answers `Some`, and
/// return the answer. Fails with `interrupted` as soon as the Run is
/// interrupted. Each probe returns its answer and the observed state that
/// resets the wait's backoff when it changes.
fn until<O: Outside, T, S: PartialEq>(
    outside: &mut O,
    mut probe: impl FnMut(&mut O) -> Result<(Option<T>, S)>,
) -> Result<T> {
    let mut backoff = poll::Backoff::new();
    loop {
        let (answer, state) = probe(outside)?;
        if let Some(answer) = answer {
            return Ok(answer);
        }
        let delay = backoff.observe(state, outside.now());
        outside.pause(delay)?;
    }
}

/// Like [`until`], but give up with `None` once `deadline`, a grace
/// period's, has passed.
fn within<O: Outside, T, S: PartialEq>(
    outside: &mut O,
    deadline: Instant,
    mut probe: impl FnMut(&mut O) -> Result<(Option<T>, S)>,
) -> Result<Option<T>> {
    until(outside, |outside| {
        let (answer, state) = probe(outside)?;
        let answer = match answer {
            Some(answer) => Some(Some(answer)),
            None if outside.now() >= deadline => Some(None),
            None => None,
        };
        Ok((answer, state))
    })
}

/// Split the checks `failed` on a commit into the branch's own and Inherited
/// failures, by name, against `on_base`, the checks on the Base branch
/// commit, none if no Base branch commit was given, and pick out the Base
/// branch's checks behind the Inherited failures. A failed check is inherited when every check of
/// its name on the Base branch commit failed, and there is at least one.
fn split(failed: Vec<Check>, on_base: Vec<Check>) -> FailedChecks {
    let (inherited, own): (Vec<Check>, Vec<Check>) = failed
        .into_iter()
        .partition(|check| failed_on_base(check, &on_base));
    let on_base = on_base
        .into_iter()
        .filter(|base| inherited.iter().any(|check| check.name == base.name))
        .collect();
    FailedChecks {
        own,
        inherited,
        on_base,
    }
}

fn failed_on_base(check: &Check, on_base: &[Check]) -> bool {
    let mut same_name = on_base.iter().filter(|base| base.name == check.name);
    // Checks sharing the name with only some of them failed there can't
    // be told apart, so the failure stays the branch's own.
    same_name.next().is_some_and(is_failed) && same_name.all(is_failed)
}

/// The names of `checks`, as in "test, lint".
pub fn check_names<'a>(checks: impl IntoIterator<Item = &'a Check>) -> String {
    let names: Vec<&str> = checks
        .into_iter()
        .map(|check| check.name.as_str())
        .collect();
    names.join(", ")
}

/// The GitHub Actions jobs among `checks`.
fn jobs_of(checks: &[Check]) -> impl Iterator<Item = ActionsJob> + '_ {
    checks.iter().filter_map(|check| check.job)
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

/// The backing workflow, or the result's URL for checks outside Actions.
fn same_check_origin(check: &Check, expected: &Check) -> bool {
    match (check.job, expected.job) {
        (Some(check), Some(expected)) => check.workflow_run == expected.workflow_run,
        (None, None) => {
            check.workflow_run == expected.workflow_run
                && (check.workflow_run.is_some() || check.url == expected.url)
        }
        (Some(_), None) | (None, Some(_)) => false,
    }
}

/// `checks` as a list, a line each: its name, and its URL if it has one.
pub fn check_list(checks: &[Check]) -> String {
    checks
        .iter()
        .map(|check| format!("- {}\n", check_with_url(check)))
        .collect()
}

/// `checks` as a pull request description list. GitHub closes an issue when a
/// pull request merged into the default branch says `fixes #1` or
/// `fixes owner/repo#1` in its description or in a commit message (any case,
/// optional colon). A check name or URL is chosen by whoever can post a status,
/// which is not permission to close issues. Session prompts keep [`check_list`]:
/// the repair still has to find the check.
pub fn description_check_list(checks: &[Check]) -> String {
    checks
        .iter()
        .map(|check| {
            let shown = break_closing_references(&flatten_published(&check_with_url(check)));
            format!("- {shown}\n")
        })
        .collect()
}

/// `checks` as the check-name portion of a pull request title. Every documented
/// merge-commit message includes the title, and [`GitHub::merge`] supplies no
/// subject of its own, so a closing reference here reaches the default branch
/// in the merge commit. Same break as [`description_check_list`].
pub fn title_check_names(checks: &[Check]) -> String {
    break_closing_references(&flatten_published(&check_names(checks)))
}

/// Drop line breaks and other controls so a check cannot escape its list item.
fn flatten_published(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control()
                || character == '\u{00a0}'
                || character == '\u{2028}'
                || character == '\u{2029}'
            {
                ' '
            } else {
                character
            }
        })
        .collect()
}

const CLOSING_KEYWORDS: &[&str] = &[
    "resolves", "resolved", "resolve", "closes", "closed", "close", "fixes", "fixed", "fix",
];

/// Put `\` before a `#` that would complete a GitHub closing reference.
fn break_closing_references(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        if let Some(hash) = closing_hash_at(text, index) {
            out.push_str(&text[index..hash]);
            out.push('\\');
            out.push('#');
            index = hash + 1;
            continue;
        }
        let character = text[index..].chars().next().unwrap();
        out.push(character);
        index += character.len_utf8();
    }
    out
}

fn closing_hash_at(text: &str, index: usize) -> Option<usize> {
    if index > 0
        && text[..index]
            .chars()
            .next_back()
            .unwrap()
            .is_ascii_alphanumeric()
    {
        return None;
    }
    let tail = &text[index..];
    let keyword_len = CLOSING_KEYWORDS.iter().find_map(|keyword| {
        let slice = tail.get(..keyword.len())?;
        let matched = slice.eq_ignore_ascii_case(keyword)
            && tail[keyword.len()..]
                .chars()
                .next()
                .is_none_or(|character| !character.is_ascii_alphanumeric());
        matched.then_some(keyword.len())
    })?;
    let mut cursor = index + keyword_len;
    let mut saw_space = false;
    while cursor < text.len() {
        let character = text[cursor..].chars().next().unwrap();
        if character.is_whitespace() || character == '\u{00a0}' {
            saw_space = true;
            cursor += character.len_utf8();
        } else {
            break;
        }
    }
    let mut saw_colon = false;
    if text[cursor..].starts_with(':') {
        saw_colon = true;
        cursor += 1;
        while cursor < text.len() {
            let character = text[cursor..].chars().next().unwrap();
            if character.is_whitespace() || character == '\u{00a0}' {
                cursor += character.len_utf8();
            } else {
                break;
            }
        }
    }
    if !saw_colon && !saw_space {
        return None;
    }
    reference_hash_at(text, cursor)
}

fn reference_hash_at(text: &str, cursor: usize) -> Option<usize> {
    let rest = &text[cursor..];
    if rest.starts_with('#') && rest[1..].chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Some(cursor);
    }
    let owner =
        rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))?;
    if owner == 0 || !rest[owner..].starts_with('/') {
        return None;
    }
    let repo_src = &rest[owner + 1..];
    let repo = repo_src
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
        .unwrap_or(repo_src.len());
    if repo == 0
        || !repo_src[repo..].starts_with('#')
        || !repo_src[repo + 1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(cursor + owner + 1 + repo)
}

/// The name of `check`, and its URL if it has one, as in `test: <url>`.
pub fn check_with_url(check: &Check) -> String {
    match &check.url {
        Some(url) => format!("{}: {url}", check.name),
        None => check.name.clone(),
    }
}

/// `sha` shortened to 7 characters, as in progress messages.
pub fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// What a check's conclusion means for CI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    Pending,
    Passed,
    Failed,
}

/// A settled red head is eligible for an unattended Fix run.
pub(crate) fn needs_repair(checks: &[Check]) -> bool {
    !has_pending(checks) && checks.iter().any(|check| reading(check) == Reading::Failed)
}

/// Whether the configured Sign-off hold accounts for all red CI once it settles.
/// The caller establishes that the PR carries the label on the checked head.
pub(crate) fn only_sign_off_is_red(checks: &[Check], hold: &SignOffHold) -> bool {
    sign_off_check(checks, hold).is_some_and(|held| {
        checks
            .iter()
            .enumerate()
            .all(|(index, check)| index == held || reading(check) == Reading::Passed)
    })
}

fn sign_off_check(checks: &[Check], hold: &SignOffHold) -> Option<usize> {
    let mut candidates = checks
        .iter()
        .enumerate()
        .filter(|(_, check)| check.name == hold.check && is_failed(check));
    let (index, _) = candidates.next()?;
    candidates.next().is_none().then_some(index)
}

pub(crate) fn has_pending(checks: &[Check]) -> bool {
    checks
        .iter()
        .any(|check| reading(check) == Reading::Pending)
}

/// Base branch maintenance owns every failed check, with no inheritance split.
pub(crate) fn base_failures(checks: Vec<Check>) -> Vec<Check> {
    checks.into_iter().filter(is_failed).collect()
}

/// Interpret a check consistently for selection and CI watch.
fn reading(check: &Check) -> Reading {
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

/// Whether `job` is an Abandoned job: GitHub ended it as a failure while
/// none of its steps failed and one had not completed, as when its runner is
/// lost. A fact GitHub reports, so no annotation or log text is read.
fn is_abandoned(job: &JobRun) -> bool {
    job.conclusion == Conclusion::Failure
        && !job.steps.contains(&Conclusion::Failure)
        && job.steps.contains(&Conclusion::Unfinished)
}

fn is_failed(check: &Check) -> bool {
    reading(check) == Reading::Failed
}

#[cfg(test)]
mod in_memory {
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    use anyhow::{Result, anyhow, bail};

    use super::{CheckObservation, Outside};
    use crate::github::{Check, Conclusion, JobRun};

    /// GitHub in memory: for each commit, a script of the check listings
    /// its reads take in turn, the last one repeating; the workflow runs
    /// whose re-run is refused; the pause an interrupt arrives on; and how
    /// many pauses a grace period lasts. Records the commits read, the
    /// re-run requests and the progress lines.
    pub struct InMemory {
        listings: Vec<(String, Vec<Vec<Check>>)>,
        labelled_heads: VecDeque<Option<(&'static str, &'static str)>>,
        refused: Vec<u64>,
        read_failures: Vec<(String, usize)>,
        read_errors: Vec<(String, usize, &'static str)>,
        interrupted_on: Option<usize>,
        grace: Duration,
        pauses: usize,
        clock_start: Instant,
        elapsed: Duration,
        suspended_seconds: u64,
        suspension: Option<(usize, Duration)>,
        resumed_at: Option<Duration>,
        unavailable_until: Option<Duration>,
        delayed_read: Option<(usize, Duration)>,
        job_runs: Vec<(u64, JobRun)>,
        failing_job_reads: Vec<u64>,
        head_moved: bool,
        /// The check run of each job read, in order.
        pub job_reads: Vec<u64>,
        /// The commit of each read, in order.
        pub reads: Vec<String>,
        /// The workflow run of each re-run request, refused ones included.
        pub reruns: Vec<u64>,
        /// Every progress line handed on.
        pub steps: Vec<String>,
        pub retry_delays: Vec<Duration>,
    }

    impl InMemory {
        /// No checks on any commit, with a grace period of sixty seconds.
        pub fn new() -> Self {
            InMemory {
                listings: Vec::new(),
                labelled_heads: VecDeque::new(),
                refused: Vec::new(),
                read_failures: Vec::new(),
                read_errors: Vec::new(),
                interrupted_on: None,
                grace: Duration::from_secs(60),
                pauses: 0,
                clock_start: Instant::now(),
                elapsed: Duration::ZERO,
                suspended_seconds: 0,
                suspension: None,
                resumed_at: None,
                unavailable_until: None,
                delayed_read: None,
                job_runs: Vec::new(),
                failing_job_reads: Vec::new(),
                head_moved: false,
                job_reads: Vec::new(),
                reads: Vec::new(),
                reruns: Vec::new(),
                steps: Vec::new(),
                retry_delays: Vec::new(),
            }
        }

        /// Script the reads of `sha` to take `listings` in turn.
        pub fn listing(mut self, sha: &str, listings: Vec<Vec<Check>>) -> Self {
            self.listings.push((sha.to_string(), listings));
            self
        }

        /// Script fresh PR observations as label and full head, with the last
        /// observation repeating. `None` means the label is absent.
        pub fn labelled_heads(
            mut self,
            observations: impl IntoIterator<Item = Option<(&'static str, &'static str)>>,
        ) -> Self {
            self.labelled_heads.extend(observations);
            self
        }

        pub fn moved_head(mut self) -> Self {
            self.head_moved = true;
            self
        }

        /// Return truncated JSON instead of the listing on this read (from 1).
        pub fn truncated_on(mut self, sha: &str, read: usize) -> Self {
            self.read_failures.push((sha.to_string(), read));
            self
        }

        /// Fail this read (from 1) with an unclassified error or interruption.
        pub fn error_on(mut self, sha: &str, read: usize, message: &'static str) -> Self {
            self.read_errors.push((sha.to_string(), read, message));
            self
        }

        /// Report the job whose check run is `check_run` as `job_run`. A job
        /// not scripted failed on a failed step.
        pub fn job_run(mut self, check_run: u64, job_run: JobRun) -> Self {
            self.job_runs.push((check_run, job_run));
            self
        }

        /// Fail each read of the job whose check run is `check_run`.
        pub fn job_read_failing(mut self, check_run: u64) -> Self {
            self.failing_job_reads.push(check_run);
            self
        }

        /// Refuse a re-run of `workflow_run`.
        pub fn refusing(mut self, workflow_run: u64) -> Self {
            self.refused.push(workflow_run);
            self
        }

        /// Interrupt the Run during pause `pause`, counted from 1.
        pub fn interrupted_on_pause(mut self, pause: usize) -> Self {
            self.interrupted_on = Some(pause);
            self
        }

        /// Suspend during a pause, and lose GitHub connectivity on resume.
        pub fn suspended_on_pause(mut self, pause: usize, outage: Duration) -> Self {
            self.suspension = Some((pause, outage));
            self
        }

        pub fn with_grace_period(mut self, grace: Duration) -> Self {
            self.grace = grace;
            self
        }

        pub fn delayed_on_read(mut self, read: usize, delay: Duration) -> Self {
            self.delayed_read = Some((read, delay));
            self
        }

        /// The reads made of `sha`.
        pub fn reads_of(&self, sha: &str) -> usize {
            self.reads.iter().filter(|read| *read == sha).count()
        }
    }

    impl Outside for InMemory {
        fn checks_on(&mut self, sha: &str, cutoff: Option<Instant>) -> Result<CheckObservation> {
            let read = self.reads_of(sha);
            self.reads.push(sha.to_string());
            if let Some((delayed_read, delay)) = self.delayed_read
                && read + 1 == delayed_read
            {
                let now = self.now();
                if let Some(cutoff) = cutoff.filter(|&cutoff| cutoff <= now + delay) {
                    self.elapsed += cutoff.saturating_duration_since(now);
                    return Err(crate::process::TimedOut.into());
                }
                self.elapsed += delay;
            }
            if self
                .unavailable_until
                .is_some_and(|until| self.elapsed < until)
            {
                return Err(crate::github::check_read_failure(
                    "net/http: TLS handshake timeout",
                ));
            }
            if let Some((_, _, message)) = self
                .read_errors
                .iter()
                .find(|(commit, attempt, _)| commit == sha && *attempt == read + 1)
            {
                bail!("{message}");
            }
            if self.read_failures.contains(&(sha.to_string(), read + 1)) {
                return Err(serde_json::from_str::<serde_json::Value>("{\"name\":")
                    .unwrap_err()
                    .into());
            }
            let listing = self
                .listings
                .iter()
                .find(|(commit, _)| commit == sha)
                .and_then(|(_, listings)| listings.get(read).or(listings.last()));
            Ok(CheckObservation {
                head: None,
                checks: listing.cloned().unwrap_or_default(),
            })
        }

        fn labelled_head(&mut self, label: &str) -> Result<Option<String>> {
            let observation = if self.labelled_heads.len() > 1 {
                self.labelled_heads.pop_front()
            } else {
                self.labelled_heads.front().copied()
            };
            Ok(observation
                .flatten()
                .filter(|(observed_label, _)| *observed_label == label)
                .map(|(_, head)| head.to_owned()))
        }

        fn job_run(&mut self, check_run: u64) -> Result<Result<JobRun>> {
            self.job_reads.push(check_run);
            if self.failing_job_reads.contains(&check_run) {
                return Ok(Err(anyhow!("gh: HTTP 403: Resource not accessible")));
            }
            let scripted = self.job_runs.iter().find(|(id, _)| *id == check_run);
            Ok(Ok(scripted.map_or_else(
                || JobRun {
                    conclusion: Conclusion::Failure,
                    steps: vec![Conclusion::Success, Conclusion::Failure],
                },
                |(_, job_run)| job_run.clone(),
            )))
        }

        fn head_moved(&mut self, _: &str) -> Result<bool> {
            Ok(self.head_moved)
        }

        fn rerun_failed_jobs(&mut self, workflow_run: u64) -> Result<()> {
            self.reruns.push(workflow_run);
            if self.refused.contains(&workflow_run) {
                bail!("gh: HTTP 403: workflow run {workflow_run} cannot be re-run");
            }
            Ok(())
        }

        fn pause(&mut self, delay: Duration) -> Result<()> {
            self.pauses += 1;
            if self.interrupted_on == Some(self.pauses) {
                bail!("interrupted");
            }
            self.elapsed += delay;
            if let Some((pause, outage)) = self.suspension
                && pause == self.pauses
            {
                self.suspended_seconds += 120;
                self.resumed_at = Some(self.elapsed);
                self.unavailable_until = Some(self.elapsed + outage);
            }
            Ok(())
        }

        fn retry_pause(&mut self, delay: Duration) -> Result<()> {
            self.retry_delays.push(delay);
            self.pause(delay)
        }

        fn now(&mut self) -> Instant {
            self.clock_start + self.elapsed
        }

        fn grace_period(&self) -> Duration {
            self.grace
        }

        fn suspension(&mut self) -> (u64, Option<Duration>) {
            (
                self.suspended_seconds,
                self.resumed_at.map(|then| self.elapsed - then),
            )
        }

        fn step(&mut self, line: String) {
            self.steps.push(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::in_memory::InMemory;
    use super::*;
    use crate::github::WorkflowRun;

    const HEAD: &str = "abcdef0123456789";
    const FULL_HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";
    const BASE: &str = "0123456789abcdef";
    const HOLD_CHECK: &str = "Visual sign-off";
    const HOLD_LABEL: &str = "needs-sign-off";
    const MISSING_HOLD: &str = r#"CI checks disappeared on abcdef0; cannot verify CI (Sign-off hold check "Visual sign-off")"#;

    fn watch_without_hold<'a>() -> Watch<'a> {
        static ISSUE: LazyLock<IssueUrl> =
            LazyLock::new(|| IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap());
        Watch::new(&ISSUE)
    }

    fn sign_off_hold() -> SignOffHold {
        SignOffHold {
            check: HOLD_CHECK.to_owned(),
            label: HOLD_LABEL.to_owned(),
        }
    }

    #[test]
    fn the_only_red_check_is_a_sign_off_hold_on_the_labelled_head() {
        let hold = sign_off_hold();
        let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
        let mut github = InMemory::new()
            .listing(HEAD, vec![vec![red(HOLD_CHECK), green("test")]])
            .labelled_heads([Some((HOLD_LABEL, HEAD))]);

        let ci = watch.assess_through(&mut github, HEAD, None).unwrap();

        let Ci::SignOffHold(observed) = ci else {
            panic!("expected a Sign-off hold on the labelled head");
        };
        assert_eq!(observed, hold);
        assert!(github.reruns.is_empty());
    }

    #[test]
    fn sign_off_needs_one_exactly_named_red_check_on_the_labelled_head() {
        let hold = sign_off_hold();
        for (checks, labelled_head) in [
            (vec![red(HOLD_CHECK)], None),
            (vec![red(HOLD_CHECK)], Some(("other-label", HEAD))),
            // A matching short SHA does not establish a matching head.
            (
                vec![red(HOLD_CHECK)],
                Some((HOLD_LABEL, "abcdef0123456780")),
            ),
            (vec![red("visual sign-off")], Some((HOLD_LABEL, HEAD))),
            (
                vec![job(red(HOLD_CHECK), 1, 800), job(red(HOLD_CHECK), 2, 900)],
                Some((HOLD_LABEL, HEAD)),
            ),
        ] {
            let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
            let mut github = InMemory::new()
                .listing(HEAD, vec![checks.clone()])
                .labelled_heads([labelled_head]);

            let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());

            assert!(
                failed.own == checks,
                "own failures: {:?}",
                listed(&failed.own)
            );
            assert!(github.reruns.is_empty());
        }
    }

    #[test]
    fn sign_off_is_excluded_from_repair_and_its_workflow_is_protected() {
        let hold = sign_off_hold();
        for held_workflow in [800, 900] {
            let held = job(red(HOLD_CHECK), 1, held_workflow);
            let before = vec![held.clone(), job(red("test"), 2, 900)];
            let mut listings = vec![before; 4];
            if held_workflow != 900 {
                let after = vec![held, job(green("test"), 3, 900)];
                listings.extend([after.clone(), after]);
            }
            let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
            let mut github = InMemory::new()
                .listing(HEAD, listings)
                .listing(BASE, vec![vec![red(HOLD_CHECK)]])
                .labelled_heads([Some((HOLD_LABEL, HEAD))]);

            let failed = failed_of(watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap());
            assert_eq!(listed(&failed.own), ["test: https://head/test"]);
            assert!(failed.inherited.is_empty());
            assert!(github.reruns.is_empty());

            watch.after_repair(HEAD.to_owned(), failed);
            let ci = watch.assess_through(&mut github, HEAD, Some(BASE));

            if held_workflow == 900 {
                let error = ci.err().expect("expected a Declined CI fix");
                assert_eq!(
                    error.to_string(),
                    "CI red on abcdef0 and the Repair found nothing to fix on the branch"
                );
                assert!(github.reruns.is_empty());
            } else {
                assert!(matches!(ci.unwrap(), Ci::SignOffHold(observed) if observed == hold));
                assert_eq!(github.reruns, [900]);
            }
        }
    }

    #[test]
    fn an_abandoned_job_can_be_rerun_alongside_a_sign_off_hold() {
        let hold = sign_off_hold();
        let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
        let held = job(red(HOLD_CHECK), 1, 800);
        let before = vec![held.clone(), job(red("test"), 2, 900)];
        let after = vec![held, job(green("test"), 3, 900)];
        let mut listings = vec![before; 3];
        listings.extend([after.clone(), after]);
        let mut github = InMemory::new()
            .listing(HEAD, listings)
            .labelled_heads([Some((HOLD_LABEL, HEAD))])
            .job_run(2, abandoned_job_run());

        let ci = watch.assess_through(&mut github, HEAD, None).unwrap();

        assert!(matches!(ci, Ci::SignOffHold(observed) if observed == hold));
        assert_eq!(github.reruns, [900]);
    }

    #[test]
    fn a_label_withdrawn_during_an_unchanged_repair_restores_ordinary_ci_handling() {
        let hold = sign_off_hold();
        let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
        let held = job(red(HOLD_CHECK), 1, 800);
        let before = vec![held.clone(), job(red("test"), 2, 900)];
        let repaired = vec![held, job(green("test"), 2, 900)];
        let after = vec![job(green(HOLD_CHECK), 3, 800), job(green("test"), 2, 900)];
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![before.clone(), before, repaired.clone(), repaired, after],
            )
            .labelled_heads([Some((HOLD_LABEL, HEAD)), None]);
        let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());
        assert_eq!(listed(&failed.own), ["test: https://head/test"]);
        watch.after_repair(HEAD.to_owned(), failed);

        let ci = watch.assess_through(&mut github, HEAD, None).unwrap();

        assert!(matches!(ci, Ci::Passed));
        assert_eq!(github.reruns, [800]);
    }

    #[test]
    fn a_hold_first_seen_in_the_pre_request_listing_protects_its_workflow() {
        let hold = sign_off_hold();
        let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
        let failing_job = job(red("test"), 2, 900);
        let mut listings = vec![vec![failing_job.clone()]; 3];
        listings.push(vec![failing_job, job(red(HOLD_CHECK), 1, 900)]);
        let mut github = InMemory::new()
            .listing(HEAD, listings)
            .labelled_heads([Some((HOLD_LABEL, HEAD))]);
        let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());
        watch.after_repair(HEAD.to_owned(), failed);

        let error = watch
            .assess_through(&mut github, HEAD, None)
            .err()
            .expect("expected a Declined CI fix");

        assert_eq!(
            error.to_string(),
            "CI red on abcdef0 and the Repair found nothing to fix on the branch"
        );
        assert!(github.reruns.is_empty());
    }

    #[test]
    fn a_withdrawn_label_cannot_excuse_missing_hold_evidence_during_a_rerun() {
        let hold = sign_off_hold();
        for (missing_from, listing, requested) in [
            ("pre-request", 3, [].as_slice()),
            ("new attempt", 4, [800, 900].as_slice()),
            ("completion", 5, [800, 900].as_slice()),
        ] {
            let before = vec![job(red(HOLD_CHECK), 1, 800), job(red("test"), 2, 900)];
            let after = vec![job(green(HOLD_CHECK), 3, 800), job(green("test"), 4, 900)];
            let mut listings = vec![before; 4];
            listings.extend([after.clone(), after]);
            listings[listing].remove(0);
            let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
            let mut github = InMemory::new()
                .listing(HEAD, listings)
                .labelled_heads([Some((HOLD_LABEL, HEAD)), None]);
            let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());
            watch.after_repair(HEAD.to_owned(), failed);

            let error = watch
                .assess_through(&mut github, HEAD, None)
                .err()
                .expect("a successful listing without the held check must fail");

            assert_eq!(error.to_string(), MISSING_HOLD, "{missing_from}");
            assert_eq!(github.reruns, requested, "{missing_from}");
            assert!(github.retry_delays.is_empty(), "{missing_from}");
        }
    }

    #[test]
    fn the_same_head_can_clear_a_hold_only_with_the_observed_check_origin() {
        let hold = sign_off_hold();
        for (held, passed, replacement) in [
            (
                job(red(HOLD_CHECK), 1, 800),
                job(green(HOLD_CHECK), 2, 800),
                job(green(HOLD_CHECK), 3, 900),
            ),
            (
                red(HOLD_CHECK),
                green(HOLD_CHECK),
                check(HOLD_CHECK, Conclusion::Success, "https://other/hold"),
            ),
        ] {
            let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
            let mut github = InMemory::new()
                .listing(
                    HEAD,
                    vec![
                        vec![held.clone()],
                        vec![held],
                        vec![passed.clone()],
                        vec![passed],
                        vec![green("test")],
                        vec![replacement],
                    ],
                )
                .labelled_heads([Some((HOLD_LABEL, HEAD)), None]);

            assert!(matches!(
                watch.assess_through(&mut github, HEAD, None).unwrap(),
                Ci::SignOffHold(_)
            ));
            assert!(matches!(
                watch.assess_through(&mut github, HEAD, None).unwrap(),
                Ci::Passed
            ));
            // The next assessment loses the hold at appearance. A later
            // assessment still needs the original check after that error.
            for _ in 0..2 {
                let error = watch
                    .assess_through(&mut github, HEAD, None)
                    .err()
                    .expect("expected the original hold check");
                assert_eq!(error.to_string(), MISSING_HOLD);
            }
            assert!(github.reruns.is_empty());
        }
    }

    #[test]
    fn a_different_assessed_head_discards_the_previous_hold_evidence() {
        let hold = sign_off_hold();
        let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![
                    vec![red(HOLD_CHECK)],
                    vec![red(HOLD_CHECK)],
                    vec![green("test")],
                ],
            )
            .listing(BASE, vec![vec![red("test")]])
            .labelled_heads([Some((HOLD_LABEL, HEAD))]);

        assert!(matches!(
            watch.assess_through(&mut github, HEAD, None).unwrap(),
            Ci::SignOffHold(_)
        ));
        // The old head is now the Base commit and lists an unrelated check.
        let failed = failed_of(watch.assess_through(&mut github, BASE, Some(HEAD)).unwrap());
        assert_eq!(listed(&failed.own), ["test: https://head/test"]);

        assert!(matches!(
            watch.assess_through(&mut github, HEAD, None).unwrap(),
            Ci::Passed
        ));
        assert!(github.reruns.is_empty());
    }

    #[test]
    fn a_dependent_job_absent_from_the_latest_attempt_stays_pending() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let before = vec![job(red("editors"), 11, 900), job(red("verified"), 12, 900)];
        // Actions jobs with default filter=latest omits verified until its
        // new attempt is created; it does not return verified's old failure.
        let running = vec![job(pending("editors"), 21, 900)];
        let mut github = InMemory::new().interrupted_on_pause(20).listing(
            HEAD,
            vec![
                before.clone(),
                running.clone(),
                running.clone(),
                running.clone(),
                running.clone(),
                running.clone(),
                running,
                vec![
                    job(green("editors"), 21, 900),
                    job(pending("verified"), 22, 900),
                ],
                vec![
                    job(green("editors"), 21, 900),
                    job(green("verified"), 22, 900),
                ],
            ],
        );
        let mut watch = Watch::new(&issue);
        watch.after_repair(
            HEAD.to_string(),
            FailedChecks {
                own: before,
                inherited: Vec::new(),
                on_base: Vec::new(),
            },
        );

        let ci = watch.assess_through(&mut github, HEAD, None);

        assert!(
            matches!(ci, Ok(Ci::Passed)),
            "a dependent job absent from the latest attempt must remain pending: {:?}; steps: {:?}",
            ci.err(),
            github.steps
        );
        assert_eq!(github.reruns, [900]);
        assert!(
            github.steps.contains(
                &"CI on abcdef0: 1 still running, plus 1 awaiting new attempts, out of 1 checks listed so far"
                    .to_string()
            ),
            "steps: {:?}",
            github.steps
        );
    }

    #[test]
    fn a_dependent_jobs_old_attempt_still_listed_a_grace_period_after_ci_settles_is_red() {
        let before = vec![job(red("editors"), 11, 900), job(red("verified"), 12, 900)];
        let mut github = InMemory::new().interrupted_on_pause(20).listing(
            HEAD,
            vec![
                before.clone(),
                // editors' new attempt fails; verified's old attempt stays listed.
                vec![job(red("editors"), 21, 900), job(red("verified"), 12, 900)],
            ],
        );
        let failed = FailedChecks {
            own: before,
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, None, &failed, Vec::new())
            .expect("the watch must end, not wait for verified forever");

        let failed = failed_of(ci.expect("a re-run to watch"));
        assert_eq!(
            listed(&failed.own),
            [
                "editors: https://head/editors",
                "verified: https://head/verified"
            ]
        );
        assert_eq!(github.reruns, [900]);
    }

    #[test]
    fn a_dependent_job_still_absent_a_grace_period_after_ci_settles_cannot_verify_ci() {
        let before = vec![job(red("editors"), 11, 900), job(red("verified"), 12, 900)];
        let mut github = InMemory::new().interrupted_on_pause(20).listing(
            HEAD,
            vec![before.clone(), vec![job(green("editors"), 21, 900)]],
        );
        let failed = FailedChecks {
            own: before,
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let Err(err) =
            watch_without_hold().rerun_through(&mut github, HEAD, None, &failed, Vec::new())
        else {
            panic!("an absent job must not establish green: {:?}", github.steps);
        };

        assert_eq!(
            err.to_string(),
            "re-run checks never reappeared on abcdef0; cannot verify CI"
        );
    }

    #[test]
    fn a_check_rerun_waits_for_a_dependent_job_beyond_the_start_grace() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let before = vec![job(red("editors"), 11, 900), job(red("verified"), 12, 900)];
        let running = vec![
            job(pending("editors"), 21, 900),
            job(red("verified"), 12, 900),
        ];
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                before.clone(),
                running.clone(),
                running.clone(),
                running.clone(),
                running.clone(),
                running,
                vec![
                    job(green("editors"), 21, 900),
                    job(red("verified"), 12, 900),
                ],
                vec![
                    job(green("editors"), 21, 900),
                    job(pending("verified"), 22, 900),
                ],
                vec![
                    job(green("editors"), 21, 900),
                    job(green("verified"), 22, 900),
                ],
            ],
        );
        let mut watch = Watch::new(&issue);
        watch.after_repair(
            HEAD.to_string(),
            FailedChecks {
                own: before,
                inherited: Vec::new(),
                on_base: Vec::new(),
            },
        );

        let ci = watch.assess_through(&mut github, HEAD, None);

        assert!(
            matches!(ci, Ok(Ci::Passed)),
            "the dependent job's delayed attempt must not abandon the re-run: {:?}; steps: {:?}",
            ci.err(),
            github.steps
        );
        assert_eq!(github.reruns, [900]);
    }

    #[test]
    fn spec_regression_queued_replacement_workflow_outlives_check_rerun_grace() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut old = job(red("test"), 1, 900);
        old.workflow_run = Some(WorkflowRun {
            id: 900,
            workflow_id: 10,
        });
        let mut latest = job(green("renamed-test"), 2, 901);
        latest.workflow_run = Some(WorkflowRun {
            id: 901,
            workflow_id: 10,
        });
        let mut queued = check(
            "CI",
            Conclusion::Unfinished,
            "https://github.com/acme/widgets/actions/runs/901",
        );
        assert!(queued.job.is_none());
        queued.workflow_run = latest.workflow_run;
        let mut watch = Watch::new(&issue);
        watch.after_repair(
            HEAD.to_string(),
            FailedChecks {
                own: vec![old.clone()],
                inherited: Vec::new(),
                on_base: Vec::new(),
            },
        );
        // The workflow-run listing knows that 901 supersedes 900, but
        // checks_on's placeholder keeps its identity before jobs exist.
        // Waiting for a runner can exceed the Check re-run attempt grace.
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![old],
                vec![queued.clone()],
                vec![queued.clone()],
                vec![queued.clone()],
                vec![queued],
                vec![latest],
            ],
        );

        let ci = watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap();

        assert!(matches!(ci, Ci::Passed));
        assert_eq!(github.reruns, [900]);
    }

    #[test]
    fn spec_regression_moved_cancelled_head_after_repair_spends_no_check_rerun() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let cancelled = job(
            check("test", Conclusion::Cancelled, "https://head/test"),
            1,
            900,
        );
        let mut watch = Watch::new(&issue);
        // This cancellation was a valid failure before origin moved. The
        // CI-fix Repair completed without changing HEAD; origin moves before
        // the next assessment starts.
        watch.after_repair(
            HEAD.to_string(),
            FailedChecks {
                own: vec![cancelled.clone()],
                inherited: Vec::new(),
                on_base: Vec::new(),
            },
        );
        let mut github = InMemory::new()
            .moved_head()
            .listing(HEAD, vec![vec![cancelled]]);

        let result = watch.assess_through(&mut github, HEAD, Some(BASE));

        assert!(
            github.reruns.is_empty(),
            "unexpected re-runs: {:?}",
            github.reruns
        );
        assert!(!watch.consumed.contains(HEAD));
        assert!(matches!(result.unwrap(), Ci::Superseded));
    }

    #[test]
    fn spec_regression_latest_workflow_run_can_supersede_an_active_check_rerun() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut old = job(red("test"), 1, 900);
        old.workflow_run = Some(WorkflowRun {
            id: 900,
            workflow_id: 10,
        });
        let mut latest = job(green("test"), 2, 901);
        latest.workflow_run = Some(WorkflowRun {
            id: 901,
            workflow_id: 10,
        });
        let mut watch = Watch::new(&issue);
        watch.after_repair(
            HEAD.to_string(),
            FailedChecks {
                own: vec![old.clone()],
                inherited: Vec::new(),
                on_base: Vec::new(),
            },
        );
        // Run 901 starts after the re-run request for 900. checks_on now
        // removes all of run 900's checks and returns only latest's success.
        let mut github = InMemory::new().listing(HEAD, vec![vec![old], vec![latest]]);

        let ci = watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap();

        assert!(matches!(ci, Ci::Passed));
        assert_eq!(github.reruns, [900]);
    }

    #[test]
    fn check_rerun_uses_a_replacement_workflow_already_visible_after_repair() {
        for (conclusion, requested, original_job_listed) in [
            (Conclusion::Unfinished, [].as_slice(), true),
            (Conclusion::Cancelled, [901].as_slice(), true),
            (Conclusion::Success, [].as_slice(), true),
            (Conclusion::Success, [].as_slice(), false),
        ] {
            let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
            let mut old = job(red("release-declaration"), 1, 900);
            if !original_job_listed {
                old.job = None;
            }
            old.workflow_run = Some(WorkflowRun {
                id: 900,
                workflow_id: 10,
            });
            // GitHub can list the replacement before it lists any of its jobs.
            let mut replacement = check(
                "Release",
                conclusion.clone(),
                "https://github.com/acme/widgets/actions/runs/901",
            );
            replacement.workflow_run = Some(WorkflowRun {
                id: 901,
                workflow_id: 10,
            });
            let mut passed = job(green("release-declaration"), 2, 901);
            passed.workflow_run = replacement.workflow_run;
            let mut github = InMemory::new().listing(
                HEAD,
                vec![
                    vec![old.clone()],
                    vec![old],
                    vec![replacement.clone()],
                    vec![replacement],
                    vec![passed],
                ],
            );
            let mut watch = Watch::new(&issue);
            let failed = failed_of(watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap());
            watch.after_repair(HEAD.to_string(), failed);

            let ci = watch.assess_through(&mut github, HEAD, Some(BASE));

            assert_eq!(github.reruns, requested, "replacement was {conclusion:?}");
            assert!(matches!(ci.unwrap(), Ci::Passed));
        }
    }

    #[test]
    fn a_failed_external_check_prevents_rerunning_cancelled_replacement() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut old = job(red("release-declaration"), 1, 900);
        old.workflow_run = Some(WorkflowRun {
            id: 900,
            workflow_id: 10,
        });
        // GitHub can list the replacement before it lists any of its jobs.
        let mut replacement = check(
            "Release",
            Conclusion::Cancelled,
            "https://github.com/acme/widgets/actions/runs/901",
        );
        replacement.workflow_run = Some(WorkflowRun {
            id: 901,
            workflow_id: 10,
        });
        let mut passed = job(green("release-declaration"), 2, 901);
        passed.workflow_run = replacement.workflow_run;
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![old.clone()],
                vec![old],
                vec![replacement.clone(), red("external")],
                vec![replacement, red("external")],
                vec![passed, red("external")],
            ],
        );
        let mut watch = Watch::new(&issue);
        let failed = failed_of(watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap());
        watch.after_repair(HEAD.to_string(), failed);

        let ci = watch.assess_through(&mut github, HEAD, Some(BASE));

        assert!(
            github.reruns.is_empty(),
            "unexpected Check re-run requests {:?}",
            github.reruns
        );
        assert!(ci.is_err());
    }

    #[test]
    fn replacement_workflow_cannot_pass_when_a_failed_job_disappears() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut original = job(red("test"), 1, 900);
        original.workflow_run = Some(WorkflowRun {
            id: 900,
            workflow_id: 10,
        });
        let mut replacement = job(red("test"), 2, 901);
        replacement.workflow_run = Some(WorkflowRun {
            id: 901,
            workflow_id: 10,
        });
        let mut lint = job(green("lint"), 3, 901);
        lint.workflow_run = replacement.workflow_run;
        let mut running = pending("CI");
        running.workflow_run = replacement.workflow_run;
        for first_read in [
            vec![replacement.clone(), lint.clone()],
            vec![replacement, lint.clone(), running],
        ] {
            let mut github = InMemory::new().listing(
                HEAD,
                vec![
                    vec![original.clone()],
                    vec![original.clone()],
                    first_read,
                    vec![lint.clone()],
                ],
            );
            let mut watch = Watch::new(&issue);
            let original_failures =
                failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());
            watch.after_repair(HEAD.to_string(), original_failures);
            let result = watch.assess_through(&mut github, HEAD, None);
            assert!(github.reruns.is_empty());
            assert!(
                !matches!(result, Ok(Ci::Passed)),
                "the replacement's failed test disappeared"
            );
        }
    }

    #[test]
    fn configured_hold_does_not_rerun_an_ordinary_red_replacement() {
        let hold = sign_off_hold();
        let mut watch = watch_without_hold().with_sign_off_hold(Some(&hold));
        let mut original = job(red("test"), 1, 900);
        original.workflow_run = Some(WorkflowRun {
            id: 900,
            workflow_id: 10,
        });
        let mut replacement = job(red("test"), 2, 901);
        replacement.workflow_run = Some(WorkflowRun {
            id: 901,
            workflow_id: 10,
        });
        let mut running = replacement.clone();
        running.conclusion = Conclusion::Unfinished;

        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![original.clone()],
                vec![original],
                vec![running],
                vec![replacement],
            ],
        );
        let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());
        watch.after_repair(HEAD.to_owned(), failed);

        let result = watch.assess_through(&mut github, HEAD, None);
        assert!(result.is_err());
        assert!(github.reruns.is_empty(), "{:?}", github.reruns);
    }

    #[test]
    fn recovered_commit_status_does_not_hide_a_passing_replacement() {
        let mut watch = watch_without_hold();
        let mut original = job(red("test"), 1, 900);
        original.workflow_run = Some(WorkflowRun {
            id: 900,
            workflow_id: 10,
        });
        let mut replacement = job(green("test"), 2, 901);
        replacement.workflow_run = Some(WorkflowRun {
            id: 901,
            workflow_id: 10,
        });
        let original = vec![original, red("external-status")];
        let replacement = vec![replacement, green("external-status")];
        let mut github =
            InMemory::new().listing(HEAD, vec![original.clone(), original, replacement]);
        let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());
        watch.after_repair(HEAD.to_owned(), failed);

        assert!(matches!(
            watch.assess_through(&mut github, HEAD, None),
            Ok(Ci::Passed)
        ));
        assert!(github.reruns.is_empty());
    }

    #[test]
    fn synthetic_latest_workflow_success_supersedes_an_active_check_rerun() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut old = job(red("test"), 1, 900);
        old.workflow_run = Some(WorkflowRun {
            id: 900,
            workflow_id: 10,
        });
        // exclude_superseded_runs emits this shape when run 901 completed
        // successfully but its jobs were absent from the preceding read.
        let mut latest = check(
            "CI",
            Conclusion::Success,
            "https://github.com/acme/widgets/actions/runs/901",
        );
        assert!(latest.job.is_none());
        latest.workflow_run = Some(WorkflowRun {
            id: 901,
            workflow_id: 10,
        });
        let mut watch = Watch::new(&issue);
        watch.after_repair(
            HEAD.to_string(),
            FailedChecks {
                own: vec![old.clone()],
                inherited: Vec::new(),
                on_base: Vec::new(),
            },
        );
        let mut github = InMemory::new().listing(HEAD, vec![vec![old], vec![latest]]);

        let ci = watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap();

        assert!(matches!(ci, Ci::Passed));
        assert_eq!(github.reruns, [900]);
    }

    #[test]
    fn a_moved_head_supersedes_only_cancelled_checks_and_spends_no_rerun() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let cancelled = job(
            check("test", Conclusion::Cancelled, "https://head/test"),
            1,
            900,
        );
        let mut watch = Watch::new(&issue);
        let mut github = InMemory::new()
            .moved_head()
            .listing(HEAD, vec![vec![cancelled.clone()]]);
        assert!(matches!(
            watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap(),
            Ci::Superseded
        ));
        assert!(github.reruns.is_empty());

        let mut github = InMemory::new()
            .moved_head()
            .listing(HEAD, vec![vec![cancelled.clone(), red("lint")]]);
        let failed = failed_of(watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap());
        assert_eq!(listed(&failed.own), ["lint: https://head/lint"]);
        assert!(github.reruns.is_empty());

        let mut github = InMemory::new().listing(HEAD, vec![vec![cancelled]]);
        let failed = failed_of(watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap());
        assert_eq!(listed(&failed.own), ["test: https://head/test"]);
        assert!(github.reruns.is_empty());
    }

    #[test]
    fn assessment_re_runs_an_unchanged_ci_fix_head_from_a_new_attempt() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut watch = Watch::new(&issue);
        let old = job(red("test"), 1, 900);
        let new = job(green("test"), 2, 900);
        let mut github = InMemory::new().listing(
            HEAD,
            vec![vec![old.clone()], vec![old.clone()], vec![old], vec![new]],
        );

        let failed = failed_of(watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap());
        assert!(github.reruns.is_empty());
        watch.after_repair(HEAD.to_string(), failed);

        assert!(matches!(
            watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap(),
            Ci::Passed
        ));
        assert_eq!(github.reruns, [900]);
        assert_eq!(github.reads_of(HEAD), 5);
    }

    #[test]
    fn a_consumed_head_is_reassessed_against_the_current_base_after_another_head() {
        for outcome in ["own", "green", "inherited"] {
            let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
            let mut watch = Watch::new(&issue);
            let old = job(red("test"), 1, 900);
            let new = job(green("test"), 2, 900);
            let revisited = if outcome == "green" {
                new.clone()
            } else {
                job(red("test"), 3, 900)
            };
            let mut github = InMemory::new()
                .listing(
                    HEAD,
                    vec![
                        vec![old.clone()],
                        vec![old.clone()],
                        vec![old],
                        vec![new.clone()],
                        vec![new],
                        vec![revisited],
                    ],
                )
                .listing("other-head", vec![vec![green("test")]])
                .listing(BASE, vec![vec![green("test")]])
                .listing(
                    "current-base",
                    vec![if outcome == "inherited" {
                        vec![red("test")]
                    } else {
                        vec![green("test")]
                    }],
                )
                // Even an Abandoned job cannot receive a re-run after consumption.
                .job_run(3, abandoned_job_run());
            let failed = failed_of(watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap());
            watch.after_repair(HEAD.to_string(), failed);
            assert!(matches!(
                watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap(),
                Ci::Passed
            ));
            assert!(matches!(
                watch
                    .assess_through(&mut github, "other-head", None)
                    .unwrap(),
                Ci::Passed
            ));

            let result = watch.assess_through(&mut github, HEAD, Some("current-base"));

            match outcome {
                "own" => assert_eq!(
                    result.err().unwrap().to_string(),
                    "CI red on abcdef0 and the Repair found nothing to fix on the branch"
                ),
                "green" => assert!(matches!(result.unwrap(), Ci::Passed)),
                _ => {
                    let failed = failed_of(result.unwrap());
                    assert!(failed.own.is_empty());
                    assert_eq!(listed(&failed.inherited), ["test: https://head/test"]);
                    assert_eq!(listed(&failed.on_base), ["test: https://head/test"]);
                }
            }
            assert_eq!(github.reruns, [900]);
            assert_eq!(github.reads_of(HEAD), 7);
            assert_eq!(
                github.reads_of("current-base"),
                usize::from(outcome != "green")
            );
        }
    }

    #[test]
    fn distinct_full_heads_with_one_short_prefix_each_get_both_allowances_in_each_delivery() {
        let first = "0123456789abcdef0123456789abcdef00000001";
        let second = "0123456789abcdef0123456789abcdef00000002";
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        for _delivery in 0..2 {
            let mut watch = Watch::new(&issue);
            let mut github = InMemory::new();
            for (head, workflow) in [(first, 900), (second, 901)] {
                let old = job(red("wsl"), 1, workflow);
                let red_again = job(red("wsl"), 2, workflow);
                let passed = job(green("wsl"), 3, workflow);
                github = github
                    .listing(
                        head,
                        vec![
                            vec![old.clone()],
                            vec![old.clone()],
                            vec![old],
                            vec![red_again.clone()],
                            vec![red_again.clone()],
                            vec![red_again],
                            vec![passed],
                        ],
                    )
                    .job_run(1, abandoned_job_run())
                    .job_run(2, abandoned_job_run());

                let failed = failed_of(watch.assess_through(&mut github, head, None).unwrap());
                assert_eq!(failed.own[0].job.unwrap().check_run, 2);
                watch.after_repair(head.to_string(), failed);
                assert!(matches!(
                    watch.assess_through(&mut github, head, None).unwrap(),
                    Ci::Passed
                ));
            }
            assert_eq!(github.reruns, [900, 900, 901, 901]);
        }
    }

    #[test]
    fn a_changed_full_head_discards_the_pending_repair_without_consuming_either_heads_check_rerun()
    {
        let first = "0123456789abcdef0123456789abcdef00000001";
        let second = "0123456789abcdef0123456789abcdef00000002";
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut watch = Watch::new(&issue);
        let mut github = InMemory::new()
            .listing(first, vec![vec![job(red("test"), 1, 900)]])
            .listing(second, vec![vec![job(red("lint"), 2, 901)]]);
        let failed = failed_of(watch.assess_through(&mut github, first, None).unwrap());
        watch.after_repair(first.to_string(), failed);

        let failed = failed_of(watch.assess_through(&mut github, second, None).unwrap());
        assert_eq!(listed(&failed.own), ["lint: https://head/lint"]);
        // Returning to the old head must not use the now stale Repair fact.
        let failed = failed_of(watch.assess_through(&mut github, first, None).unwrap());
        assert_eq!(listed(&failed.own), ["test: https://head/test"]);
        assert!(github.reruns.is_empty());
    }

    #[test]
    fn both_allowances_are_consumed_before_request_preparation_can_fail() {
        for abandoned in [false, true] {
            let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
            let mut watch = Watch::new(&issue);
            let old = job(red("wsl"), 1, 900);
            let mut github = InMemory::new()
                .listing(HEAD, vec![vec![old.clone()]])
                .error_on(HEAD, 3, "cannot read checks before request");
            if abandoned {
                github = github.job_run(1, abandoned_job_run());
            } else {
                let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());
                watch.after_repair(HEAD.to_string(), failed);
            }
            let error = watch.assess_through(&mut github, HEAD, None).err().unwrap();
            assert_eq!(error.to_string(), "cannot read checks before request");
            assert!(github.reruns.is_empty());

            let mut github = InMemory::new()
                .listing(HEAD, vec![vec![old]])
                .job_run(1, abandoned_job_run());
            let result = watch.assess_through(&mut github, HEAD, None);
            if abandoned {
                assert_eq!(
                    listed(&failed_of(result.unwrap()).own),
                    ["wsl: https://head/wsl"]
                );
            } else {
                assert_eq!(
                    result.err().unwrap().to_string(),
                    "CI red on abcdef0 and the Repair found nothing to fix on the branch"
                );
            }
            assert!(github.reruns.is_empty());
        }
    }

    #[test]
    fn check_rerun_red_or_impossible_declines_but_inherited_only_does_not() {
        for outcome in ["own", "non-actions", "missing", "inherited"] {
            let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
            let mut watch = Watch::new(&issue);
            let mut old = vec![job(red("test"), 1, 900)];
            if outcome == "non-actions" {
                old.push(red("lint"));
            }
            let new = if outcome == "missing" {
                old.clone()
            } else {
                vec![job(red("test"), 2, 900)]
            };
            let mut github = InMemory::new()
                .listing(HEAD, vec![old.clone(), old.clone(), old, new])
                .listing(
                    BASE,
                    vec![
                        vec![],
                        if outcome == "inherited" {
                            vec![red("test")]
                        } else {
                            vec![]
                        },
                    ],
                );
            let failed = failed_of(watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap());
            watch.after_repair(HEAD.to_string(), failed);

            let result = watch.assess_through(&mut github, HEAD, Some(BASE));

            if outcome == "inherited" {
                let failed = failed_of(result.unwrap());
                assert!(failed.own.is_empty());
                assert_eq!(listed(&failed.inherited), ["test: https://head/test"]);
            } else {
                assert_eq!(
                    result.err().unwrap().to_string(),
                    "CI red on abcdef0 and the Repair found nothing to fix on the branch"
                );
            }
            assert_eq!(github.reruns.len(), usize::from(outcome != "non-actions"));
            if outcome == "non-actions" {
                assert!(github.steps.iter().any(|line| {
                    line == "the failed checks on abcdef0 can't be re-run: not GitHub Actions jobs: lint"
                }));
            }
        }
    }

    fn check(name: &str, conclusion: Conclusion, url: &str) -> Check {
        Check {
            name: name.to_string(),
            conclusion,
            url: Some(url.to_string()),
            job: None,
            workflow_run: None,
        }
    }

    fn red(name: &str) -> Check {
        check(name, Conclusion::Failure, &format!("https://head/{name}"))
    }

    fn pending(name: &str) -> Check {
        check(
            name,
            Conclusion::Unfinished,
            &format!("https://head/{name}"),
        )
    }

    fn green(name: &str) -> Check {
        check(name, Conclusion::Success, &format!("https://head/{name}"))
    }

    /// `check` as the GitHub Actions job whose check run is `check_run`, of
    /// the workflow run `workflow_run`, as the watched commit's workflow-run
    /// listing reports it.
    fn job(check: Check, check_run: u64, workflow_run: u64) -> Check {
        Check {
            job: Some(ActionsJob {
                check_run,
                workflow_run,
                abandoned: false,
            }),
            workflow_run: Some(WorkflowRun {
                id: workflow_run,
                workflow_id: workflow_run,
            }),
            ..check
        }
    }

    /// `checks` as [`check_with_url`] writes them.
    fn listed(checks: &[Check]) -> Vec<String> {
        checks.iter().map(check_with_url).collect()
    }

    /// The checks that failed, of `ci`, which must be red.
    fn failed_of(ci: Ci) -> FailedChecks {
        match ci {
            Ci::Failed(failed) => failed,
            Ci::Absent => panic!("CI was Absent, not Failed"),
            Ci::Passed => panic!("CI Passed, not Failed"),
            Ci::SignOffHold(_) => panic!("CI was held for sign-off"),
            Ci::Superseded => panic!("CI was Superseded, not Failed"),
        }
    }

    /// What watching CI on [`HEAD`] came to, against [`BASE`], where CI
    /// ends as `head` and the Base branch commit's checks are `on_base`.
    fn failed_on_watch(head: Vec<Check>, on_base: Vec<Check>) -> FailedChecks {
        let mut github = InMemory::new()
            .listing(HEAD, vec![head])
            .listing(BASE, vec![on_base]);
        failed_of(
            watch_without_hold()
                .watch_through(&mut github, HEAD, Some(BASE))
                .unwrap(),
        )
    }

    #[test]
    fn a_truncated_initial_check_read_recovers_without_losing_pending_or_red_checks() {
        let mut github = InMemory::new()
            .listing(HEAD, vec![vec![], vec![pending("test")], vec![red("test")]])
            .truncated_on(HEAD, 1);

        let failed = failed_of(
            watch_without_hold()
                .watch_through(&mut github, HEAD, None)
                .unwrap(),
        );

        assert_eq!(listed(&failed.own), listed(&[red("test")]));
        assert_eq!(github.reads_of(HEAD), 3);
        assert!(github.reruns.is_empty());
        assert!(github.steps.iter().any(|line| line.contains("retry")));
    }

    #[test]
    fn transient_check_reads_exhaust_exactly_three_attempts_without_establishing_absent_ci() {
        let mut github = InMemory::new()
            .truncated_on(HEAD, 1)
            .truncated_on(HEAD, 2)
            .truncated_on(HEAD, 3);

        let error = watch_without_hold()
            .watch_through(&mut github, HEAD, None)
            .err()
            .unwrap();

        assert_eq!(github.reads, [HEAD, HEAD, HEAD]);
        assert_eq!(
            github.retry_delays,
            [Duration::from_secs(1), Duration::from_secs(2)]
        );
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains("exhausted 3 attempts"), "{diagnostic}");
        assert!(diagnostic.contains("attempt 1: EOF"), "{diagnostic}");
        assert!(diagnostic.contains("attempt 2: EOF"), "{diagnostic}");
        assert!(
            diagnostic.contains("EOF while parsing a value"),
            "{diagnostic}"
        );
        assert!(!github.steps.iter().any(|line| line.contains("passing")));
    }

    #[test]
    fn post_resume_check_reads_recover_after_the_ordinary_attempts() {
        let mut github = InMemory::new()
            .listing(
                FULL_HEAD,
                vec![
                    vec![pending("test")],
                    vec![pending("test")],
                    vec![green("test")],
                ],
            )
            .suspended_on_pause(1, Duration::from_secs(4));

        let ci = watch_without_hold()
            .assess_through(&mut github, FULL_HEAD, None)
            .unwrap();

        assert!(matches!(ci, Ci::Passed));
        assert_eq!(github.reads, [FULL_HEAD; 6]);
        assert!(github.steps.iter().any(|line| {
            line.contains("failed after host suspension")
                && line.contains("60.0s left for recovery")
        }));
    }

    #[test]
    fn a_persistent_outage_exhausts_the_fixed_post_resume_window() {
        let mut github = InMemory::new()
            .listing(FULL_HEAD, vec![vec![pending("test")]])
            .suspended_on_pause(1, Duration::from_secs(600));

        let error = watch_without_hold()
            .assess_through(&mut github, FULL_HEAD, None)
            .err()
            .unwrap();

        assert_eq!(github.reads, [FULL_HEAD; 33]);
        assert_eq!(
            github.retry_delays.iter().sum::<Duration>(),
            Duration::from_secs(60)
        );
        assert!(error.to_string().contains("exhausted post-resume recovery"));
        assert_eq!(
            error.root_cause().to_string(),
            "gh api failed: net/http: TLS handshake timeout"
        );
    }

    #[test]
    fn post_resume_check_reads_respect_ci_appearance_and_check_rerun_deadlines() {
        let old = job(red("test"), 1, 900);
        for after_repair in [false, true] {
            let mut watch = watch_without_hold();
            let mut github = InMemory::new()
                .with_grace_period(Duration::from_secs(14))
                .suspended_on_pause(1, Duration::from_secs(600));
            let expected_reads = if after_repair {
                github = github.listing(FULL_HEAD, vec![vec![old.clone()]]);
                watch.after_repair(
                    FULL_HEAD.to_owned(),
                    FailedChecks {
                        own: vec![old.clone()],
                        inherited: vec![],
                        on_base: vec![],
                    },
                );
                5
            } else {
                4
            };

            let error = watch
                .assess_through(&mut github, FULL_HEAD, None)
                .err()
                .unwrap();

            assert_eq!(github.reads, vec![FULL_HEAD; expected_reads]);
            assert_eq!(github.reruns, if after_repair { &[900][..] } else { &[] });
            assert_eq!(github.retry_delays, [1, 2, 1].map(Duration::from_secs));
            assert!(
                github
                    .steps
                    .iter()
                    .any(|line| line.contains("4.0s left for recovery"))
            );
            assert!(error.to_string().contains("exhausted post-resume recovery"));
            assert_eq!(
                error.root_cause().to_string(),
                "gh api failed: net/http: TLS handshake timeout"
            );
        }
    }

    #[test]
    fn interruption_stops_post_resume_check_read_retries() {
        let mut github = InMemory::new()
            .listing(FULL_HEAD, vec![vec![pending("test")]])
            .suspended_on_pause(1, Duration::from_secs(600))
            .interrupted_on_pause(2);

        let error = watch_without_hold()
            .assess_through(&mut github, FULL_HEAD, None)
            .err()
            .unwrap();

        assert_eq!(error.to_string(), "interrupted");
        assert_eq!(github.reads, [FULL_HEAD; 3]);
        assert_eq!(github.retry_delays, [Duration::from_secs(1)]);
    }

    #[test]
    fn late_recovery_cannot_establish_a_check_rerun() {
        let head = FULL_HEAD;
        let old = job(red("test"), 1, 900);
        let mut watch = watch_without_hold();
        watch.after_repair(
            head.to_owned(),
            FailedChecks {
                own: vec![old.clone()],
                inherited: vec![],
                on_base: vec![],
            },
        );
        let mut github = InMemory::new()
            .listing(
                head,
                vec![
                    vec![old.clone()],
                    vec![old.clone()],
                    vec![old.clone()],
                    vec![old.clone()],
                    vec![old],
                    vec![job(green("test"), 2, 900)],
                ],
            )
            .with_grace_period(Duration::from_secs(17))
            .suspended_on_pause(1, Duration::from_secs(4))
            .delayed_on_read(6, Duration::from_secs(5));
        let result = watch.assess_through(&mut github, head, None);
        assert_eq!(github.reruns, [900]);
        assert_eq!(github.retry_delays, [1, 2, 2].map(Duration::from_secs));
        assert!(
            result.is_err(),
            "the successful read finished after the phase deadline: {:?}",
            github.steps
        );
    }

    #[test]
    fn an_in_flight_retry_cannot_overrun_post_resume_recovery() {
        let start = Instant::now();
        let cutoff = start + Duration::from_secs(6);
        let mut state = (start, 0);
        let err = retry_check_read(
            &mut state,
            FULL_HEAD,
            |(now, count), deadline| -> Result<()> {
                *count += 1;
                if *count == 4 {
                    let finishes = *now + Duration::from_secs(30);
                    if let Some(deadline) = deadline.filter(|&deadline| deadline <= finishes) {
                        *now = deadline;
                        return Err(crate::process::TimedOut.into());
                    }
                    *now = finishes;
                }
                Err(crate::github::check_read_failure(
                    "net/http: TLS handshake timeout",
                ))
            },
            |(now, _)| *now,
            |_| Some(cutoff),
            |(now, _), _, delay| {
                *now += delay;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(
            err.root_cause().to_string(),
            "gh api failed: net/http: TLS handshake timeout"
        );
        assert_eq!(state, (cutoff, 4));
    }

    #[test]
    fn old_suspension_does_not_extend_a_later_outage() {
        let mut listings = vec![vec![pending("test")]; 13];
        listings.push(vec![green("test")]);
        let mut github = InMemory::new()
            .listing(FULL_HEAD, listings)
            .suspended_on_pause(1, Duration::ZERO)
            .truncated_on(FULL_HEAD, 11)
            .truncated_on(FULL_HEAD, 12)
            .truncated_on(FULL_HEAD, 13);
        let error = watch_without_hold()
            .assess_through(&mut github, FULL_HEAD, None)
            .err()
            .expect("a later outage should exhaust the ordinary three attempts");
        assert!(error.to_string().contains("exhausted 3 attempts"));
        assert_eq!(github.reads, [FULL_HEAD; 13]);
        assert!(
            !github
                .steps
                .iter()
                .any(|line| line.contains("after host suspension"))
        );
    }

    #[test]
    fn a_healthy_observation_leaves_the_remaining_recovery_time_available() {
        let mut listings = vec![vec![pending("test")]; 6];
        listings.push(vec![green("test")]);
        let mut github = InMemory::new()
            .listing(FULL_HEAD, listings)
            .suspended_on_pause(1, Duration::ZERO)
            .truncated_on(FULL_HEAD, 4)
            .truncated_on(FULL_HEAD, 5)
            .truncated_on(FULL_HEAD, 6);

        let ci = watch_without_hold()
            .assess_through(&mut github, FULL_HEAD, None)
            .unwrap();

        assert!(matches!(ci, Ci::Passed));
        assert_eq!(github.reads, [FULL_HEAD; 7]);
        assert!(
            github
                .steps
                .iter()
                .any(|line| line.contains("50.0s left for recovery"))
        );
    }

    #[test]
    fn slow_healthy_read_does_not_reset_the_post_resume_window() {
        let mut listings = vec![vec![pending("test")]; 6];
        listings.push(vec![green("test")]);
        let mut github = InMemory::new()
            .listing(FULL_HEAD, listings)
            .suspended_on_pause(1, Duration::ZERO)
            .delayed_on_read(3, Duration::from_secs(120))
            .truncated_on(FULL_HEAD, 4)
            .truncated_on(FULL_HEAD, 5)
            .truncated_on(FULL_HEAD, 6);

        let error = watch_without_hold()
            .assess_through(&mut github, FULL_HEAD, None)
            .err()
            .expect("an outage long after resume should exhaust the ordinary attempts");

        assert!(error.to_string().contains("exhausted 3 attempts"));
        assert_eq!(github.reads, [FULL_HEAD; 6]);
    }

    #[test]
    fn final_recovery_pause_does_not_announce_an_unmade_retry() {
        let mut github = InMemory::new()
            .with_grace_period(Duration::from_millis(500))
            .listing(FULL_HEAD, vec![vec![pending("test")]])
            .suspended_on_pause(1, Duration::from_secs(600));
        let _ = watch_without_hold()
            .assess_through(&mut github, FULL_HEAD, None)
            .err()
            .expect("the outage should outlast recovery");
        assert_eq!(github.reads, [FULL_HEAD; 3]);
        assert!(
            !github
                .steps
                .iter()
                .any(|line| line.contains("failed after host suspension")
                    && line.contains("retrying in")),
            "{:?}",
            github.steps
        );
    }

    #[test]
    fn a_third_check_read_can_recover_to_green() {
        let mut github = InMemory::new()
            .listing(HEAD, vec![vec![green("test")]])
            .truncated_on(HEAD, 1)
            .truncated_on(HEAD, 2);

        assert!(matches!(
            watch_without_hold()
                .watch_through(&mut github, HEAD, None)
                .unwrap(),
            Ci::Passed
        ));
        assert_eq!(
            github.retry_delays,
            [Duration::from_secs(1), Duration::from_secs(2)]
        );
        assert!(github.reruns.is_empty());
    }

    #[test]
    fn a_permanent_or_interrupted_check_read_starts_no_retry() {
        for message in [
            "HTTP 401: Bad credentials",
            "unsupported response",
            "interrupted",
        ] {
            let mut github = InMemory::new().error_on(HEAD, 1, message);

            let error = watch_without_hold()
                .watch_through(&mut github, HEAD, None)
                .err()
                .unwrap();

            assert_eq!(error.to_string(), message);
            assert_eq!(github.reads, [HEAD]);
            assert!(github.retry_delays.is_empty());
        }
    }

    #[test]
    fn cancellation_during_check_read_backoff_starts_no_further_read() {
        let mut github = InMemory::new()
            .truncated_on(HEAD, 1)
            .interrupted_on_pause(1);

        let error = watch_without_hold()
            .watch_through(&mut github, HEAD, None)
            .err()
            .unwrap();

        assert_eq!(error.to_string(), "interrupted");
        assert_eq!(github.reads, [HEAD]);
        assert_eq!(github.retry_delays, [Duration::from_secs(1)]);
    }

    #[test]
    fn pending_check_polling_and_base_comparison_recover_to_real_failures() {
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![
                    vec![pending("test")],
                    vec![],
                    vec![pending("test")],
                    vec![red("test")],
                ],
            )
            .listing(BASE, vec![vec![], vec![red("test")]])
            .truncated_on(HEAD, 2)
            .truncated_on(BASE, 1);

        let failed = failed_of(
            watch_without_hold()
                .watch_through(&mut github, HEAD, Some(BASE))
                .unwrap(),
        );

        assert!(failed.own.is_empty());
        assert_eq!(listed(&failed.inherited), listed(&[red("test")]));
        assert_eq!(github.reads, [HEAD, HEAD, HEAD, HEAD, BASE, BASE]);
        assert_eq!(
            github.retry_delays,
            [Duration::from_secs(1), Duration::from_secs(1)]
        );
        assert!(github.reruns.is_empty());
    }

    #[test]
    fn check_rerun_read_recovery_never_repeats_a_workflow_request() {
        let old = job(red("test"), 1, 900);
        let new = job(green("test"), 2, 900);
        let failed = FailedChecks {
            own: vec![old.clone()],
            inherited: vec![],
            on_base: vec![],
        };
        // Before requesting, while waiting for the new attempt, and while
        // watching it to completion all use the same read recovery policy.
        for read in 1..=3 {
            let mut listings = vec![vec![old.clone()], vec![new.clone()], vec![new.clone()]];
            listings.insert(read - 1, vec![]);
            let mut github = InMemory::new()
                .listing(HEAD, listings)
                .truncated_on(HEAD, read);

            assert!(matches!(
                watch_without_hold()
                    .rerun_through(&mut github, HEAD, None, &failed, Vec::new())
                    .unwrap(),
                Some(Ci::Passed)
            ));
            assert_eq!(github.reruns, [900]);
            assert_eq!(github.retry_delays, [Duration::from_secs(1)]);
            assert_eq!(github.reads, [HEAD, HEAD, HEAD, HEAD]);
        }
    }

    #[test]
    fn check_rerun_recovery_keeps_old_attempt_and_disappearance_protections() {
        let old = job(red("test"), 1, 900);
        let new = job(green("test"), 2, 900);
        let failed = FailedChecks {
            own: vec![old.clone()],
            inherited: vec![],
            on_base: vec![],
        };
        let mut github = InMemory::new()
            .listing(HEAD, vec![vec![old]])
            .truncated_on(HEAD, 2);
        assert!(
            watch_without_hold()
                .rerun_through(&mut github, HEAD, None, &failed, Vec::new())
                .unwrap()
                .is_none()
        );
        assert_eq!(github.reruns, [900]);

        let mut github = InMemory::new()
            .listing(HEAD, vec![failed.own.clone(), vec![new], vec![]])
            .truncated_on(HEAD, 3);
        let error = watch_without_hold()
            .rerun_through(&mut github, HEAD, None, &failed, Vec::new())
            .err()
            .unwrap();
        assert!(error.to_string().contains("checks disappeared"));
        assert_eq!(github.reruns, [900]);
    }

    #[test]
    fn unreadable_checks_after_a_refused_rerun_cannot_establish_green() {
        let failed = FailedChecks {
            own: vec![job(red("test"), 1, 900)],
            inherited: vec![],
            on_base: vec![],
        };
        let mut github = InMemory::new()
            .listing(HEAD, vec![failed.own.clone()])
            .refusing(900)
            .truncated_on(HEAD, 2)
            .truncated_on(HEAD, 3)
            .truncated_on(HEAD, 4);

        let error = watch_without_hold()
            .rerun_through(&mut github, HEAD, None, &failed, Vec::new())
            .err()
            .unwrap();

        assert!(error.to_string().contains("exhausted 3 attempts"));
        assert_eq!(github.reruns, [900]);
        assert_eq!(github.reads, [HEAD, HEAD, HEAD, HEAD]);
    }

    #[test]
    fn with_no_checks_within_the_grace_period_ci_is_absent() {
        let mut github = InMemory::new();

        let ci = watch_without_hold()
            .watch_through(&mut github, HEAD, Some(BASE))
            .unwrap();

        assert!(matches!(ci, Ci::Absent));
        assert_eq!(
            github.steps,
            [
                "waiting up to 60s for CI on abcdef0",
                "no CI checks appeared on abcdef0; counting that as passing",
            ]
        );
    }

    #[test]
    fn pending_checks_are_watched_until_they_pass_telling_each_new_running_count() {
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![pending("test"), pending("lint")],
                vec![pending("test"), pending("lint")],
                vec![green("test"), pending("lint")],
                vec![green("test"), pending("lint")],
                vec![green("test"), green("lint")],
            ],
        );

        let ci = watch_without_hold()
            .watch_through(&mut github, HEAD, Some(BASE))
            .unwrap();

        assert!(matches!(ci, Ci::Passed));
        assert_eq!(
            github.steps,
            [
                "waiting up to 60s for CI on abcdef0",
                "CI on abcdef0: 2 still running out of 2 checks listed so far",
                "CI on abcdef0: 1 still running out of 2 checks listed so far",
                "CI passed on abcdef0",
            ]
        );
        assert_eq!(github.reads_of(BASE), 0);
    }

    #[test]
    fn dependent_jobs_can_raise_both_pending_and_listed_counts() {
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![pending("build"), pending("lint")],
                vec![pending("build"), pending("lint")],
                vec![green("build"), pending("lint")],
                vec![
                    green("build"),
                    pending("lint"),
                    pending("test/linux"),
                    pending("test/macos"),
                ],
                vec![
                    green("build"),
                    green("lint"),
                    green("test/linux"),
                    green("test/macos"),
                ],
            ],
        );

        let ci = watch_without_hold()
            .watch_through(&mut github, HEAD, Some(BASE))
            .unwrap();

        assert!(matches!(ci, Ci::Passed));
        assert_eq!(
            github.steps,
            [
                "waiting up to 60s for CI on abcdef0",
                "CI on abcdef0: 2 still running out of 2 checks listed so far",
                "CI on abcdef0: 1 still running out of 2 checks listed so far",
                "CI on abcdef0: 3 still running out of 4 checks listed so far",
                "CI passed on abcdef0",
            ]
        );
    }

    #[test]
    fn a_changed_listed_count_is_reported_even_when_pending_is_unchanged() {
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![pending("test")],
                vec![pending("test")],
                vec![pending("test")],
                vec![pending("test"), green("lint")],
                vec![pending("test"), green("lint")],
                vec![green("test"), green("lint")],
            ],
        );

        let ci = watch_without_hold()
            .watch_through(&mut github, HEAD, Some(BASE))
            .unwrap();

        assert!(matches!(ci, Ci::Passed));
        assert_eq!(
            github.steps,
            [
                "waiting up to 60s for CI on abcdef0",
                "CI on abcdef0: 1 still running out of 1 checks listed so far",
                "CI on abcdef0: 1 still running out of 2 checks listed so far",
                "CI passed on abcdef0",
            ]
        );
    }

    #[test]
    fn the_base_branch_commit_is_read_once_after_every_check_has_finished() {
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![
                    vec![pending("test"), pending("lint")],
                    vec![red("test"), pending("lint")],
                    vec![red("test"), red("lint")],
                ],
            )
            .listing(
                BASE,
                vec![vec![check(
                    "lint",
                    Conclusion::Failure,
                    "https://base/lint",
                )]],
            );

        let failed = failed_of(
            watch_without_hold()
                .watch_through(&mut github, HEAD, Some(BASE))
                .unwrap(),
        );

        assert_eq!(listed(&failed.own), ["test: https://head/test"]);
        assert_eq!(listed(&failed.inherited), ["lint: https://head/lint"]);
        assert_eq!(listed(&failed.on_base), ["lint: https://base/lint"]);
        assert_eq!(github.reads_of(BASE), 1);
        assert_eq!(github.reads.last().map(String::as_str), Some(BASE));
        assert_eq!(
            github.steps.last().map(String::as_str),
            Some("CI failed on abcdef0: test, lint")
        );
    }

    #[test]
    fn a_red_check_with_none_of_its_name_on_the_base_branch_is_the_branchs_own() {
        let on_base = vec![check("lint", Conclusion::Failure, "https://base/lint")];

        let failed = failed_on_watch(vec![red("test")], on_base);

        assert_eq!(listed(&failed.own), ["test: https://head/test"]);
        assert!(failed.inherited.is_empty());
        assert!(failed.on_base.is_empty());
    }

    #[test]
    fn a_red_check_whose_every_same_name_check_failed_on_the_base_branch_is_inherited() {
        let on_base = vec![
            check("test", Conclusion::Failure, "https://base/test/1"),
            check("test", Conclusion::Failure, "https://base/test/2"),
        ];

        let failed = failed_on_watch(vec![red("test")], on_base);

        assert!(failed.own.is_empty());
        assert_eq!(listed(&failed.inherited), ["test: https://head/test"]);
        assert_eq!(
            listed(&failed.on_base),
            ["test: https://base/test/1", "test: https://base/test/2"]
        );
    }

    #[test]
    fn a_red_check_whose_same_name_checks_only_partly_failed_on_the_base_branch_is_the_branchs_own()
    {
        let on_base = vec![
            check("test", Conclusion::Failure, "https://base/test/1"),
            check("test", Conclusion::Success, "https://base/test/2"),
        ];

        let failed = failed_on_watch(vec![red("test")], on_base);

        assert_eq!(listed(&failed.own), ["test: https://head/test"]);
        assert!(failed.inherited.is_empty());
        assert!(failed.on_base.is_empty());
    }

    #[test]
    fn a_base_branch_check_named_as_no_red_check_is_not_carried() {
        let on_base = vec![
            check("test", Conclusion::Failure, "https://base/test"),
            check("lint", Conclusion::Failure, "https://base/lint"),
        ];

        let failed = failed_on_watch(vec![red("test"), green("lint")], on_base);

        assert!(failed.own.is_empty());
        assert_eq!(listed(&failed.inherited), ["test: https://head/test"]);
        assert_eq!(listed(&failed.on_base), ["test: https://base/test"]);
    }

    /// Every conclusion GitHub can report, with its reading.
    fn every_conclusion() -> Vec<(Conclusion, Reading)> {
        // No wildcard arm: a new conclusion fails to compile here until it
        // has a row below.
        match Conclusion::Unfinished {
            Conclusion::Unfinished
            | Conclusion::Pending
            | Conclusion::Success
            | Conclusion::Neutral
            | Conclusion::Skipped
            | Conclusion::Failure
            | Conclusion::Cancelled
            | Conclusion::TimedOut
            | Conclusion::ActionRequired
            | Conclusion::Stale
            | Conclusion::StartupFailure
            | Conclusion::Error
            | Conclusion::Unrecognised(_) => {}
        }
        vec![
            (Conclusion::Unfinished, Reading::Pending),
            (Conclusion::Pending, Reading::Pending),
            (Conclusion::Success, Reading::Passed),
            (Conclusion::Neutral, Reading::Passed),
            (Conclusion::Skipped, Reading::Passed),
            (Conclusion::Failure, Reading::Failed),
            (Conclusion::Cancelled, Reading::Failed),
            (Conclusion::TimedOut, Reading::Failed),
            (Conclusion::ActionRequired, Reading::Failed),
            (Conclusion::Stale, Reading::Failed),
            (Conclusion::StartupFailure, Reading::Failed),
            (Conclusion::Error, Reading::Failed),
            (Conclusion::Unrecognised("".into()), Reading::Failed),
            (Conclusion::Unrecognised("someday".into()), Reading::Failed),
        ]
    }

    #[test]
    fn each_conclusion_on_the_head_is_read_as_pending_passed_or_the_branchs_own_failure() {
        for (conclusion, reading) in every_conclusion() {
            let concluded = vec![check("test", conclusion.clone(), "https://head/test")];
            // Read as the checks appear, then as the watch's first read.
            let mut github = InMemory::new().listing(
                HEAD,
                vec![concluded.clone(), concluded, vec![green("test")]],
            );

            let ci = watch_without_hold()
                .watch_through(&mut github, HEAD, Some(BASE))
                .unwrap();

            let read = match ci {
                Ci::Passed
                    if github
                        .steps
                        .iter()
                        .any(|line| line.contains("still running")) =>
                {
                    Reading::Pending
                }
                Ci::Passed => Reading::Passed,
                Ci::Failed(failed) => {
                    assert_eq!(listed(&failed.own), ["test: https://head/test"]);
                    assert!(failed.inherited.is_empty(), "{conclusion:?}");
                    Reading::Failed
                }
                Ci::Absent => panic!("CI was Absent with {conclusion:?} on the head"),
                Ci::SignOffHold(_) => panic!("no Sign-off hold was configured"),
                Ci::Superseded => panic!("the Issue branch has not moved"),
            };
            assert_eq!(read, reading, "{conclusion:?} on the head");
        }
    }

    #[test]
    fn each_conclusion_on_the_base_branch_commit_counts_as_an_inherited_failure_when_failed() {
        for (conclusion, reading) in every_conclusion() {
            let on_base = vec![check("test", conclusion.clone(), "https://base/test")];

            let failed = failed_on_watch(vec![red("test")], on_base);

            let (own, inherited) = if reading == Reading::Failed {
                (vec![], vec![red("test")])
            } else {
                (vec![red("test")], vec![])
            };
            assert_eq!(listed(&failed.own), listed(&own), "{conclusion:?}");
            assert_eq!(
                listed(&failed.inherited),
                listed(&inherited),
                "{conclusion:?} on the base branch commit"
            );
        }
    }

    #[test]
    fn with_no_base_branch_commit_the_base_is_never_read_and_every_red_check_is_the_branchs_own() {
        let mut github = InMemory::new()
            .listing(HEAD, vec![vec![red("test"), red("lint")]])
            .listing(BASE, vec![vec![red("test"), red("lint")]]);

        let failed = failed_of(
            watch_without_hold()
                .watch_through(&mut github, HEAD, None)
                .unwrap(),
        );

        assert_eq!(
            listed(&failed.own),
            ["test: https://head/test", "lint: https://head/lint"]
        );
        assert!(failed.inherited.is_empty());
        assert!(failed.on_base.is_empty());
        assert_eq!(github.reads_of(BASE), 0);
    }

    #[test]
    fn a_check_rerun_excludes_known_failed_ids_missing_before_the_request() {
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![green("lint")],
                vec![job(red("test"), 11, 1), green("lint")],
                vec![job(red("test"), 11, 1), green("lint")],
                vec![job(green("test"), 12, 1), green("lint")],
            ],
        );
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        assert!(
            matches!(ci, Some(Ci::Passed)),
            "the old failed attempt must not end the watch before the new attempt passes"
        );
    }

    #[test]
    fn a_check_rerun_waits_through_a_missing_failed_check_until_its_new_attempt_fails() {
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![job(red("test"), 11, 1), green("lint")],
                vec![green("lint")],
                vec![green("lint")],
                vec![job(pending("test"), 12, 1), green("lint")],
                vec![job(red("test"), 12, 1), green("lint")],
            ],
        );
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        let failed = failed_of(ci.expect("a re-run to watch"));
        assert_eq!(listed(&failed.own), ["test: https://head/test"]);
        assert!(!github.steps.contains(&"CI passed on abcdef0".to_string()));
    }

    #[test]
    fn a_check_rerun_does_not_pass_if_its_new_check_disappears_during_the_watch() {
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![job(red("test"), 11, 1), green("lint")],
                vec![job(pending("test"), 12, 1), green("lint")],
                vec![green("lint")],
            ],
        );
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let result =
            watch_without_hold().rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new());

        assert_eq!(
            result.err().expect("unverified CI").to_string(),
            "CI checks disappeared on abcdef0; cannot verify CI"
        );
    }

    #[test]
    fn a_check_rerun_uses_the_attempt_listed_before_the_request_when_failures_are_stale() {
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![job(red("test"), 21, 1), green("lint")],
                vec![job(green("test"), 21, 1), green("lint")],
                vec![job(green("test"), 21, 1), green("lint")],
                vec![job(pending("test"), 31, 1), green("lint")],
                vec![job(red("test"), 31, 1), green("lint")],
            ],
        );
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        let failed = failed_of(ci.expect("a re-run newer than the request-time listing"));
        assert_eq!(listed(&failed.own), ["test: https://head/test"]);
    }

    #[test]
    fn a_check_rerun_whose_check_never_returns_has_none_even_with_other_green_checks() {
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![job(red("test"), 11, 1), green("lint")],
                vec![green("lint")],
            ],
        );
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        assert!(ci.is_none());
        assert_eq!(
            github.steps.last().map(String::as_str),
            Some("no re-run appeared on abcdef0 within 60s")
        );
    }

    #[test]
    fn a_partial_rerun_cannot_pass_when_a_refused_failed_check_disappears() {
        let mut github = InMemory::new().refusing(2).listing(
            HEAD,
            vec![
                vec![job(red("test"), 11, 1), job(red("lint"), 21, 2)],
                vec![job(pending("test"), 12, 1), job(red("lint"), 21, 2)],
                vec![job(pending("test"), 12, 1), job(red("lint"), 21, 2)],
                vec![job(green("test"), 12, 1)],
            ],
        );
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1), job(red("lint"), 21, 2)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let result =
            watch_without_hold().rerun_through(&mut github, HEAD, None, &failed, Vec::new());

        assert!(
            !matches!(result, Ok(Some(Ci::Passed))),
            "the refused workflow's known failed lint check disappeared; CI cannot pass"
        );
    }

    #[test]
    fn a_check_rerun_asks_once_for_each_workflow_run() {
        let mut github = InMemory::new().listing(
            HEAD,
            vec![
                vec![
                    job(red("test"), 11, 1),
                    job(red("lint"), 12, 1),
                    job(red("build"), 21, 2),
                ],
                vec![
                    job(green("test"), 31, 1),
                    job(green("lint"), 32, 1),
                    job(green("build"), 41, 2),
                ],
            ],
        );
        let failed = FailedChecks {
            own: vec![
                job(red("test"), 11, 1),
                job(red("build"), 21, 2),
                job(red("lint"), 12, 1),
            ],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        assert!(matches!(ci, Some(Ci::Passed)));
        let mut reruns = github.reruns.clone();
        reruns.sort_unstable();
        assert_eq!(reruns, [1, 2]);
        assert_eq!(
            github.steps,
            [
                "re-running the failed checks on abcdef0: test, build, lint",
                "CI passed on abcdef0",
            ]
        );
    }

    #[test]
    fn a_check_rerun_never_reruns_a_workflow_run_off_the_watched_commit() {
        let mut without_listing = job(red("test"), 11, 999);
        without_listing.workflow_run = None;
        let mut mismatched = job(red("test"), 11, 999);
        mismatched.workflow_run = Some(WorkflowRun {
            id: 900,
            workflow_id: 10,
        });
        for spoofed in [without_listing, mismatched] {
            let mut github = InMemory::new().listing(HEAD, vec![vec![spoofed.clone()]]);
            let failed = FailedChecks {
                own: vec![spoofed],
                inherited: Vec::new(),
                on_base: Vec::new(),
            };

            let ci = watch_without_hold()
                .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
                .unwrap();

            assert!(ci.is_none());
            assert!(
                github.reruns.is_empty(),
                "unexpected re-runs: {:?}",
                github.reruns
            );
        }
    }

    #[test]
    fn an_abandoned_job_rerun_never_reruns_a_workflow_run_off_the_watched_commit() {
        let mut spoofed = job(red("wsl"), 1, 999);
        spoofed.workflow_run = None;
        let mut github = InMemory::new().listing(HEAD, vec![vec![spoofed.clone()]]);
        let failed = FailedChecks {
            own: vec![spoofed],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_abandoned_through(&mut github, HEAD, None, &failed)
            .unwrap();

        assert!(ci.is_none());
        assert!(
            github.reruns.is_empty(),
            "unexpected re-runs: {:?}",
            github.reruns
        );
    }

    #[test]
    fn an_abandoned_job_rerun_off_the_watched_commit_says_so_before_declining() {
        let mut spoofed = job(red("wsl"), 1, 999);
        spoofed.workflow_run = None;
        let mut github = InMemory::new().listing(HEAD, vec![vec![spoofed.clone()]]);
        let failed = FailedChecks {
            own: vec![spoofed],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_abandoned_through(&mut github, HEAD, None, &failed)
            .unwrap();

        assert!(ci.is_none());
        assert!(
            github.reruns.is_empty(),
            "unexpected re-runs: {:?}",
            github.reruns
        );
        assert!(
            github
                .steps
                .iter()
                .any(|line| line.contains("no workflow run")),
            "expected an off-commit decline line, got: {:?}",
            github.steps
        );
    }

    #[test]
    fn a_check_rerun_whose_first_request_is_refused_asks_no_more() {
        let mut github = InMemory::new().refusing(1).refusing(2).listing(
            HEAD,
            vec![vec![job(red("test"), 11, 1), job(red("build"), 21, 2)]],
        );
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1), job(red("build"), 21, 2)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        assert!(matches!(ci, Some(Ci::Failed(_))));
        assert_eq!(github.reruns.len(), 1);
        let refused = github.reruns[0];
        assert_eq!(
            github.steps[1],
            format!(
                "the failed checks on abcdef0 were not re-run: \
                 gh: HTTP 403: workflow run {refused} cannot be re-run"
            )
        );
    }

    #[test]
    fn an_empty_listing_is_not_a_new_attempt_when_a_later_request_is_refused() {
        let mut github = InMemory::new().refusing(2).listing(
            HEAD,
            vec![
                vec![job(red("test"), 11, 1), job(red("lint"), 21, 2)],
                Vec::new(),
                vec![job(red("test"), 11, 1), job(green("lint"), 22, 2)],
                vec![job(pending("test"), 12, 1), job(green("lint"), 22, 2)],
                vec![job(green("test"), 12, 1), job(green("lint"), 22, 2)],
            ],
        );
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1), job(red("lint"), 21, 2)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        assert!(matches!(ci, Some(Ci::Passed)));
        assert_eq!(github.reruns, [1, 2]);
    }

    #[test]
    fn a_refused_request_watches_pending_checks_and_classifies_inherited_failures() {
        let mut github = InMemory::new()
            .refusing(1)
            .listing(
                HEAD,
                vec![
                    vec![job(green("test"), 12, 1), job(pending("lint"), 22, 2)],
                    vec![job(green("test"), 12, 1), job(pending("lint"), 22, 2)],
                    vec![job(green("test"), 12, 1), job(red("lint"), 22, 2)],
                ],
            )
            .listing(BASE, vec![vec![red("lint")]]);
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        let failed = failed_of(ci.expect("current CI after refusal"));
        assert!(failed.own.is_empty());
        assert_eq!(listed(&failed.inherited), ["lint: https://head/lint"]);
        assert_eq!(listed(&failed.on_base), ["lint: https://head/lint"]);
        assert_eq!(github.reruns, [1]);
        assert!(
            github.steps.contains(
                &"CI on abcdef0: 1 still running out of 2 checks listed so far".to_string()
            )
        );
    }

    #[test]
    fn a_later_refusal_assesses_pending_and_red_checks_across_the_whole_head() {
        let mut github = InMemory::new().refusing(2).listing(
            HEAD,
            vec![
                vec![
                    job(red("test"), 11, 1),
                    job(red("lint"), 21, 2),
                    job(red("build"), 31, 3),
                ],
                vec![
                    job(green("test"), 12, 1),
                    job(green("lint"), 22, 2),
                    job(pending("build"), 32, 3),
                ],
                vec![
                    job(green("test"), 12, 1),
                    job(green("lint"), 22, 2),
                    job(pending("build"), 32, 3),
                ],
                vec![
                    job(green("test"), 12, 1),
                    job(green("lint"), 22, 2),
                    job(red("build"), 32, 3),
                ],
            ],
        );
        let failed = FailedChecks {
            own: vec![
                job(red("test"), 11, 1),
                job(red("lint"), 21, 2),
                job(red("build"), 31, 3),
            ],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        let failed = failed_of(ci.expect("current CI after refusal"));
        assert_eq!(listed(&failed.own), ["build: https://head/build"]);
        assert!(failed.inherited.is_empty());
        assert_eq!(github.reruns, [1, 2]);
        assert!(
            github.steps.contains(
                &"CI on abcdef0: 1 still running out of 3 checks listed so far".to_string()
            )
        );
    }

    #[test]
    fn interruption_stops_the_pending_watch_after_a_refused_request() {
        let mut github = InMemory::new()
            .refusing(1)
            .listing(HEAD, vec![vec![job(pending("test"), 12, 1)]])
            .interrupted_on_pause(1);
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let result =
            watch_without_hold().rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new());

        assert_eq!(
            result.err().expect("interrupted watch").to_string(),
            "interrupted"
        );
        assert_eq!(github.reruns, [1]);
    }

    #[test]
    fn checks_disappearing_during_a_refusal_watch_cannot_count_as_green() {
        let mut github = InMemory::new()
            .refusing(1)
            .listing(HEAD, vec![vec![job(pending("test"), 12, 1)], Vec::new()]);
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let result =
            watch_without_hold().rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new());

        assert_eq!(
            result.err().expect("unverified CI").to_string(),
            "CI checks disappeared on abcdef0; cannot verify CI"
        );
        assert_eq!(github.reruns, [1]);
    }

    #[test]
    fn a_check_rerun_whose_attempt_before_is_still_listed_after_the_grace_period_has_none() {
        let mut github = InMemory::new().listing(HEAD, vec![vec![job(red("test"), 11, 1)]]);
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: Vec::new(),
            on_base: Vec::new(),
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        assert!(ci.is_none());
        assert_eq!(github.reruns, [1]);
        assert_eq!(
            github.steps.last().map(String::as_str),
            Some("no re-run appeared on abcdef0 within 60s")
        );
    }

    #[test]
    fn a_check_rerun_waits_for_an_inherited_failure_sharing_a_workflow_run_to_be_rerun_too() {
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![
                    vec![job(red("test"), 11, 1), job(red("lint"), 12, 1)],
                    // The branch's own failure has a new attempt, but the
                    // Inherited failure's attempt before is still listed.
                    vec![job(pending("test"), 21, 1), job(red("lint"), 12, 1)],
                    vec![job(pending("test"), 21, 1), job(pending("lint"), 22, 1)],
                    vec![job(green("test"), 21, 1), job(red("lint"), 22, 1)],
                ],
            )
            .listing(
                BASE,
                vec![vec![check(
                    "lint",
                    Conclusion::Failure,
                    "https://base/lint",
                )]],
            );
        let failed = FailedChecks {
            own: vec![job(red("test"), 11, 1)],
            inherited: vec![job(red("lint"), 12, 1)],
            on_base: vec![check("lint", Conclusion::Failure, "https://base/lint")],
        };

        let ci = watch_without_hold()
            .rerun_through(&mut github, HEAD, Some(BASE), &failed, Vec::new())
            .unwrap();

        // The watch starts with test's new attempt and still waits for
        // lint's new result, classifying its failure as inherited.
        let failed = failed_of(ci.expect("a re-run to watch"));
        assert!(failed.own.is_empty());
        assert_eq!(listed(&failed.inherited), ["lint: https://head/lint"]);
        assert_eq!(github.reruns, [1]);
        assert_eq!(
            github.steps,
            [
                "re-running the failed checks on abcdef0: test",
                "CI on abcdef0: 2 still running out of 2 checks listed so far",
                "CI failed on abcdef0: lint",
            ]
        );
    }

    /// An Abandoned job's run, as GitHub ends one whose runner was lost.
    fn abandoned_job_run() -> JobRun {
        JobRun {
            conclusion: Conclusion::Failure,
            steps: vec![Conclusion::Success, Conclusion::Unfinished],
        }
    }

    #[test]
    fn a_watch_reads_steps_only_while_every_own_failure_may_yet_be_an_abandoned_job() {
        let lost = job(red("wsl"), 1, 900);
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![vec![
                    lost.clone(),
                    job(red("test"), 2, 900),
                    job(red("docs"), 3, 901),
                    job(green("build"), 4, 900),
                ]],
            )
            .job_run(1, abandoned_job_run());

        let failed = failed_of(
            watch_without_hold()
                .watch_through(&mut github, HEAD, None)
                .unwrap(),
        );

        // `test` failed on a step, so `docs` can change nothing.
        assert_eq!(github.job_reads, [1, 2]);
        assert!(!failed.own_failures_all_abandoned());

        // A failure that is no job concluded `failure` can't be re-run so.
        for other in [
            red("status"),
            job(
                check("lint", Conclusion::Cancelled, "https://head/lint"),
                3,
                901,
            ),
        ] {
            let mut github = InMemory::new()
                .listing(HEAD, vec![vec![lost.clone(), other]])
                .job_run(1, abandoned_job_run());

            let failed = failed_of(
                watch_without_hold()
                    .watch_through(&mut github, HEAD, None)
                    .unwrap(),
            );

            assert!(github.job_reads.is_empty());
            assert!(!failed.own_failures_all_abandoned());
        }
    }

    #[test]
    fn a_job_whose_steps_cannot_be_read_is_not_abandoned_and_ci_stays_red() {
        let mut github = InMemory::new()
            .listing(HEAD, vec![vec![job(red("wsl"), 1, 900)]])
            .job_read_failing(1);

        let failed = failed_of(
            watch_without_hold()
                .watch_through(&mut github, HEAD, None)
                .unwrap(),
        );

        assert_eq!(listed(&failed.own), ["wsl: https://head/wsl"]);
        assert!(!failed.own_failures_all_abandoned());
        assert_eq!(
            github.steps.last().map(String::as_str),
            Some(
                "couldn't read the steps of wsl on abcdef0: gh: HTTP 403: Resource not accessible"
            )
        );
    }

    #[test]
    fn own_failures_are_only_abandoned_jobs_when_each_is_one_whatever_is_inherited() {
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![vec![job(red("wsl"), 1, 900), job(red("lint"), 2, 901)]],
            )
            .listing(BASE, vec![vec![red("lint")]])
            .job_run(1, abandoned_job_run());

        let failed = failed_of(
            watch_without_hold()
                .watch_through(&mut github, HEAD, Some(BASE))
                .unwrap(),
        );

        assert!(failed.own_failures_all_abandoned());
        assert_eq!(github.job_reads, [1]);
        assert!(
            !failed_on_watch(vec![red("lint")], vec![red("lint")]).own_failures_all_abandoned()
        );
    }

    #[test]
    fn assessment_re_runs_abandoned_jobs_from_new_attempts_and_remembers_a_revisited_head() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut watch = Watch::new(&issue);
        let old = job(red("custom-release-smoke / wsl"), 1, 900);
        let new = job(green("custom-release-smoke / wsl"), 2, 900);
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![
                    vec![old.clone()],
                    vec![old.clone()],
                    vec![old.clone()],
                    vec![old.clone()],
                    vec![new.clone()],
                    vec![new],
                    vec![old],
                ],
            )
            .listing("another-head", vec![vec![green("test")]])
            .job_run(1, abandoned_job_run());

        assert!(matches!(
            watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap(),
            Ci::Passed
        ));
        assert!(matches!(
            watch
                .assess_through(&mut github, "another-head", None)
                .unwrap(),
            Ci::Passed
        ));
        let failed = failed_of(watch.assess_through(&mut github, HEAD, Some(BASE)).unwrap());
        assert_eq!(
            listed(&failed.own),
            ["custom-release-smoke / wsl: https://head/custom-release-smoke / wsl"]
        );
        assert_eq!(github.reruns, [900]);
        assert!(github.steps.contains(
            &"custom-release-smoke / wsl lost its runner on abcdef0; re-running it".to_string()
        ));
    }

    #[test]
    fn a_refused_or_unseen_abandoned_rerun_retains_the_original_red_assessment() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        for refused in [false, true] {
            let mut watch = Watch::new(&issue);
            let old = vec![job(red("wsl"), 1, 900), job(red("mac"), 3, 901)];
            let new = vec![job(green("wsl"), 2, 900), job(green("mac"), 4, 901)];
            let mut github = InMemory::new()
                .listing(
                    HEAD,
                    if refused {
                        vec![old.clone(), old.clone(), old, new]
                    } else {
                        vec![old]
                    },
                )
                .job_run(1, abandoned_job_run())
                .job_run(3, abandoned_job_run());
            if refused {
                github = github.refusing(901);
            }

            let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());

            assert_eq!(
                listed(&failed.own),
                ["wsl: https://head/wsl", "mac: https://head/mac"]
            );
            assert_eq!(failed.own[0].job.unwrap().check_run, 1);
            assert_eq!(github.reruns, [900, 901]);
            if refused {
                assert_eq!(
                    github.reads_of(HEAD),
                    3,
                    "refusal must retain the original assessment despite green checks now being available"
                );
                assert!(matches!(
                    watch.assess_through(&mut github, HEAD, None).unwrap(),
                    Ci::Passed
                ));
            } else {
                assert_eq!(
                    github.steps.last().map(String::as_str),
                    Some("no re-run appeared on abcdef0 within 60s")
                );
                assert_eq!(
                    listed(&failed_of(watch.assess_through(&mut github, HEAD, None).unwrap()).own),
                    ["wsl: https://head/wsl", "mac: https://head/mac"]
                );
            }
            assert_eq!(github.reruns, [900, 901]);
        }
    }

    #[test]
    fn a_refused_check_rerun_uses_fresh_observations_after_a_completed_repair() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut watch = Watch::new(&issue);
        let old = job(red("test"), 1, 900);
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![
                    vec![old.clone()],
                    vec![old.clone()],
                    vec![old],
                    vec![job(green("test"), 2, 900)],
                ],
            )
            .refusing(900);
        let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());
        watch.after_repair(HEAD.to_string(), failed);

        assert!(matches!(
            watch.assess_through(&mut github, HEAD, None).unwrap(),
            Ci::Passed
        ));
        assert_eq!(github.reruns, [900]);
        assert_eq!(github.reads_of(HEAD), 4);
    }

    #[test]
    fn mixed_own_failures_are_assessed_without_an_abandoned_job_rerun() {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut watch = Watch::new(&issue);
        let mut github = InMemory::new()
            .listing(
                HEAD,
                vec![vec![job(red("wsl"), 1, 900), job(red("test"), 2, 901)]],
            )
            .job_run(1, abandoned_job_run());

        let failed = failed_of(watch.assess_through(&mut github, HEAD, None).unwrap());

        assert_eq!(
            listed(&failed.own),
            ["wsl: https://head/wsl", "test: https://head/test"]
        );
        assert!(github.reruns.is_empty());
        assert_eq!(github.job_reads, [1, 2]);
    }

    #[test]
    fn a_failed_job_with_no_failed_step_and_a_step_not_completed_is_abandoned() {
        let job = |conclusion: Conclusion, steps: &[Conclusion]| JobRun {
            conclusion,
            steps: steps.to_vec(),
        };
        use Conclusion::{Failure, Skipped, Success, Unfinished};

        // As run 39469875996 lost its runner: set-up done, a step still in
        // progress, the rest pending.
        assert!(is_abandoned(&job(
            Failure,
            &[Success, Unfinished, Unfinished, Unfinished]
        )));
        assert!(!is_abandoned(&job(Failure, &[Success, Failure, Skipped])));
        assert!(!is_abandoned(&job(
            Failure,
            &[Success, Failure, Unfinished]
        )));
        assert!(!is_abandoned(&job(Failure, &[Success, Success])));
        assert!(!is_abandoned(&job(Failure, &[])));
        assert!(!is_abandoned(&job(
            Conclusion::Cancelled,
            &[Success, Unfinished]
        )));
    }

    #[test]
    fn an_interrupt_during_a_pause_fails_the_watch() {
        let mut github = InMemory::new()
            .listing(HEAD, vec![vec![pending("test")]])
            .interrupted_on_pause(1);

        let error = watch_without_hold()
            .watch_through(&mut github, HEAD, Some(BASE))
            .err()
            .expect("the watch to fail");

        assert_eq!(error.to_string(), "interrupted");
    }
}

#[cfg(test)]
mod description_checks {
    use super::*;

    fn failed(name: &str, url: Option<&str>) -> Check {
        Check {
            name: name.to_string(),
            conclusion: Conclusion::Failure,
            url: url.map(str::to_string),
            job: None,
            workflow_run: None,
        }
    }

    #[test]
    fn a_description_list_breaks_closing_references_without_hiding_the_check() {
        let list = description_check_list(&[
            failed(
                "Fixes: #15\nresolves acme/widgets#8",
                Some("https://ci.example/failed"),
            ),
            failed("gate", Some("https://ci.example/run closes #4")),
            failed("hotfixes #1", Some("https://ci.example/hot")),
            failed("fixes\u{00a0}#9", None),
            failed("café · fixes #3", None),
            failed("test", None),
        ]);
        assert!(list.contains("Fixes: \\#15"), "{list}");
        assert!(list.contains("resolves acme/widgets\\#8"), "{list}");
        assert!(list.contains("closes \\#4"), "{list}");
        assert!(list.contains("fixes \\#9"), "{list}");
        assert!(list.contains("café · fixes \\#3"), "{list}");
        assert!(!list.contains("fixes #3"), "{list}");
        assert!(
            list.contains("hotfixes #1: https://ci.example/hot"),
            "{list}"
        );
        assert!(list.contains("- test\n"), "{list}");
        assert!(list.contains("https://ci.example/failed"), "{list}");
        assert!(!list.contains("Fixes: #15"), "{list}");
        assert!(!list.contains("resolves acme/widgets#8"), "{list}");
        assert!(!list.contains("closes #4"), "{list}");
        assert!(
            !list.contains('\n') || list.lines().all(|line| !line.starts_with("resolves")),
            "{list}"
        );
    }
}
