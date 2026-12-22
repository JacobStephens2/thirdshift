//! The Pass seam: what a Pass's gates, which
//! decide before any work whether it is skipped, read and change of GitHub,
//! what an Architect run's conclusion after its Architecture review does,
//! viewing and labelling the issue the review ended on, and what a pass
//! does outside itself around them: recording its skip or its start,
//! checking its Harness, pulling the Launch directory, running the
//! Architecture review session, and dispatching the issue it ends on.
//! [`LaunchAndGitHub`] does each through `gh`, the Ready issue search, the
//! interrupt flag, the progress lines, the logs, the Harness check, the
//! Launch directory, the review's worktree and its [`Sessions`], and
//! [`run::run_to_end`]; [`InMemory`], in tests, from memory, recording each
//! call.

use std::fmt::Display;
use std::path::{Path, PathBuf};

use crate::github::{DraftAdvisory, ReproductionUpdate, SecurityRecord, SecurityRecords};
use crate::security::reproduction::Reproduction;
use anyhow::Result;

use crate::asks::{Asks, Flags};
use crate::branch::FirstPrBodies;
use crate::command_limit::PassKind;
use crate::config::UserConfig;
use crate::git::Git;
use crate::github::{GitHub, Issue, ListedIssue};
use crate::harness::{Choice, ChosenBy};
use crate::interrupt;
use crate::issue::{IssueUrl, Repo};
use crate::issue_route::Selection;
use crate::labels::{Edit, Label};
use crate::launch::BaseBranch;
use crate::logs::failure_limit::FailureCount;
use crate::logs::{self, Pass, Work};
use crate::progress;
use crate::ready::{self, PickupOrder, PriorityIssue, ReadyIssue};
use crate::reservation::Reservation;
use crate::run::{self, Ended, StartedBy};
use crate::session::{Kind, Logs, Purpose, Sessions};
use crate::worktree::ReviewWorktree;

/// What a pass dispatches, as `thirdshift <Issue URL>` would run it, but on
/// the pass's Base branch `base`, whatever the Launch directory has checked
/// out.
pub enum Dispatch<'a> {
    SecurityFix {
        issue: &'a IssueUrl,
        is_spec: bool,
        base: &'a str,
        finding: &'a crate::security::RecordedFinding,
    },
    /// An Architect run's Architect plan.
    ArchitectPlan { plan: &'a IssueUrl, base: &'a str },
    /// The Ready issue a Pickup run took, a Spec or not, as `is_spec` says.
    ReadyIssue {
        issue: &'a IssueUrl,
        is_spec: bool,
        base: &'a str,
        claim_generation: usize,
        first_pr_bodies: &'a FirstPrBodies,
        /// The labels the Ready issue search already read.
        labels: &'a crate::labels::Labels,
    },
}

/// What Pickup found when checking a reserved issue's route before dispatch.
pub enum ReadyRoute {
    Normal,
    Checked,
    Skip(String),
}

/// What a pass's gates, and an Architect run's conclusion, read and change of
/// its repository on GitHub, whether the run is interrupted, and where their
/// progress lines go; and what the pass records in the logs, the check of
/// its Harness, the Launch directory's pull, the Architecture review
/// session, and the run it dispatches.
pub trait Outside {
    /// What holds an issue reserved on origin, released when it is
    /// dropped.
    type Reservation;
    /// Every open issue in the repository labelled `label`.
    fn open_issues(&mut self, label: Label) -> Result<Vec<ListedIssue>>;
    /// Every closed issue in the repository labelled `label`.
    fn closed_issues(&mut self, label: Label) -> Result<Vec<ListedIssue>>;
    /// `issue`'s title, state, labels and when it was created.
    fn issue(&mut self, issue: &IssueUrl) -> Result<Issue>;
    /// Make `edit`.
    fn apply(&mut self, edit: &Edit) -> Result<()>;
    /// Reserve `issue`, which the pass published and is about to mark ready
    /// and dispatch, on origin, as a Pickup run reserves the Ready issue it
    /// takes, so an overlapping Pickup run passes it over. Fails if another
    /// run holds it.
    fn reserve(&mut self, issue: &IssueUrl) -> Result<Self::Reservation>;
    /// Whether the run was interrupted.
    fn interrupted(&mut self) -> bool;
    /// The repository's Ready issue at `order`'s end of the issue numbers,
    /// if it has one, by the Ready issue search, with its lines on the
    /// issues passed over. With `past`, an issue already tried, only the
    /// issues after it in `order` are searched.
    fn ready_issue(
        &mut self,
        order: PickupOrder,
        past: Option<u64>,
        first_pr_bodies: &mut FirstPrBodies,
    ) -> Result<Option<ReadyIssue>>;
    /// The lowest-numbered issue that goes before an Architect run: Ready
    /// or meeting every Ready issue condition except settling.
    fn before_architect(&mut self) -> Result<Option<PriorityIssue>>;
    /// Hand on the progress line `line`.
    fn step(&mut self, line: String);
    /// Record that `pass` was skipped for `reason`.
    fn skipped(&mut self, pass: Pass, reason: &dyn Display);
    /// Keep the failures `pass`'s Failure limit gate counted, for the Fleet
    /// check.
    fn failure_count(&mut self, pass: Pass, count: FailureCount);
    /// Hand on `line` as a progress line and record it in the Activity
    /// log, once per change: Architect idea `issue` carries `needs-triage`
    /// and a label that keeps the Triage Pass from taking it, so it does
    /// not hold off an Architect run.
    fn conflicted_architect_idea(&mut self, issue: u64, line: String);
    /// Check the Harness, Model and Effort the pass's sessions, and the run
    /// it dispatches, run on, failing if they can't run. If it `dispatches`
    /// a run, or may, check those of that run's Security review too, where
    /// they differ.
    fn check_harness(&mut self, dispatches: bool) -> Result<()>;
    /// Settle an issue's named route, or check Plan usage for its ordinary route
    /// when admission was deferred until selection.
    fn check_ready_route(&mut self, issue: &ListedIssue) -> Result<ReadyRoute>;
    /// Record that the pass started `work`, on the Harness it checked.
    fn started(&mut self, work: Work);
    /// Request the prepared Base branch's checkout update: only a warning
    /// if it cannot fast-forward to its sampled origin commit.
    fn pull(&mut self);
    /// Run the Architecture review session of the Base branch `base` on
    /// `prompt`, on the Harness the pass checked, to its final message,
    /// handing on the progress line `starting` once it is ready to start it,
    /// then `conclude` on this seam and that message, while the session is
    /// still open: a failure of `conclude` after a session left background
    /// work to be killed names that work too. Returns what `conclude` came
    /// to, with the session's Session trace, if it has one.
    fn review<T>(
        &mut self,
        base: &str,
        starting: String,
        prompt: &str,
        conclude: impl FnOnce(&mut Self, Option<&str>) -> Result<T>,
    ) -> (Result<T>, Option<PathBuf>);
    /// Check Node.js before a Security audit needs its validators.
    fn check_node(&mut self) -> Result<()>;
    /// Audit the Base branch in a disposable checkout and validate its artifacts.
    fn audit(&mut self, base: &str) -> crate::security::audit::Attempt;
    /// Private advisory or issue records in every state.
    fn security_records(&mut self) -> Result<SecurityRecords>;
    /// Whether the repository has Issues turned on, and so can hold a
    /// Security fix Ticket; a Security run reads it before its first session.
    fn has_issues(&mut self) -> Result<bool>;
    /// Whether origin's prepared Base branch is the last completed audit's commit.
    fn base_unchanged_since_security_audit(&mut self) -> Result<bool>;
    fn close_unreproduced_security_findings(&self) -> bool;
    /// Record one finding in the repository's private storage.
    fn create_security_record(
        &mut self,
        records: &SecurityRecords,
        finding: &DraftAdvisory,
    ) -> Result<SecurityRecord>;
    /// Reproduce the finding read from this record, in a fresh checkout.
    fn reproduce(
        &mut self,
        record: &SecurityRecord,
        number: usize,
    ) -> (Result<Reproduction>, Option<PathBuf>);
    /// Write only a completed reproduction to its private record.
    fn update_security_record(
        &mut self,
        record: &SecurityRecord,
        reproduction: &Reproduction,
        unreproduced_trace: Option<&Path>,
    ) -> Result<ReproductionUpdate>;
    /// Publish the fix for `record`, its finding at `url`, and mark it
    /// ready, having reserved it on origin first, as [`Self::reserve`] does.
    fn publish_security_fix(
        &mut self,
        base: &str,
        record: &SecurityRecord,
        url: &str,
    ) -> (Result<(IssueUrl, Self::Reservation)>, Option<PathBuf>);
    fn link_security_fix(&mut self, record: &SecurityRecord, issue: &IssueUrl) -> Result<()>;
    /// Record the dispatch's ending in its private record, even after interruption.
    fn record_security_fix_ending(
        &mut self,
        record: &SecurityRecord,
        issue: &IssueUrl,
        succeeded: bool,
    ) -> Result<()>;
    /// Re-run the private record's proof-of-concept test against the merged
    /// Base branch `base`, now that it merged as `pr_url`, in the
    /// reproduction sandbox.
    fn recheck_security_fix(
        &mut self,
        base: &str,
        record: &SecurityRecord,
        pr_url: &str,
    ) -> (Result<crate::security::close::Check>, Option<PathBuf>);
    /// Name `pr_url` in the private record, then close it. Nothing is published.
    fn close_security_record(
        &mut self,
        record: &SecurityRecord,
        issue: &IssueUrl,
        pr_url: &str,
    ) -> Result<()>;
    /// Note why the finding was left open, keeping it for the Day shift.
    fn note_security_close_left_open(
        &mut self,
        record: &SecurityRecord,
        issue: &IssueUrl,
        reason: &str,
    ) -> Result<()>;
    /// Run `dispatch` to its end, on the Harness the pass checked.
    fn dispatch(&mut self, dispatch: Dispatch) -> Ended;
}

/// The repository `repo` on GitHub, from its Launch directory `launch`, with
/// the logs, the pass's Harness choice `harness`, and the command's `flags`
/// and the User config `config`, which ask the run it dispatches.
pub struct LaunchAndGitHub<'a> {
    pub skip_authors: &'a crate::skip_authors::SkipAuthors,
    pub authors: &'a [String],
    pub launch: &'a Git,
    pub base: &'a BaseBranch,
    pub repo: &'a Repo,
    /// Settled on the Harness's names for its Model and Effort once
    /// checked.
    pub harness: &'a mut Choice,
    pub flags: &'a Flags,
    pub config: &'a UserConfig,
    /// What the run it dispatches runs its Security review on instead of
    /// `harness`, if anything, once [`Outside::check_harness`] has checked
    /// it.
    pub security_review_harness: Option<Choice>,
}

impl LaunchAndGitHub<'_> {
    fn check_choice(
        flags: &Flags,
        config: &UserConfig,
        choice: &mut Choice,
        dispatches: bool,
    ) -> Result<Option<Choice>> {
        let mut security = flags
            .security_review_harness(config, choice)
            .filter(|_| dispatches);
        let mut default = (dispatches && flags.security_review(config))
            .then(|| Choice::of(&crate::harness::Asked::default(), &config.harness));
        if choice.chosen_by == ChosenBy::IssueLabel
            && let (Some(primary), Some(default)) = (&mut security, &mut default)
        {
            let router =
                crate::plan_usage::router::Router::of(config, choice, Some(primary), Some(default));
            let candidates = router.candidates(true);
            if candidates.len() > 1 {
                choice.check()?;
                for candidate in candidates {
                    let mut review = candidate.choice.clone();
                    if !review.runs_as(primary) || primary.chosen_by == ChosenBy::Routes {
                        review.chosen_by = ChosenBy::Routes;
                    }
                    if review.runs_as(choice) {
                        return Ok(Some(Choice {
                            chosen_by: review.chosen_by,
                            ..choice.clone()
                        }));
                    }
                    if review.check_without_probe().is_ok() {
                        return Ok(Some(review));
                    }
                    interrupt::check()?;
                }
                primary.check_security_review(default)?;
                return Ok(security);
            }
        }
        choice.check_with_security_review(&mut security, default.as_mut())?;
        Ok(security)
    }

    /// A Ready issue labelled `security-finding` or `security-fix` starts on
    /// the Security routes, as a dispatched Security fix does. The command's
    /// Harness, Model or Effort still wins.
    fn ready_issue_choice(&self, labels: &crate::labels::Labels) -> Choice {
        if self.harness.chosen_by == ChosenBy::IssueLabel
            || !crate::asks::issue_uses_security_routes(labels)
        {
            return self.harness.clone();
        }
        self.flags
            .security_fix_harness(self.config, self.flags.security_harness(self.config))
    }
}

impl Outside for LaunchAndGitHub<'_> {
    type Reservation = Reservation;

    fn open_issues(&mut self, label: Label) -> Result<Vec<ListedIssue>> {
        GitHub::new().open_issues_labelled(&self.repo.slug(), label)
    }

    fn closed_issues(&mut self, label: Label) -> Result<Vec<ListedIssue>> {
        GitHub::new().closed_issues_labelled(&self.repo.slug(), label)
    }

    fn issue(&mut self, issue: &IssueUrl) -> Result<Issue> {
        GitHub::new().issue(issue)
    }

    fn apply(&mut self, edit: &Edit) -> Result<()> {
        edit.apply(&GitHub::new())
    }

    fn reserve(&mut self, issue: &IssueUrl) -> Result<Reservation> {
        Reservation::of_published(self.launch, issue)
    }

    fn interrupted(&mut self) -> bool {
        interrupt::requested()
    }

    fn ready_issue(
        &mut self,
        order: PickupOrder,
        past: Option<u64>,
        first_pr_bodies: &mut FirstPrBodies,
    ) -> Result<Option<ReadyIssue>> {
        let mut past = past;
        while let Some(ready) = ready::first(
            self.launch,
            self.repo,
            self.config,
            order,
            past,
            self.authors,
            first_pr_bodies,
        )? {
            if let Some(reason) = self
                .skip_authors
                .reason(&GitHub::new(), &ready.listed.issue)?
            {
                progress::step(format!(
                    "#{} passed over: {reason}",
                    ready.listed.issue.number
                ));
                past = Some(ready.listed.issue.number);
            } else {
                return Ok(Some(ready));
            }
        }
        Ok(None)
    }

    fn before_architect(&mut self) -> Result<Option<PriorityIssue>> {
        ready::before_architect(self.launch, self.repo, self.config, self.authors)
    }

    fn step(&mut self, line: String) {
        progress::step(line);
    }

    fn skipped(&mut self, pass: Pass, reason: &dyn Display) {
        logs::skipped(pass, self.repo, reason);
    }

    fn failure_count(&mut self, pass: Pass, count: FailureCount) {
        logs::failure_count(pass, self.repo, count);
    }

    fn conflicted_architect_idea(&mut self, issue: u64, line: String) {
        progress::step(line.clone());
        logs::conflicted_architect_idea(self.repo, issue, &line);
    }

    fn check_harness(&mut self, dispatches: bool) -> Result<()> {
        self.security_review_harness =
            Self::check_choice(self.flags, self.config, self.harness, dispatches)?;
        Ok(())
    }

    fn check_ready_route(&mut self, issue: &ListedIssue) -> Result<ReadyRoute> {
        let exhaustion =
            |choice: &Choice| crate::plan_usage::pass_exhaustion(self.config, choice, false);
        let (label, mut choice) = match self.config.issue_routes.select(
            &GitHub::new(),
            issue,
            &self.flags.harness,
            &self.config.harness,
        )? {
            Selection::Normal => {
                return Ok(if self.config.issue_routes.is_empty() {
                    ReadyRoute::Normal
                } else if let Some(reason) = exhaustion(self.harness) {
                    ReadyRoute::Skip(reason.to_string())
                } else {
                    ReadyRoute::Normal
                });
            }
            Selection::Skip(reason) => return Ok(ReadyRoute::Skip(reason)),
            Selection::Named { label, choice } => (label, choice),
        };
        if let Some(reason) = exhaustion(&choice) {
            return Ok(ReadyRoute::Skip(format!("{label}: {reason}")));
        }
        let model = choice.model.clone();
        let security = match Self::check_choice(self.flags, self.config, &mut choice, true) {
            Ok(security) => security,
            Err(error) => {
                interrupt::check()?;
                return Ok(ReadyRoute::Skip(format!("{label} cannot run: {error:#}")));
            }
        };
        if choice.model != model
            && let Some(reason) = exhaustion(&choice)
        {
            return Ok(ReadyRoute::Skip(format!("{label}: {reason}")));
        }
        progress::step(format!("#{} uses {label}: {choice}", issue.issue.number));
        *self.harness = choice;
        self.security_review_harness = security;
        Ok(ReadyRoute::Checked)
    }

    fn started(&mut self, work: Work) {
        logs::started(work, self.harness);
    }

    fn pull(&mut self) {
        self.base.pull();
    }

    /// The session runs in its own worktree, detached at `base`'s head on
    /// origin, which is removed once `conclude` is done.
    fn review<T>(
        &mut self,
        base: &str,
        starting: String,
        prompt: &str,
        conclude: impl FnOnce(&mut Self, Option<&str>) -> Result<T>,
    ) -> (Result<T>, Option<PathBuf>) {
        let worktree =
            match ReviewWorktree::create(self.launch, &self.repo.name, base, PassKind::Architect) {
                Ok(worktree) => worktree,
                Err(error) => return (Err(error), None),
            };
        let logs = Logs::of_architect_run(self.repo);
        // Cloned, so the conclusion can take the seam itself.
        let harness = self.harness.clone();
        let concluded = Sessions::within(&logs, worktree.path(), &harness, |sessions| {
            progress::step(starting);
            let final_message = sessions.run_to_final_message(
                Purpose::Ordinary,
                Kind::ArchitectureReview,
                prompt,
            )?;
            conclude(self, final_message.as_deref())
        });
        // Removed once the review is concluded.
        drop(worktree);
        concluded
    }

    fn check_node(&mut self) -> Result<()> {
        crate::security::audit::check_node()
    }

    fn audit(&mut self, base: &str) -> crate::security::audit::Attempt {
        logs::stage(logs::Stage::SecurityAudit);
        crate::security::audit::run(self.launch, self.repo, base, self.harness)
    }

    fn security_records(&mut self) -> Result<SecurityRecords> {
        GitHub::new().security_records(&self.repo.slug())
    }

    fn has_issues(&mut self) -> Result<bool> {
        GitHub::new().has_issues(&self.repo.slug())
    }

    fn base_unchanged_since_security_audit(&mut self) -> Result<bool> {
        Ok(
            crate::security::audit::last_commit(self.repo, self.base.name())?.as_deref()
                == Some(self.base.origin_commit()),
        )
    }

    fn close_unreproduced_security_findings(&self) -> bool {
        self.config.security_close_unreproduced
    }

    fn create_security_record(
        &mut self,
        records: &SecurityRecords,
        finding: &DraftAdvisory,
    ) -> Result<SecurityRecord> {
        GitHub::new().create_security_record(&self.repo.slug(), records, finding)
    }

    fn reproduce(
        &mut self,
        record: &SecurityRecord,
        number: usize,
    ) -> (Result<Reproduction>, Option<PathBuf>) {
        logs::stage(logs::Stage::SecurityReproduction);
        crate::security::reproduction::run(
            self.launch,
            self.repo,
            record,
            number,
            self.harness,
            self.config.security_close_unreproduced,
        )
    }

    fn update_security_record(
        &mut self,
        record: &SecurityRecord,
        reproduction: &Reproduction,
        unreproduced_trace: Option<&Path>,
    ) -> Result<ReproductionUpdate> {
        GitHub::new().save_security_reproduction(
            &self.repo.slug(),
            record,
            reproduction,
            unreproduced_trace,
        )
    }

    /// The run's asks are the Architect plan's or the Ready issue's, from
    /// the command's flags and the User config, on the checked Harness.
    fn dispatch(&mut self, dispatch: Dispatch) -> Ended {
        let pickup = match &dispatch {
            Dispatch::ReadyIssue {
                claim_generation,
                first_pr_bodies,
                ..
            } => Some((*claim_generation, *first_pr_bodies)),
            Dispatch::SecurityFix { .. } | Dispatch::ArchitectPlan { .. } => None,
        };
        let security_fix_findings = match &dispatch {
            Dispatch::SecurityFix { finding, .. } => std::slice::from_ref(*finding),
            Dispatch::ArchitectPlan { .. } | Dispatch::ReadyIssue { .. } => &[],
        };
        let harness = match &dispatch {
            Dispatch::SecurityFix { .. } => self
                .flags
                .security_fix_harness(self.config, self.harness.clone()),
            Dispatch::ArchitectPlan { .. } => self.harness.clone(),
            Dispatch::ReadyIssue { labels, .. } => {
                let mut choice = self.ready_issue_choice(labels);
                if !choice.runs_as(self.harness)
                    && let Err(error) = choice.check()
                {
                    return Ended {
                        outcome: Err(error.into()),
                        base_fix: None,
                        advice: Vec::new(),
                    };
                }
                choice
            }
        };
        let (issue, asks, base, is_spec) = match dispatch {
            Dispatch::SecurityFix {
                issue,
                is_spec,
                base,
                ..
            }
            | Dispatch::ReadyIssue {
                issue,
                is_spec,
                base,
                ..
            } => (
                issue,
                Asks::of_ready_issue(issue, is_spec, self.flags, self.config),
                base,
                is_spec,
            ),
            Dispatch::ArchitectPlan { plan, base } => (
                plan,
                Asks::of_architect_plan(plan, self.flags, self.config),
                base,
                false, // The Run's launch checks discover an Architect plan's Tickets.
            ),
        };
        let mut asks = Asks {
            harness,
            security_review_harness: self.security_review_harness.clone(),
            ..asks
        };
        logs::dispatching(
            if is_spec {
                Work::SpecRun(issue)
            } else {
                Work::Run(issue)
            },
            &asks.harness,
            security_fix_findings,
        );
        let started_by = if let Some((claim_generation, first_pr_bodies)) = pickup {
            StartedBy::Pickup {
                base,
                skip_authors: self.skip_authors,
                authors: self.authors,
                claim_generation,
                first_pr_bodies,
            }
        } else {
            StartedBy::Dispatch {
                base,
                authors: self.authors,
            }
        };
        let ended = run::run_to_end(issue, &mut asks, started_by);
        logs::dispatch_ended(&ended);
        ended
    }

    fn publish_security_fix(
        &mut self,
        base: &str,
        record: &SecurityRecord,
        url: &str,
    ) -> (Result<(IssueUrl, Reservation)>, Option<PathBuf>) {
        logs::stage(logs::Stage::SecurityFixPublishing);
        crate::security::fixing::publish(self.launch, self.repo, base, record, url, self.harness)
    }

    fn link_security_fix(&mut self, record: &SecurityRecord, issue: &IssueUrl) -> Result<()> {
        GitHub::new().link_security_fix(&self.repo.slug(), record, issue)
    }

    fn record_security_fix_ending(
        &mut self,
        record: &SecurityRecord,
        issue: &IssueUrl,
        succeeded: bool,
    ) -> Result<()> {
        GitHub::new().completion().record_security_fix_ending(
            &self.repo.slug(),
            record,
            issue,
            succeeded,
        )
    }

    fn recheck_security_fix(
        &mut self,
        base: &str,
        record: &SecurityRecord,
        pr_url: &str,
    ) -> (Result<crate::security::close::Check>, Option<PathBuf>) {
        logs::stage(logs::Stage::SecurityCloseCheck);
        crate::security::close::recheck(self.launch, self.repo, base, pr_url, record, self.harness)
    }

    fn close_security_record(
        &mut self,
        record: &SecurityRecord,
        issue: &IssueUrl,
        pr_url: &str,
    ) -> Result<()> {
        GitHub::new().close_security_record(&self.repo.slug(), record, issue, pr_url)
    }

    fn note_security_close_left_open(
        &mut self,
        record: &SecurityRecord,
        issue: &IssueUrl,
        reason: &str,
    ) -> Result<()> {
        GitHub::new().note_security_close_left_open(&self.repo.slug(), record, issue, reason)
    }
}

#[cfg(test)]
pub use in_memory::{Call, InMemory, PR_URL, ready_for_review, widgets};

#[cfg(test)]
mod in_memory {
    use std::fmt::Display;
    use std::path::{Path, PathBuf};

    use anyhow::{Result, anyhow, bail};

    use super::{Dispatch, FirstPrBodies, Outside, ReadyRoute};
    use crate::github::{DraftAdvisory, ReproductionUpdate, SecurityRecord, SecurityRecords};
    use crate::github::{Issue, ListedIssue};
    use crate::issue::{IssueUrl, Repo};
    use crate::labels::{Edit, Label, Labels};
    use crate::logs::failure_limit::FailureCount;
    use crate::logs::{Pass, Work};
    use crate::ready::{PickupOrder, ReadyIssue};
    use crate::run::{Ended, Goal, Reached};
    use crate::security::reproduction::{Outcome, Reproduction};
    use serde_json::{Value, json};

    /// A call a pass made outside itself, in the order it made it.
    #[derive(Debug, PartialEq, Eq)]
    pub enum Call {
        /// They listed the open issues with this label.
        Open(&'static str),
        /// They listed the closed issues with this label.
        Closed(&'static str),
        /// They viewed this issue.
        View(u64),
        /// They reserved this issue on origin.
        Reserve(u64),
        /// They applied an Edit to this issue, taking `off` off it and
        /// putting `on` on it, which leaves it with `labels`.
        Edit {
            issue: u64,
            off: Vec<&'static str>,
            on: Vec<&'static str>,
            labels: Vec<String>,
        },
        /// They asked for the Ready issue.
        ReadySearch,
        /// They asked for the Ready issue after this one, in their order.
        ReadySearchPast(u64),
        /// They handed on this progress line.
        Step(String),
        /// It recorded that it was skipped, for this reason.
        Skipped(String),
        /// It noted this Architect idea's conflicting labels, on its
        /// progress output and in the Activity log.
        ConflictedArchitectIdea(String),
        /// It checked its Harness, Model and Effort.
        HarnessCheck,
        /// It checked Node.js for the Security audit validators.
        NodeCheck,
        /// It ran and validated the Security audit of this Base branch.
        SecurityAudit(String),
        /// It listed private advisories in every state.
        AdvisoryList,
        /// It read whether the repository accepts issues.
        HasIssues,
        /// It compared the Base branch with the completed audit history.
        AuditHistory,
        /// It recorded this fingerprint privately.
        CreateAdvisory(String),
        /// It tried to reproduce this private record, in sequence.
        Reproduce(String),
        /// It wrote a completed reproduction to this private record.
        UpdateSecurityRecord(String),
        PublishSecurityFix(String),
        LinkSecurityFix(u64),
        SecurityFixEnding {
            issue: u64,
            succeeded: bool,
        },
        /// It re-ran this private record's proof-of-concept test against
        /// this Base branch before closing it.
        RecheckSecurityFix {
            record: String,
            base: String,
        },
        /// It named this pull request in the fix issue's private record,
        /// then closed the record.
        CloseSecurityRecord {
            issue: u64,
            pr: String,
        },
        /// It noted why the fix issue's finding was left open.
        NoteSecurityCloseLeftOpen {
            issue: u64,
            reason: String,
        },
        DispatchSecurityFix {
            issue: u64,
            is_spec: bool,
            base: String,
        },
        /// It recorded that it started work: on this issue, for a Pickup
        /// run, or on its repository, for an Architect run.
        Started(Option<u64>),
        /// It requested the prepared Base branch's checkout update.
        Pull,
        /// It ran the Architecture review session of this Base branch on
        /// this prompt, handing on its starting line next.
        Review {
            base: String,
            prompt: String,
        },
        /// It dispatched this Ready issue, a Spec or not, on this Base
        /// branch.
        DispatchReadyIssue {
            issue: u64,
            is_spec: bool,
            base: String,
        },
        /// It dispatched this Architect plan on this Base branch.
        DispatchPlan {
            plan: u64,
            base: String,
        },
    }

    /// A repository in memory: its issues, filed by label, open or
    /// closed, the issues it can view, the Ready issue search's answer, the
    /// issues whose Edits fail, and whether the run was interrupted; with
    /// whether the Harness check fails, how the Architecture review session
    /// ends, and how a dispatched run ends.
    pub struct InMemory {
        /// Each issue, filed under the label a listing finds it by.
        filed: Vec<Filed>,
        /// Each issue it can view, by number. Viewing any other fails.
        viewable: Vec<(u64, Issue)>,
        /// Whether the run was interrupted.
        interrupted: bool,
        /// Whether listing the closed issues fails.
        closed_listing_fails: bool,
        /// Whether listing the open issues fails.
        open_listing_fails: bool,
        /// The number of each issue an Edit to fails.
        failing_edits: Vec<u64>,
        /// The number of each issue another run holds reserved on origin.
        reserved_elsewhere: Vec<u64>,
        /// The Ready issue search's answers: each issue, and whether it is
        /// a Spec. A search takes the first in its order.
        ready: Vec<(ListedIssue, bool)>,
        /// Whether the Harness check fails.
        harness_failing: bool,
        node_failing: bool,
        audit_findings: Vec<DraftAdvisory>,
        audit_error: Option<String>,
        advisories: Vec<Value>,
        finding_issues: Option<Vec<Value>>,
        /// Whether the repository accepts issues, or the cause reading
        /// that fails with.
        has_issues: Result<bool, String>,
        unchanged_base: bool,
        /// The Architecture review session's final message, if it has one,
        /// or the cause it fails with.
        review: Result<Option<String>, String>,
        /// The Architecture review session's Session trace.
        session_log: Option<PathBuf>,
        /// How the run dispatched ends.
        ending: Option<Ended>,
        /// How the close recheck ends, or the cause it fails with.
        close_check: Option<crate::security::close::Check>,
        close_check_error: Option<String>,
        /// Whether closing the record, or noting why it stays open, fails.
        close_failing: bool,
        note_failing: bool,
        /// Every call made, in order.
        pub calls: Vec<Call>,
        /// The failures each Failure limit gate counted, in order.
        pub failure_counts: Vec<(Pass, FailureCount)>,
    }

    /// A repository with no issue, whose Harness check passes and whose
    /// Architecture review session ends with no final message and no
    /// Session trace.
    impl Default for InMemory {
        fn default() -> Self {
            InMemory {
                filed: Vec::new(),
                viewable: Vec::new(),
                interrupted: false,
                closed_listing_fails: false,
                open_listing_fails: false,
                failing_edits: Vec::new(),
                reserved_elsewhere: Vec::new(),
                ready: Vec::new(),
                harness_failing: false,
                node_failing: false,
                audit_findings: Vec::new(),
                audit_error: None,
                advisories: Vec::new(),
                finding_issues: None,
                has_issues: Ok(true),
                unchanged_base: false,
                review: Ok(None),
                session_log: None,
                ending: None,
                close_check: None,
                close_check_error: None,
                close_failing: false,
                note_failing: false,
                calls: Vec::new(),
                failure_counts: Vec::new(),
            }
        }
    }

    /// An issue filed under a label.
    struct Filed {
        /// The label, as spelled.
        under: String,
        open: bool,
        listed: ListedIssue,
    }

    impl InMemory {
        /// Add issue `number`, open or not, labelled `labels` and filed
        /// under each.
        pub fn issue(mut self, number: u64, open: bool, labels: &[&str]) -> Self {
            for label in labels {
                self = self.filed(label, number, open, labels);
            }
            self
        }

        /// Add issue `number`, open or not, labelled `labels`, filed only
        /// under `under`, whether it has that label or not: as a listing
        /// gives an issue whose labels changed since it was listed.
        pub fn filed(mut self, under: &str, number: u64, open: bool, labels: &[&str]) -> Self {
            self.filed.push(Filed {
                under: under.to_string(),
                open,
                listed: listed(number, labels),
            });
            self
        }

        /// Let issue `number` be viewed, as `issue`.
        pub fn viewable(mut self, number: u64, issue: Issue) -> Self {
            self.viewable.push((number, issue));
            self
        }

        /// Have the run interrupted.
        pub fn interrupted(mut self) -> Self {
            self.interrupted = true;
            self
        }

        /// Make listing the closed issues fail.
        pub fn closed_listing_failing(mut self) -> Self {
            self.closed_listing_fails = true;
            self
        }

        /// Make listing the open issues fail.
        pub fn open_listing_failing(mut self) -> Self {
            self.open_listing_fails = true;
            self
        }

        /// Make an Edit to issue `number` fail.
        pub fn edit_failing(mut self, number: u64) -> Self {
            self.failing_edits.push(number);
            self
        }

        /// Have another run hold issue `number` reserved on origin.
        pub fn reserved_elsewhere(mut self, number: u64) -> Self {
            self.reserved_elsewhere.push(number);
            self
        }

        /// Make issue `number`, a Spec or not, a Ready issue the search
        /// finds.
        pub fn ready(mut self, number: u64, is_spec: bool) -> Self {
            self.ready.push((listed(number, &[]), is_spec));
            self
        }

        /// Make the Harness check fail.
        pub fn harness_failing(mut self) -> Self {
            self.harness_failing = true;
            self
        }

        pub fn node_failing(mut self) -> Self {
            self.node_failing = true;
            self
        }

        pub fn audited(mut self, findings: Vec<DraftAdvisory>) -> Self {
            self.audit_findings = findings;
            self
        }

        pub fn audit_failing(mut self, cause: &str) -> Self {
            self.audit_error = Some(cause.to_string());
            self
        }

        pub fn advisories(mut self, advisories: Vec<Value>) -> Self {
            self.advisories = advisories;
            self
        }

        pub fn finding_issues(mut self, issues: Vec<Value>) -> Self {
            self.finding_issues = Some(issues);
            self
        }

        /// Have the repository accept issues or not, or reading that
        /// fail with `Err(cause)`.
        pub fn has_issues(mut self, has_issues: Result<bool, &str>) -> Self {
            self.has_issues = has_issues.map_err(str::to_string);
            self
        }

        pub fn unchanged_base(mut self) -> Self {
            self.unchanged_base = true;
            self
        }

        /// Have the Architecture review session end with `final_message`.
        pub fn reviewed(mut self, final_message: &str) -> Self {
            self.review = Ok(Some(final_message.to_string()));
            self
        }

        /// Make the Architecture review session fail with `cause`, before
        /// any conclusion.
        pub fn review_failing(mut self, cause: &str) -> Self {
            self.review = Err(cause.to_string());
            self
        }

        /// Have the Architecture review session traceged at `log`.
        pub fn session_log(mut self, log: &str) -> Self {
            self.session_log = Some(PathBuf::from(log));
            self
        }

        /// Have the run dispatched end as `ending`.
        pub fn dispatched_ending(mut self, ending: Ended) -> Self {
            self.ending = Some(ending);
            self
        }

        /// Have the close recheck end with `passes` and `detail`.
        pub fn close_check(mut self, passes: bool, detail: &str) -> Self {
            self.close_check = Some(crate::security::close::Check {
                passes,
                detail: detail.to_string(),
            });
            self
        }

        /// Make the close recheck fail with `cause`.
        pub fn close_check_error(mut self, cause: &str) -> Self {
            self.close_check_error = Some(cause.to_string());
            self
        }

        /// Make closing the private record fail.
        pub fn close_failing(mut self) -> Self {
            self.close_failing = true;
            self
        }

        /// Make noting why the record stays open fail.
        pub fn note_failing(mut self) -> Self {
            self.note_failing = true;
            self
        }

        /// The issues, open or not as `open` says, filed under `label`.
        fn labelled(&self, label: Label, open: bool) -> Vec<ListedIssue> {
            self.filed
                .iter()
                .filter(|filed| filed.open == open && label.is_named(&filed.under))
                .map(|filed| filed.listed.clone())
                .collect()
        }
    }

    impl Outside for InMemory {
        type Reservation = ();

        fn open_issues(&mut self, label: Label) -> Result<Vec<ListedIssue>> {
            self.calls.push(Call::Open(label.name()));
            if self.open_listing_fails {
                bail!("gh: could not list the open issues");
            }
            Ok(self.labelled(label, true))
        }

        fn closed_issues(&mut self, label: Label) -> Result<Vec<ListedIssue>> {
            self.calls.push(Call::Closed(label.name()));
            if self.closed_listing_fails {
                bail!("gh: could not list the closed issues");
            }
            Ok(self.labelled(label, false))
        }

        fn issue(&mut self, issue: &IssueUrl) -> Result<Issue> {
            self.calls.push(Call::View(issue.number));
            match self
                .viewable
                .iter()
                .find(|(number, _)| *number == issue.number)
            {
                Some((_, viewed)) => Ok(viewed.clone()),
                None => bail!(
                    "gh: Could not resolve to an issue with the number of {}",
                    issue.number
                ),
            }
        }

        fn apply(&mut self, edit: &Edit) -> Result<()> {
            let (off, on) = edit.changes();
            self.calls.push(Call::Edit {
                issue: edit.issue().number,
                off: off.iter().map(|label| label.name()).collect(),
                on: on.iter().map(|label| label.name()).collect(),
                labels: edit.labels_after().names().map(String::from).collect(),
            });
            if self.failing_edits.contains(&edit.issue().number) {
                bail!("gh: could not edit #{}", edit.issue().number);
            }
            Ok(())
        }

        fn reserve(&mut self, issue: &IssueUrl) -> Result<()> {
            self.calls.push(Call::Reserve(issue.number));
            if self.reserved_elsewhere.contains(&issue.number) {
                bail!("#{} is already reserved on origin", issue.number);
            }
            Ok(())
        }

        fn interrupted(&mut self) -> bool {
            self.interrupted
        }

        fn ready_issue(
            &mut self,
            order: PickupOrder,
            past: Option<u64>,
            _first_pr_bodies: &mut FirstPrBodies,
        ) -> Result<Option<ReadyIssue>> {
            self.calls.push(match past {
                None => Call::ReadySearch,
                Some(past) => Call::ReadySearchPast(past),
            });
            let mut ready = self.ready.clone();
            ready.sort_by_key(|(listed, _)| listed.issue.number);
            if order == PickupOrder::HighestFirst {
                ready.reverse();
            }
            let is_past = |number| past.is_none_or(|past| order.comes_after(number, past));
            Ok(ready
                .into_iter()
                .find(|(listed, _)| is_past(listed.issue.number))
                .map(|(listed, is_spec)| ReadyIssue {
                    listed,
                    is_spec,
                    claim_generation: 0,
                }))
        }

        fn before_architect(&mut self) -> Result<Option<super::PriorityIssue>> {
            Ok(self
                .ready_issue(PickupOrder::LowestFirst, None, &mut FirstPrBodies::new())?
                .map(super::PriorityIssue::Ready))
        }

        fn step(&mut self, line: String) {
            self.calls.push(Call::Step(line));
        }

        fn skipped(&mut self, _: Pass, reason: &dyn Display) {
            self.calls.push(Call::Skipped(reason.to_string()));
        }

        fn failure_count(&mut self, pass: Pass, count: FailureCount) {
            self.failure_counts.push((pass, count));
        }

        fn conflicted_architect_idea(&mut self, _: u64, line: String) {
            self.calls.push(Call::ConflictedArchitectIdea(line));
        }

        fn check_harness(&mut self, _dispatches: bool) -> Result<()> {
            self.calls.push(Call::HarnessCheck);
            if self.harness_failing {
                bail!("claude is not on PATH");
            }
            Ok(())
        }

        fn check_ready_route(&mut self, _: &ListedIssue) -> Result<ReadyRoute> {
            Ok(ReadyRoute::Normal)
        }

        fn started(&mut self, work: Work) {
            self.calls
                .push(Call::Started(work.issue_url().map(|issue| issue.number)));
        }

        fn pull(&mut self) {
            self.calls.push(Call::Pull);
        }

        fn review<T>(
            &mut self,
            base: &str,
            starting: String,
            prompt: &str,
            conclude: impl FnOnce(&mut Self, Option<&str>) -> Result<T>,
        ) -> (Result<T>, Option<PathBuf>) {
            self.calls.push(Call::Review {
                base: base.to_string(),
                prompt: prompt.to_string(),
            });
            self.calls.push(Call::Step(starting));
            let log = self.session_log.clone();
            match self.review.clone() {
                Ok(final_message) => (conclude(self, final_message.as_deref()), log),
                Err(cause) => (Err(anyhow!(cause)), log),
            }
        }

        fn check_node(&mut self) -> Result<()> {
            self.calls.push(Call::NodeCheck);
            if self.node_failing {
                bail!("Node.js is required");
            }
            Ok(())
        }

        fn audit(&mut self, base: &str) -> crate::security::audit::Attempt {
            self.calls.push(Call::SecurityAudit(base.to_string()));
            let audited = match self.audit_error.take() {
                Some(cause) => Err(anyhow!(cause)),
                None => Ok(crate::security::audit::Audited {
                    findings: std::mem::take(&mut self.audit_findings),
                }),
            };
            crate::security::audit::Attempt {
                started: true,
                outcome: audited,
                log: self.session_log.clone(),
            }
        }

        fn security_records(&mut self) -> Result<SecurityRecords> {
            self.calls.push(Call::AdvisoryList);
            Ok(match &self.finding_issues {
                Some(issues) => SecurityRecords::issues(issues.clone()),
                None => SecurityRecords::advisories(self.advisories.clone()),
            })
        }

        fn has_issues(&mut self) -> Result<bool> {
            self.calls.push(Call::HasIssues);
            self.has_issues
                .clone()
                .map_err(|error| anyhow::anyhow!(error))
        }

        fn base_unchanged_since_security_audit(&mut self) -> Result<bool> {
            self.calls.push(Call::AuditHistory);
            Ok(self.unchanged_base)
        }

        fn create_security_record(
            &mut self,
            records: &SecurityRecords,
            finding: &DraftAdvisory,
        ) -> Result<SecurityRecord> {
            self.calls
                .push(Call::CreateAdvisory(finding.fingerprint.clone()));
            let value = if let Some(issues) = &mut self.finding_issues {
                let number = issues
                    .iter()
                    .filter_map(|issue| issue["number"].as_u64())
                    .max()
                    .unwrap_or(0)
                    + 1;
                let issue = json!({
                    "number": number, "body": finding.description, "state": "OPEN",
                    "title": finding.summary, "labels": [{"name": "security-finding"}, {"name": "needs-triage"}],
                    "html_url": format!("https://github.com/acme/widgets/issues/{number}")
                });
                issues.push(issue.clone());
                issue
            } else {
                let advisory = json!({
                    "ghsa_id": finding.fingerprint,
                    "description": finding.description, "state": "draft",
                    "summary": finding.summary,
                    "html_url": format!("https://github.com/acme/widgets/security/advisories/{}", finding.fingerprint),
                    "severity": null
                });
                self.advisories.push(advisory.clone());
                advisory
            };
            records.decode_created(value)
        }

        fn reproduce(
            &mut self,
            record: &SecurityRecord,
            _number: usize,
        ) -> (Result<Reproduction>, Option<PathBuf>) {
            self.calls.push(Call::Reproduce(record.name()));
            (
                Ok(Reproduction {
                    outcome: Outcome::NotReproduced,
                    notes: "Not reproduced with a local fixture".into(),
                    test: "bounded_fixture()".into(),
                }),
                self.session_log.clone(),
            )
        }

        fn update_security_record(
            &mut self,
            record: &SecurityRecord,
            _reproduction: &Reproduction,
            _unreproduced_trace: Option<&Path>,
        ) -> Result<ReproductionUpdate> {
            self.calls.push(Call::UpdateSecurityRecord(record.name()));
            Ok(ReproductionUpdate::Saved)
        }

        fn close_unreproduced_security_findings(&self) -> bool {
            false
        }

        fn dispatch(&mut self, dispatch: Dispatch) -> Ended {
            self.calls.push(match dispatch {
                Dispatch::SecurityFix {
                    issue,
                    is_spec,
                    base,
                    ..
                } => Call::DispatchSecurityFix {
                    issue: issue.number,
                    is_spec,
                    base: base.into(),
                },
                Dispatch::ArchitectPlan { plan, base } => Call::DispatchPlan {
                    plan: plan.number,
                    base: base.to_string(),
                },
                Dispatch::ReadyIssue {
                    issue,
                    is_spec,
                    base,
                    ..
                } => Call::DispatchReadyIssue {
                    issue: issue.number,
                    is_spec,
                    base: base.to_string(),
                },
            });
            self.ending
                .take()
                .expect("a dispatch, with no ending scripted for it")
        }

        fn publish_security_fix(
            &mut self,
            _base: &str,
            record: &SecurityRecord,
            _url: &str,
        ) -> (Result<(IssueUrl, ())>, Option<PathBuf>) {
            self.calls.push(Call::PublishSecurityFix(record.name()));
            (
                Ok((
                    IssueUrl::parse("https://github.com/acme/widgets/issues/8").unwrap(),
                    (),
                )),
                self.session_log.clone(),
            )
        }

        fn link_security_fix(&mut self, _record: &SecurityRecord, issue: &IssueUrl) -> Result<()> {
            self.calls.push(Call::LinkSecurityFix(issue.number));
            Ok(())
        }

        fn record_security_fix_ending(
            &mut self,
            _record: &SecurityRecord,
            issue: &IssueUrl,
            succeeded: bool,
        ) -> Result<()> {
            self.calls.push(Call::SecurityFixEnding {
                issue: issue.number,
                succeeded,
            });
            Ok(())
        }

        fn recheck_security_fix(
            &mut self,
            base: &str,
            record: &SecurityRecord,
            _pr_url: &str,
        ) -> (Result<crate::security::close::Check>, Option<PathBuf>) {
            self.calls.push(Call::RecheckSecurityFix {
                record: record.name(),
                base: base.to_string(),
            });
            if let Some(cause) = self.close_check_error.take() {
                return (Err(anyhow!(cause)), self.session_log.clone());
            }
            match self.close_check.take() {
                Some(check) => (Ok(check), self.session_log.clone()),
                None => panic!("a close recheck, with no close check scripted for it"),
            }
        }

        fn close_security_record(
            &mut self,
            _record: &SecurityRecord,
            issue: &IssueUrl,
            pr_url: &str,
        ) -> Result<()> {
            self.calls.push(Call::CloseSecurityRecord {
                issue: issue.number,
                pr: pr_url.to_string(),
            });
            if self.close_failing {
                bail!("gh: could not close the private record");
            }
            Ok(())
        }

        fn note_security_close_left_open(
            &mut self,
            _record: &SecurityRecord,
            issue: &IssueUrl,
            reason: &str,
        ) -> Result<()> {
            self.calls.push(Call::NoteSecurityCloseLeftOpen {
                issue: issue.number,
                reason: reason.to_string(),
            });
            if self.note_failing {
                bail!("gh: could not note the private record");
            }
            Ok(())
        }
    }

    /// Issue `number` in `acme/widgets` as a listing gives it, labelled
    /// `labels`.
    fn listed(number: u64, labels: &[&str]) -> ListedIssue {
        ListedIssue {
            issue: IssueUrl::parse(&format!("https://github.com/acme/widgets/issues/{number}"))
                .unwrap(),
            title: format!("Issue {number}"),
            labels: labels.iter().copied().collect::<Labels>(),
        }
    }

    /// The repository every pass is on, whose issues [`InMemory`] has.
    pub fn widgets() -> Repo {
        Repo {
            owner: "acme".to_string(),
            name: "widgets".to_string(),
        }
    }

    pub const PR_URL: &str = "https://github.com/acme/widgets/pull/12";

    /// A dispatched run that ended ready for review on [`PR_URL`].
    pub fn ready_for_review() -> Ended {
        Ended {
            outcome: Ok(Reached {
                merge_label: None,
                resolution: crate::run::Resolution::PullRequest {
                    url: PR_URL.to_string(),
                    goal: Goal::ReadyForReview,
                },
                log: None,
                ticket_lines: Vec::new(),
            }),
            base_fix: None,
            advice: Vec::new(),
        }
    }
}
