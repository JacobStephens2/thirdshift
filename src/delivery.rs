//! Delivery: publication and recovery shared by Process Steps and the Spec PR.
//! The Ticket and Spec runs' Process files own their sequences, sharing the push,
//! marking the pull request ready, the Repair loop that keeps it mergeable
//! and green, the Self-merge in a Merge run and its steps after the merge,
//! and the Failed run path when any of these fails.
//!
//! Its steps reach the worktree, the sessions, the Repair loop, GitHub, the
//! interrupt and the progress lines only through [`Outside`], and the Failed
//! run path, which runs once the sessions have ended, only through
//! [`FailedOutside`]: [`InWorktree`] and [`OnFailure`] do each for real;
//! `Scripted`, in tests, from a script, recording each call.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

mod repair_loop;
mod stage;

pub(crate) use repair_loop::MAX_REPAIRS;

/// Tightening policies inherited by dispatched Runs and their child Tickets.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub repair_cap: usize,
    pub protected_paths: Vec<String>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            repair_cap: MAX_REPAIRS,
            protected_paths: Vec::new(),
        }
    }
}

use crate::pull_request::{AlreadyMerged, Identified, MergeAttempt, PullRequest};

use crate::base_fix::{self, BaseFix};
use crate::child_run::ChildAsks;
use crate::ci::{self, Ci, FailedChecks};
use crate::config::SignOffHold;
use crate::failed_run::{FailedRun, interrupted_or, is_hold};
use crate::git::Git;
use crate::github::{GitHub, Mergeable};
use crate::harness::Choice;
use crate::interrupt;
use crate::issue::IssueUrl;
use crate::processes::builtin::Step;
use crate::progress;
use crate::prompt;
use crate::recovery::{self, Preservation, Recovery};
use crate::run::{Goal, Reached, Resolution};
use crate::run_ending::Cause;
use crate::security::review::{Hold as SecurityHold, Outcome as SecurityOutcome, step};
use crate::session::{Kind, Logs, Sessions};
use crate::skills;
use crate::trust::{self, IssueAuthor, IssueText};
use crate::worktree::{ForeignCommits, Merge, PendingMerge, Preserved, Worktree};

use repair_loop::{Repair, Upstream};
use stage::{CommandLog, CommandRecord, Stage, Tracker};
/// A Delivery of the pull request for `issue`, the Run's issue or the Spec,
/// into the Base branch `base`, to `goal`.
pub struct Delivery<'a> {
    /// Whether the opening session is followed by a guidance Security review.
    pub security_review: bool,
    /// Whether this Delivery belongs to a child Ticket run inside a Spec run.
    pub scope: prompt::TicketScope,
    /// What the Run hands on to every child Run, a Base fix or a Ticket's
    /// Run, whose Harness, Model and Effort its own sessions run on too.
    pub child_asks: &'a ChildAsks,
    pub issue: IssueAuthor<'a>,
    pub base: &'a str,
    pub goal: Goal,
    pub merge_label: Option<crate::merge_label::MergeLabel>,
    /// The one Base fix the Delivery may start, or wait on, when its only red
    /// checks are Inherited failures.
    pub base_fix: &'a mut BaseFix,
    /// Where its Session traces go.
    pub logs: &'a Logs,
    /// When the Run began: an untrusted edit to `issue` made since then
    /// starts no further session.
    pub started: DateTime<Utc>,
    /// The most Repair sessions this Delivery starts. A Ticket run uses
    /// [`MAX_REPAIRS`]. A Custom process may set a lower cap.
    pub repair_cap: usize,
    /// Globs checked against the change before a Self-merge. A match holds
    /// the merge. Empty for a Ticket run.
    pub protected_paths: &'a [String],
}

impl<'a> Delivery<'a> {
    pub(crate) fn check_issue(&self) -> Result<()> {
        self.issue_guard().check(&GitHub::new())
    }

    fn issue_guard(&self) -> IssueGuard<'a> {
        IssueGuard {
            author: self.issue,
            started: self.started,
        }
    }
}

/// The session a Delivery opens with, given its prompt.
pub struct Opening {
    pub session: OpeningSession,
    pub prompt: String,
    /// The Continuation prompt an implement session on a fresh Issue
    /// branch starts again with when Plan usage moves it to another route
    /// after it made commits; none for any other opening.
    pub continuation: Option<String>,
}

impl Opening {
    /// Rewrite the prompt, and the continuation prompt with it, alike.
    pub fn each_prompt(&mut self, rewrite: impl Fn(&str) -> String) {
        self.prompt = rewrite(&self.prompt);
        self.continuation = self.continuation.as_deref().map(&rewrite);
    }
}

/// Which session a Delivery opens with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpeningSession {
    /// A Run's implement session.
    Implementation,
    /// A bug Ticket run diagnoses before implementing, and may need information.
    BugDiagnosis,
    /// A Spec run's Spec review, once its Tickets have landed.
    SpecReview,
}

impl OpeningSession {
    /// The session's kind.
    pub fn kind(self) -> Kind {
        match self {
            Self::Implementation | Self::BugDiagnosis => Kind::Implementation,
            Self::SpecReview => Kind::SpecReview,
        }
    }

    fn stage(self) -> Stage {
        match self {
            Self::Implementation | Self::BugDiagnosis => Stage::Implementation,
            Self::SpecReview => Stage::SpecReview,
        }
    }
}

impl Delivery<'_> {
    /// A newly authored Base branch repair has no issue or adopted PR head.
    /// Its opening session shares Delivery's failure preservation and merge gates.
    pub(crate) fn base_ci_fix(
        self,
        worktree: Worktree,
        pull_request: &mut PullRequest,
        title: &str,
        failed: &[crate::github::Check],
    ) -> Result<Reached, FailedRun> {
        let context = RepairContext::BaseBranch(self.base);
        let body = format!(
            "Repairs CI on `{}`.\n\n{}",
            self.base,
            ci::description_check_list(failed)
        );
        let mut outcome = self.fix_with(
            worktree,
            pull_request,
            context,
            Stage::RepairSession,
            |outside, goal| {
                let worktree = outside.worktree;
                let before = worktree.head()?;
                outside.session(
                    Kind::Implementation,
                    &prompt::base_ci_fix(outside.base, worktree.branch(), failed),
                )?;
                if worktree.head()? == before {
                    return Ok(Resolution::BaseCiUnchanged {
                        url: format!("{}/commit/{before}", outside.issue.url),
                        base: outside.base.into(),
                        commit: before,
                    });
                }
                outside.push()?;
                outside.pull_request.open_if_absent(title, &body)?;
                let identified = outside
                    .pull_request
                    .info()
                    .context("Base CI fix has no PR")?;
                let pr = crate::review::PullRequestUrl::parse(&identified.url)?;
                let _held =
                    crate::review::Reservation::take(worktree.launch(), &GitHub::new(), &pr)?
                        .context("Base CI fix PR is already reserved")?;
                crate::logs::pull_request(&pr.url);
                crate::logs::pull_request_title(Some(title.to_owned()));
                outside.write_built_with(&outside.child_asks.harness.clone())?;
                outside.stage(Stage::PullRequestReadiness);
                outside.mark_pr_ready(None)?;
                let resolution = outside.take_to_goal(&pr.url, goal)?;
                if resolution.goal() == Some(Goal::Merged) {
                    delete_branch_after_merge(outside, worktree.branch());
                }
                Ok(resolution)
            },
        );
        // The opening session can fail before normal publication. Preservation
        // has already pushed its work; give that attempt a draft and Recovery
        // identity so later Passes do not start it from the Base branch again.
        if let Err(failed) = &mut outcome
            && pull_request.info().is_none()
        {
            if let Err(error) = pull_request.open_failed_fix(title, &body) {
                progress::warn(
                    &error,
                    format_args!("could not open the failed Base CI repair as a draft"),
                );
            }
            if let Some(pr) = pull_request.info() {
                crate::logs::pull_request(&pr.url);
                crate::logs::pull_request_title(Some(title.to_owned()));
                failed.pr_url = Some(pr.url);
            }
        }
        outcome
    }

    /// An existing PR enters Delivery directly; no implementation or initial
    /// review runs, and closing-issue context is refreshed before every Repair.
    pub fn fix_run(
        self,
        worktree: Worktree,
        pull_request: &mut PullRequest,
        pr: &crate::review::PullRequestUrl,
        steps: Vec<Step>,
        check_existing_hold: bool,
    ) -> Result<Reached, FailedRun> {
        let closing_issues = ClosingIssues::new(pr.clone(), self.started, "Fix run");
        self.fix_pr(
            worktree,
            pull_request,
            pr,
            &closing_issues,
            steps,
            check_existing_hold,
        )
    }

    /// Continue an already-delivered Review PR through shared Self-merge,
    /// keeping the Review run's closing-issue set and Run name through every
    /// Repair, Resume, CI watch, push, and merge attempt.
    pub(crate) fn review_self_merge(
        self,
        worktree: Worktree,
        pull_request: &mut PullRequest,
        pr: &crate::review::PullRequestUrl,
        closing_issues: &ClosingIssues,
        steps: Vec<Step>,
    ) -> Result<Reached, FailedRun> {
        self.fix_pr(worktree, pull_request, pr, closing_issues, steps, false)
    }

    fn fix_pr(
        self,
        worktree: Worktree,
        pull_request: &mut PullRequest,
        pr: &crate::review::PullRequestUrl,
        closing_issues: &ClosingIssues,
        steps: Vec<Step>,
        check_existing_hold: bool,
    ) -> Result<Reached, FailedRun> {
        if !matches!(steps.as_slice(), [Step::Delivery, Step::SelfMerge]) {
            return Err(anyhow::anyhow!("fix-run must deliver then self-merge").into());
        }
        let context = RepairContext::PullRequest { pr, closing_issues };
        self.fix_with(
            worktree,
            pull_request,
            context,
            Stage::Push,
            |outside, goal| {
                let worktree = outside.worktree;
                hand_over_pull_request(
                    pr,
                    closing_issues,
                    outside.base,
                    worktree.branch(),
                    worktree.path(),
                    false,
                )?;
                outside.push()?;
                outside.stage(Stage::PullRequestReadiness);
                let pr = outside.mark_pr_ready(None)?;
                if check_existing_hold && let Some(hold) = outside.existing_sign_off_hold()? {
                    return Ok(Resolution::delivered(
                        pr.url,
                        goal,
                        Some(crate::run::ReviewHold::SignOff(hold)),
                    ));
                }
                let resolution = outside.take_to_goal(&pr.url, goal)?;
                if resolution.goal() == Some(Goal::Merged) {
                    delete_branch_after_merge(outside, worktree.branch());
                }
                Ok(resolution)
            },
        )
    }

    /// Fix entry points share checked sessions, failure preservation, adapters
    /// and completion accounting while retaining their own opening steps.
    fn fix_with(
        self,
        worktree: Worktree,
        pull_request: &mut PullRequest,
        context: RepairContext<'_>,
        first: Stage,
        steps: impl FnOnce(&mut InWorktree<'_>, Goal) -> Result<Resolution>,
    ) -> Result<Reached, FailedRun> {
        let tracker = Tracker::new(first, CommandLog);
        run_checked(
            CheckedRun {
                logs: self.logs,
                harness: &self.child_asks.harness,
                security_review: None,
                security_review_default: None,
                ticket_fallback: None,
                base: self.base,
                context,
            },
            worktree.for_fix_run(),
            pull_request,
            &tracker,
            |resolution, log| Reached {
                resolution,
                merge_label: None,
                log,
                ticket_lines: Vec::new(),
            },
            |merged, log| Reached {
                merge_label: None,
                resolution: Resolution::PullRequest {
                    url: merged.pr.url.clone(),
                    goal: Goal::Merged,
                },
                log,
                ticket_lines: Vec::new(),
            },
            |tracker, worktree, pull_request, sessions| {
                let mut outside = InWorktree {
                    tracker,
                    issue: self.issue.issue(),
                    worktree,
                    base: self.base,
                    base_fix: self.base_fix,
                    child_asks: self.child_asks,
                    sessions,
                    pull_request,
                    repair_cap: self.repair_cap,
                    protected_paths: self.protected_paths,
                    scope: self.scope,
                    context,
                };
                steps(&mut outside, self.goal)
            },
        )
    }

    /// Take the Spec PR from the branch checked out in `worktree` to the
    /// goal. First fast-forward the branch to origin.
    /// Then run the Spec review and optional Security
    /// review, push the branch, for
    /// any commit the session left unpushed, write the line that says what it
    /// was built with in the pull request's body, only warning if that fails,
    /// restore the optional Tickets checklist, and mark the pull request ready,
    /// failing unless it exists, is open and targets the Base branch. Then keep it mergeable
    /// and its CI green through the Repair loop, and for [`Goal::Merged`],
    /// Self-merge it. A merge that fails goes back round the Repair loop and
    /// is tried again on the new head; if that round finds nothing to fix,
    /// this fails with a `PolicyRefusal`. Any failure goes through the Failed
    /// run path, which keeps the worktree if its work did not reach origin;
    /// otherwise it is cleaned up when this returns. A gate observing an
    /// already merged PR completes as merged only if that head includes all
    /// local work; no further publication or PR mutations are performed.
    pub fn spec_review(
        self,
        worktree: Worktree,
        prompt: String,
        pull_request: &mut PullRequest,
        checklist: &str,
        steps: Vec<Step>,
    ) -> Result<Reached, FailedRun> {
        self.deliver_steps(
            worktree,
            Opening {
                session: OpeningSession::SpecReview,
                prompt,
                continuation: None,
            },
            pull_request,
            Some(checklist),
            steps,
        )
    }

    /// Execute the compiled Ticket process inside the same checked session
    /// and Failed ticket run lifecycle as the original Ticket run.
    pub fn ticket_run(
        self,
        worktree: Worktree,
        opening: Opening,
        pull_request: &mut PullRequest,
    ) -> Result<Reached, FailedRun> {
        let steps = crate::processes::ticket::steps()?;
        self.deliver_steps(worktree, opening, pull_request, None, steps)
    }

    fn deliver_steps(
        self,
        worktree: Worktree,
        opening: Opening,
        pull_request: &mut PullRequest,
        checklist: Option<&str>,
        steps: Vec<Step>,
    ) -> Result<Reached, FailedRun> {
        let tracker = Tracker::new(opening.session.stage(), CommandLog);
        let logs = self.logs;
        let issue = self.issue.issue();
        let base = self.base;
        let goal = self.goal;
        let security_review = self.security_review;
        let scope = self.scope;
        let repair_cap = self.repair_cap;
        let protected_paths = self.protected_paths;
        let child_asks = self.child_asks;
        let context = RepairContext::Issue(self.issue_guard());
        let base_fix = self.base_fix;
        pull_request.use_merge_label(self.merge_label);
        let mut reached = run_checked(
            CheckedRun {
                logs,
                harness: &child_asks.harness,
                security_review: child_asks.security_review_harness.as_ref(),
                security_review_default: child_asks.security_review_default.as_ref(),
                ticket_fallback: child_asks.ticket_fallback.as_ref(),
                base,
                context,
            },
            worktree,
            pull_request,
            &tracker,
            |resolution, log| Reached {
                resolution,
                merge_label: None,
                log,
                ticket_lines: Vec::new(),
            },
            |merged, log| Reached {
                merge_label: None,
                resolution: Resolution::PullRequest {
                    url: merged.pr.url.clone(),
                    goal: Goal::Merged,
                },
                log,
                ticket_lines: Vec::new(),
            },
            |tracker, worktree, pull_request, sessions| {
                let route = Route {
                    security_review,
                    scope,
                    issue,
                    base,
                    branch: worktree.branch(),
                    goal,
                    harness: &child_asks.harness,
                };
                let mut outside = InWorktree {
                    tracker,
                    issue,
                    worktree,
                    base,
                    base_fix,
                    child_asks,
                    sessions,
                    pull_request,
                    repair_cap,
                    protected_paths,
                    scope,
                    context,
                };
                route.process_steps(&mut outside, &opening, steps, checklist)
            },
        )?;
        reached.merge_label = pull_request.take_merged_label();
        Ok(reached)
    }

    /// Publish the Issue branch already produced by a Custom process. There
    /// is no opening or Security review session: the Process's Steps did
    /// the work. Carry their review outcome into readiness and Self-merge.
    /// Push, open a draft pull request when the branch has none,
    /// write the Built-with line, mark it ready, and keep it mergeable and
    /// its CI green through the Repair loop. For [`Goal::Merged`], Self-merge
    /// it, unless a protected path holds that merge. Repairs run on
    /// [`Delivery::child_asks`]'s Harness, up to [`Delivery::repair_cap`].
    /// Any failure goes through the Failed run path.
    pub fn publish(
        self,
        worktree: Worktree,
        pull_request: &mut PullRequest,
        reviews: &[SecurityOutcome],
        checklist: Option<&str>,
    ) -> Result<Resolution, FailedRun> {
        let tracker = Tracker::new(Stage::Push, CommandLog);
        let logs = self.logs;
        let issue = self.issue.issue();
        let base = self.base;
        let goal = self.goal;
        let scope = self.scope;
        let repair_cap = self.repair_cap;
        let protected_paths = self.protected_paths;
        let child_asks = self.child_asks;
        let context = RepairContext::Issue(self.issue_guard());
        let base_fix = self.base_fix;
        run_checked(
            CheckedRun {
                logs,
                harness: &child_asks.harness,
                security_review: child_asks.security_review_harness.as_ref(),
                security_review_default: child_asks.security_review_default.as_ref(),
                ticket_fallback: child_asks.ticket_fallback.as_ref(),
                base,
                context,
            },
            worktree,
            pull_request,
            &tracker,
            |resolution, _log| resolution,
            |merged, _log| Resolution::PullRequest {
                url: merged.pr.url.clone(),
                goal,
            },
            |tracker, worktree, pull_request, sessions| {
                publish_steps(
                    &mut InWorktree {
                        tracker,
                        issue,
                        worktree,
                        base,
                        base_fix,
                        child_asks,
                        sessions,
                        pull_request,
                        repair_cap,
                        protected_paths,
                        scope,
                        context,
                    },
                    goal,
                    reviews,
                    checklist,
                )
            },
        )
    }
}

/// One context choice follows Delivery through session refresh and Repairs.
#[derive(Clone, Copy)]
enum RepairContext<'a> {
    Issue(IssueGuard<'a>),
    PullRequest {
        pr: &'a crate::review::PullRequestUrl,
        closing_issues: &'a ClosingIssues,
    },
    BaseBranch(&'a str),
}

impl<'a> RepairContext<'a> {
    fn subject(self) -> prompt::RepairSubject<'a> {
        match self {
            Self::Issue(guard) => prompt::RepairSubject::Issue(guard.author.issue()),
            Self::PullRequest { pr, .. } => prompt::RepairSubject::PullRequest(&pr.url),
            Self::BaseBranch(base) => prompt::RepairSubject::BaseBranch(base),
        }
    }

    fn closing_issues(self) -> Option<&'a ClosingIssues> {
        match self {
            Self::PullRequest { closing_issues, .. } => Some(closing_issues),
            Self::Issue(_) | Self::BaseBranch(_) => None,
        }
    }

    fn check_before_publish(self, github: &GitHub) -> Result<()> {
        match self {
            Self::Issue(guard) => guard.check(github),
            Self::PullRequest { closing_issues, .. } => closing_issues.check(github),
            Self::BaseBranch(_) => Ok(()),
        }
    }
}

/// The same issue trust check for session input, a push, or a Self-merge.
#[derive(Clone, Copy)]
struct IssueGuard<'a> {
    author: IssueAuthor<'a>,
    started: DateTime<Utc>,
}

impl IssueGuard<'_> {
    fn check(self, github: &GitHub) -> Result<()> {
        check_issue_edits(github, self.author, self.started, "Ticket run")
    }
}

/// What the shared Delivery envelope checks before each session and names
/// when a failure preserves the work: the issue, when the run began, where
/// its sessions are logged, the harnesses they run on, and the Base branch.
struct CheckedRun<'a> {
    context: RepairContext<'a>,
    logs: &'a Logs,
    harness: &'a Choice,
    security_review: Option<&'a Choice>,
    security_review_default: Option<&'a Choice>,
    ticket_fallback: Option<&'a Choice>,
    base: &'a str,
}

/// The shared Delivery envelope: check for an untrusted edit before each
/// session, run `steps`, and on failure either accept an already-merged pull
/// request whose head includes the local work or take the Failed run path.
fn run_checked<T, S>(
    checked: CheckedRun<'_>,
    mut worktree: Worktree,
    pull_request: &mut PullRequest,
    tracker: &Tracker,
    on_ok: impl FnOnce(T, Option<PathBuf>) -> S,
    on_merged: impl FnOnce(&AlreadyMerged, Option<PathBuf>) -> S,
    steps: impl FnOnce(&Tracker, &Worktree, &mut PullRequest, &Sessions) -> Result<T>,
) -> Result<S, FailedRun> {
    let CheckedRun {
        logs,
        harness,
        security_review,
        security_review_default,
        ticket_fallback,
        base,
        context,
    } = checked;
    pull_request.begin_delivery();
    let path = worktree.path().to_path_buf();
    let branch = worktree.branch().to_string();
    let before_each = move || {
        // CI-fix sessions leave disposable logs here. Keep them out of both
        // agent commits and automatic Failed run preservation; owned cleanup
        // already removes ignored files with the rest of the Worktree.
        conceal_validation_logs(&path)?;
        match context {
            RepairContext::PullRequest {
                pr, closing_issues, ..
            } => hand_over_pull_request(pr, closing_issues, base, &branch, &path, true),
            RepairContext::Issue(guard) => {
                guard.check(&GitHub::new())?;
                hand_over_issue(guard.author, &path)
            }
            RepairContext::BaseBranch(_) => Ok(()),
        }
    };
    let (delivered, log) = Sessions::checked_with_routes(
        logs,
        worktree.path(),
        crate::session::Routes {
            harness,
            security_review,
            security_review_default,
            ticket_fallback,
        },
        &before_each,
        |sessions| steps(tracker, &worktree, pull_request, sessions),
    );
    let result = match delivered {
        Ok(value) => Ok(on_ok(value, log)),
        Err(error) => {
            if let Some(merged) = error.downcast_ref::<AlreadyMerged>()
                && worktree.fully_landed_at(&merged.head).unwrap_or(false)
            {
                progress::step("the pull request was merged while Delivery was running");
                Ok(on_merged(merged, log))
            } else {
                let interrupted = interrupt::requested();
                // A closing-issue trust stop can leave unpublished Repair work.
                // Keep it local without mutating the PR during failure handling.
                if context.closing_issues().is_some()
                    && ClosingIssues::is_untrusted_closing_issue(&error)
                {
                    let stopped_at = stopped_at(tracker, &error);
                    let preservation = if worktree.preserve_unpublished_locally() {
                        Preservation::Local
                    } else {
                        Preservation::None
                    };
                    let mut recovery = Recovery::new(stopped_at, preservation);
                    recovery.record_worktree(worktree.path().to_path_buf());
                    Err(FailedRun {
                        recovery: Some(Box::new(recovery)),
                        error,
                        pr_url: None,
                        release_url: None,
                        log,
                        interrupted,
                        ticket_lines: Vec::new(),
                    })
                } else {
                    let error = interrupted_or(error, interrupted);
                    let stopped_at = stopped_at(tracker, &error);
                    let path = worktree.path().to_path_buf();
                    let mut outside = OnFailure {
                        base,
                        worktree,
                        pull_request,
                        context,
                    };
                    Err(fail(&mut outside, stopped_at, path, log, error))
                }
            }
        }
    };
    crate::logs::unaddressed_findings(pull_request.unaddressed_findings());
    result
}

/// Keep `.validation-logs/` unpublished. `info/exclude` loses to a branch
/// `.gitignore` that re-includes the directory, and it does not hide a path
/// that is already tracked. An inner ignore file covers the first, and
/// removing the path from the index covers the second. Skip that index edit
/// while a merge, cherry-pick, rebase, or revert owns it.
fn conceal_validation_logs(worktree: &Path) -> Result<()> {
    let git = Git::new(worktree);
    skills::exclude(&git, "/.validation-logs/")?;
    let directory = validation_log_directory(worktree)?;
    write_validation_log_gitignore(&directory)?;
    if !index_operation_in_progress(&git)? {
        git.run(&[
            "rm",
            "-r",
            "--cached",
            "--ignore-unmatch",
            "--",
            ".validation-logs",
        ])?;
    }
    Ok(())
}

/// Open `.validation-logs` as a real directory. A symlink or file at that
/// name is removed without following it, so the ignore file cannot be
/// written outside the worktree.
fn validation_log_directory(worktree: &Path) -> Result<File> {
    let path = worktree.join(".validation-logs");
    match open_directory(&path) {
        Ok(directory) => return Ok(directory),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) if not_a_directory(&error) => {
            fs::remove_file(&path)
                .with_context(|| format!("could not replace {}", path.display()))?;
        }
        Err(error) => {
            return Err(error).with_context(|| format!("could not open {}", path.display()));
        }
    }
    match fs::create_dir(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("could not create {}", path.display()));
        }
    }
    open_directory(&path).with_context(|| format!("could not open {}", path.display()))
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

/// Linux reports an unfollowed symlink opened with `O_DIRECTORY` as
/// `ENOTDIR`. A regular file at the same name does too.
fn not_a_directory(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ELOOP) | Some(libc::ENOTDIR)
    )
}

fn write_validation_log_gitignore(directory: &File) -> Result<()> {
    let name = CString::new(".gitignore").context("validation log ignore name")?;
    let mut file = create_nofollow(directory, &name)?;
    file.write_all(b"*\n")
        .context("could not write .validation-logs/.gitignore")
}

/// Create or replace `.gitignore` inside `directory`. `O_NOFOLLOW` refuses a
/// symlink at that name; the symlink is unlinked and the file created again.
fn create_nofollow(directory: &File, name: &CString) -> Result<File> {
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    match open_at(directory, name, flags) {
        Ok(file) => Ok(file),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            // SAFETY: `directory` is live and `name` is NUL-terminated. Zero
            // flags remove only that entry and do not follow a symlink.
            if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                return Err(io::Error::last_os_error())
                    .context("could not replace .validation-logs/.gitignore symlink");
            }
            open_at(directory, name, flags).context("could not write .validation-logs/.gitignore")
        }
        Err(error) => Err(error).context("could not write .validation-logs/.gitignore"),
    }
}

fn open_at(directory: &File, name: &CString, flags: libc::c_int) -> io::Result<File> {
    // SAFETY: `directory` is live and `name` is NUL-terminated for this call.
    // openat retains neither. A non-negative fd is a new descriptor we own.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags, 0o644) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat succeeded and returned a new, uniquely owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn index_operation_in_progress(git: &Git) -> Result<bool> {
    for marker in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REBASE_HEAD",
        "REVERT_HEAD",
    ] {
        if git.succeeds(&["rev-parse", "-q", "--verify", marker])? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// [`Delivery::publish`]'s steps: push, open a draft when none exists, write
/// what it was built with, mark the pull request ready, and take it to `goal`
/// through the Repair loop. A merged goal then deletes the branch and closes
/// the issue, as a Ticket run's Self-merge does.
fn publish_steps(
    outside: &mut InWorktree<'_>,
    goal: Goal,
    reviews: &[SecurityOutcome],
    checklist: Option<&str>,
) -> Result<Resolution> {
    outside.tracker.enter(Stage::Push);
    outside.push()?;
    let title = GitHub::new().issue_title(outside.issue)?;
    let body = format!("Closes #{}", outside.issue.number);
    outside.pull_request.open_if_absent(&title, &body)?;
    if let Err(error) = outside
        .pull_request
        .write_built_with(&outside.child_asks.harness)
    {
        progress::warn(
            &error,
            format_args!("could not write the Built-with line in the pull request's body"),
        );
    }
    outside.tracker.enter(Stage::PullRequestReadiness);
    let pr = outside.pull_request.mark_ready(checklist)?;
    let resolution = take_reviewed_to_goal(outside, &pr.url, goal, reviews)?;
    if resolution.goal() == Some(Goal::Merged) {
        let branch = outside.worktree.branch().to_string();
        Route {
            security_review: false,
            scope: outside.scope,
            issue: outside.issue,
            base: outside.base,
            branch: &branch,
            goal,
            harness: &outside.child_asks.harness,
        }
        .after_merge(outside, &pr);
    }
    Ok(resolution)
}

/// The steps of a Delivery of the pull request for `issue`, from `branch`
/// into the Base branch `base`, to `goal`, its sessions run on `harness`.
struct Route<'a> {
    security_review: bool,
    scope: prompt::TicketScope,
    issue: &'a IssueUrl,
    base: &'a str,
    branch: &'a str,
    goal: Goal,
    harness: &'a Choice,
}

impl Route<'_> {
    /// The file supplies the sequence. Delivery and its adjacent Self-merge
    /// share one Repair loop, just as in a Custom process.
    fn process_steps(
        &self,
        outside: &mut impl Outside,
        opening: &Opening,
        steps: Vec<Step>,
        checklist: Option<&str>,
    ) -> Result<Resolution> {
        let mut steps = steps.into_iter().peekable();
        let mut review = None;
        let mut resolution = None;
        while let Some(step) = steps.next() {
            match step {
                Step::Implement => {
                    if let Some(early) = self.implement(outside, opening)? {
                        return Ok(early);
                    }
                }
                Step::SpecReview => {
                    outside.catch_up()?;
                    outside.stage(Stage::SpecReview);
                    outside.session(Kind::SpecReview, &opening.prompt)?;
                }
                Step::SecurityReview => review = self.review(outside)?,
                Step::Delivery => {
                    let goal = if matches!(steps.peek(), Some(Step::SelfMerge)) {
                        steps.next();
                        self.goal
                    } else {
                        Goal::ReadyForReview
                    };
                    let pr = self.publish(outside, checklist)?;
                    resolution = Some(self.finish(outside, pr, goal, review.as_slice())?);
                }
                Step::SelfMerge => anyhow::bail!("self-merge must directly follow delivery"),
            }
        }
        resolution.context("Built-in process ended without delivery")
    }

    fn implement(
        &self,
        outside: &mut impl Outside,
        opening: &Opening,
    ) -> Result<Option<Resolution>> {
        let session = opening.session;
        outside.stage(session.stage());
        if let crate::implement::Completed::NotReproduced(comment_url) =
            crate::implement::run(self.issue, opening, |prompt, continuation| {
                outside.implementation(session.kind(), prompt, continuation)
            })?
        {
            outside.confirm_needs_info()?;
            return Ok(Some(Resolution::NotReproduced { comment_url }));
        }
        Ok(None)
    }

    fn review(&self, outside: &mut impl Outside) -> Result<Option<SecurityOutcome>> {
        self.security_review
            .then(|| {
                outside.stage(Stage::SecurityReview);
                let prompt =
                    prompt::security_review(self.issue, self.base, self.branch, self.scope);
                outside.security_review(&prompt)
            })
            .transpose()
    }

    fn publish(&self, outside: &mut impl Outside, checklist: Option<&str>) -> Result<Identified> {
        outside.stage(Stage::Push);
        outside.push()?;
        outside.stage(Stage::PullRequestReadiness);
        outside.open_missing_pr()?;
        self.write_built_with(outside);
        outside.mark_pr_ready(checklist)
    }

    fn finish(
        &self,
        outside: &mut impl Outside,
        pr: Identified,
        goal: Goal,
        reviews: &[SecurityOutcome],
    ) -> Result<Resolution> {
        let resolution = take_reviewed_to_goal(outside, &pr.url, goal, reviews)?;
        if resolution.goal() == Some(Goal::Merged) {
            self.after_merge(outside, &pr);
        }
        Ok(resolution)
    }

    /// Write the line that says the pull request was built with the Harness
    /// in its body, in place of any thirdshift wrote there before, only
    /// warning if that fails, as the work is done without it. Opening a
    /// missing pull request comes first, and fails when there is none to open.
    fn write_built_with(&self, outside: &mut impl Outside) {
        if let Err(error) = outside.write_built_with(self.harness) {
            outside.warn(
                &error,
                "could not write the Built-with line in the pull request's body".into(),
            );
        }
    }

    /// The Self-merge's steps after the merge of `pr`: delete the Issue
    /// branch on origin, and close the issue unless it is closed already.
    /// GitHub may close it too, a moment after the merge, or may not, so
    /// thirdshift does not wait to see. The merge can't be undone, so these
    /// never fail the Run, and an interrupt no longer stops it: a step that
    /// fails is tried once more if an interrupt was requested, then is a
    /// warning naming the fix to make by hand.
    fn after_merge(&self, outside: &mut impl Outside, pr: &Identified) {
        delete_branch_after_merge(outside, self.branch);
        let comment = format!(
            "Closed by #{}, merged into {} by a thirdshift Ticket run with Self-merge.",
            pr.number, self.base
        );
        if let Err(error) = retry_if_interrupted(outside, |outside| {
            self.close_unless_closed(outside, &comment)
        }) {
            let issue = self.issue;
            outside.warn(
                &error,
                format!(
                    "could not close issue #{number} ({url}), so if it is still open, close it by hand: \
                     gh issue close {number} --repo {repo} --comment '{quoted}'",
                    number = issue.number,
                    url = issue.url,
                    repo = issue.repo_slug(),
                    quoted = comment.replace('\'', r"'\''")
                ),
            );
        }
    }

    /// Close the issue with `comment`, unless it is closed already.
    fn close_unless_closed(&self, outside: &mut impl Outside, comment: &str) -> Result<()> {
        if !outside.issue_is_open()? {
            return Ok(());
        }
        outside.step(format!("closing issue #{}", self.issue.number));
        outside.close_issue(comment)
    }
}

fn delete_branch_after_merge(outside: &mut impl Outside, branch: &str) {
    if let Err(error) = retry_if_interrupted(outside, |outside| outside.delete_branch()) {
        outside.warn(
            &error,
            format!("could not delete {branch} on origin, so delete it by hand: git push origin --delete {branch}"),
        );
    }
}

/// Run `step` through `outside`, and once more if it failed with an
/// interrupt requested: Ctrl-C in a terminal also kills the git or gh the
/// step was running.
fn retry_if_interrupted<O: Outside>(
    outside: &mut O,
    step: impl Fn(&mut O) -> Result<()>,
) -> Result<()> {
    match step(outside) {
        Err(_) if outside.interrupted() => step(outside),
        done => done,
    }
}

/// Take the Run down the Failed run path through `outside`, once its
/// sessions have ended with `error`: commit and push the work, and send an
/// open PR back to draft. An interrupt, if one was requested, is the error
/// instead: it can surface as some other error, such as a killed git. A
/// `PolicyRefusal`, `SecurityHold` or `MergeHold` neither pushes nor converts, so the PR stays ready on the
/// head whose CI was watched. Problems along the way are reported, not
/// raised, so the error is what the Run fails with. Worktree owns preservation
/// and retains work that may not have reached origin. `log` is the most recent
/// Session trace, if a session created one, which the Failed run reports unless
/// the error is a Security hold with its review's own Session trace: a hold is
/// raised only after the Repair loop, whose sessions may have run since.
/// `stopped_at` is the stage its recovery lines report; `worktree`, where work
/// preserved only locally is.
fn fail(
    outside: &mut impl FailedOutside,
    stopped_at: recovery::Stage,
    worktree: PathBuf,
    log: Option<PathBuf>,
    error: anyhow::Error,
) -> FailedRun {
    let interrupted = outside.interrupted();
    let error = interrupted_or(error, interrupted);
    // The cause as stderr gives it, down to what a session left running, cut
    // to its first line: the reason goes in the failure commit's subject.
    let reason = Cause::of(&error).first_line().to_string();
    // Everything is already on origin: the Repair loop pushed the head.
    let keep_ready = is_hold(&error);
    let log = error
        .downcast_ref::<SecurityHold>()
        .and_then(SecurityHold::log)
        .map(Path::to_path_buf)
        .or(log);
    let preservation = if keep_ready {
        Preservation::Remote
    } else {
        let preserved = outside.preserve_failed_run(&reason);
        recovery::preservation_of(preserved, |line| outside.step(line))
    };
    let pr_url = match outside.finish_pr(keep_ready) {
        Ok(pr_url) => pr_url,
        Err(problem) => {
            outside.step(format!("could not convert the PR to a draft: {problem:#}"));
            None
        }
    };
    let mut recovery = Recovery::new(stopped_at, preservation);
    recovery.record_worktree(worktree);
    FailedRun {
        recovery: Some(Box::new(recovery)),
        error,
        pr_url,
        release_url: None,
        log,
        interrupted,
        ticket_lines: Vec::new(),
    }
}

/// The stage a Delivery that failed with `error` stopped at, from
/// `tracker`: its Security review if the error is a Security hold, found once
/// the pull request was ready.
fn stopped_at(tracker: &Tracker<impl CommandRecord>, error: &anyhow::Error) -> recovery::Stage {
    if error.is::<SecurityHold>() {
        tracker.stop_at_security_review();
    }
    tracker.stopped_at()
}

/// Every review's public outcome reaches the PR. Any Security hold prevents
/// Self-merge, while readiness still includes repairing conflicts and CI.
fn take_reviewed_to_goal(
    outside: &mut impl Outside,
    pr_url: &str,
    goal: Goal,
    reviews: &[SecurityOutcome],
) -> Result<Resolution> {
    let entry = reviews
        .iter()
        .map(SecurityOutcome::entry)
        .collect::<Vec<_>>()
        .join("\n");
    if !reviews.is_empty()
        && let Err(error) = outside.record_security_review(&entry)
    {
        outside.warn(
            &error,
            "could not write the Security review outcome in the pull request's body".to_string(),
        );
    }
    let hold = reviews.iter().find_map(SecurityOutcome::hold);
    let reached = outside.take_to_goal(
        pr_url,
        if hold.is_some() {
            Goal::ReadyForReview
        } else {
            goal
        },
    )?;
    if let Some(hold) = hold {
        outside.step(hold.to_string());
        let routes_refused = hold.routes_refused();
        if goal == Goal::Merged {
            match outside.check_merge_label() {
                Ok(()) => return Err(hold.into()),
                Err(error) => log_label_withdrawal(error)?,
            }
        }
        // A review that never ran, on every route, fails the Command even
        // when Self-merge was not asked for. The pull request stays ready.
        if routes_refused {
            return Err(hold.into());
        }
    }
    Ok(reached)
}

fn log_label_withdrawal(error: anyhow::Error) -> Result<()> {
    let Some(withdrawn) = error.downcast_ref::<crate::merge_label::Withdrawn>() else {
        return Err(error);
    };
    progress::step(withdrawn);
    Ok(())
}

/// What a Delivery's steps do or read outside the Delivery, within its
/// sessions' scope.
trait Outside {
    /// Enter `stage`, before the step it names.
    fn stage(&mut self, stage: Stage);
    /// Fast-forward the Issue branch to its head on origin.
    fn catch_up(&mut self) -> Result<()>;
    /// Run a session of `kind` given `prompt`.
    fn session(&mut self, kind: Kind, prompt: &str) -> Result<Option<String>>;
    /// Run the implement session given `prompt`, starting again on
    /// `continuation` if Plan usage moves it after it made commits.
    fn implementation(
        &mut self,
        kind: Kind,
        prompt: &str,
        _continuation: Option<&str>,
    ) -> Result<Option<String>> {
        self.session(kind, prompt)
    }
    fn confirm_needs_info(&mut self) -> Result<()>;
    /// Run the Security review given `prompt`, with its Session trace, its
    /// Resume's if it got one, if it started a session.
    fn security_review(&mut self, prompt: &str) -> Result<SecurityOutcome>;
    fn record_security_review(&mut self, entry: &str) -> Result<()>;
    /// Push the Issue branch.
    fn push(&mut self) -> Result<()>;
    /// Open the pull request the implement session should have opened, when
    /// the pushed Issue branch has commits ahead of the Base branch but no
    /// pull request; fail, saying so, when it has neither.
    fn open_missing_pr(&mut self) -> Result<()>;
    /// Write the annotation through the captured pull request module.
    fn write_built_with(&mut self, choice: &Choice) -> Result<()>;
    /// Validate and mark the captured pull request ready.
    fn mark_pr_ready(&mut self, checklist: Option<&str>) -> Result<Identified>;
    /// Take the ready pull request at `pr_url` to `goal` through the Repair
    /// loop.
    fn take_to_goal(&mut self, pr_url: &str, goal: Goal) -> Result<Resolution>;
    /// Recheck a label-derived merge request before reporting a merge hold.
    fn check_merge_label(&self) -> Result<()>;
    /// Delete the Issue branch on origin.
    fn delete_branch(&mut self) -> Result<()>;
    /// Whether the issue is open.
    fn issue_is_open(&mut self) -> Result<bool>;
    /// Close the issue with `comment`.
    fn close_issue(&mut self, comment: &str) -> Result<()>;
    /// Whether an interrupt was requested.
    fn interrupted(&mut self) -> bool;
    /// Hand on the progress line `line`.
    fn step(&mut self, line: String);
    /// Hand on `error`, then the warning `warning` saying what to do about it
    /// by hand.
    fn warn(&mut self, error: &anyhow::Error, warning: String);
}

/// What the Failed run path does or reads outside the Delivery, once its
/// sessions have ended.
trait FailedOutside {
    /// Preserve the Failed run's work for `reason`, retaining it locally if
    /// preservation fails.
    fn preserve_failed_run(&mut self, reason: &str) -> Result<Preserved>;
    /// Finish the captured PR through completion operations after preservation.
    fn finish_pr(&mut self, keep_ready: bool) -> Result<Option<String>>;
    /// Whether an interrupt was requested.
    fn interrupted(&mut self) -> bool;
    /// Hand on the progress line `line`.
    fn step(&mut self, line: String);
}

/// Tracks linked closing issues seen on a pull request across Steps, sessions,
/// Repairs, Resumes, pushes, and merges. An untrusted edit since the run
/// started, or a linked closing issue that must not be used at all, stops
/// further sessions and publication cleanly.
#[derive(Clone)]
pub(crate) struct ClosingIssues {
    pr: crate::review::PullRequestUrl,
    seen: std::cell::RefCell<Vec<IssueUrl>>,
    started: DateTime<Utc>,
    run_name: &'static str,
}

impl ClosingIssues {
    pub(crate) fn new(
        pr: crate::review::PullRequestUrl,
        started: DateTime<Utc>,
        run_name: &'static str,
    ) -> Self {
        Self {
            pr,
            seen: std::cell::RefCell::new(Vec::new()),
            started,
            run_name,
        }
    }

    /// An untrusted edit since the run started, or a linked closing issue that
    /// must not be used at all. Either stops the run without drafting the
    /// pull request or posting from the untrusted text.
    pub(crate) fn is_untrusted_closing_issue(error: &anyhow::Error) -> bool {
        error
            .chain()
            .any(|layer| layer.is::<UntrustedEdit>() || layer.is::<trust::UnusableClosingIssue>())
    }

    /// Record `issues` (retaining earlier seen links). An edit since the run
    /// started fails first. Otherwise the issue's author must be a Trusted
    /// account and no account that is not one may have edited its title or body.
    pub(crate) fn check_known(&self, issues: &[IssueUrl]) -> Result<()> {
        let mut seen = self.seen.borrow_mut();
        let mut ids: std::collections::BTreeSet<_> = seen.iter().map(IssueUrl::identity).collect();
        for issue in issues {
            if ids.insert(issue.identity()) {
                seen.push(issue.clone());
            }
        }
        for issue in seen.iter() {
            no_untrusted_edit_since(IssueAuthor::repository(issue), self.started, self.run_name)?;
        }
        for issue in seen.iter() {
            refuse_unusable_closing_issue(issue)?;
        }
        Ok(())
    }

    /// Fetch the pull request's current closing issues, retain all previously
    /// seen links, and enforce [`Self::check_known`]: an edit since the run
    /// started, then an untrusted author or any earlier untrusted title or
    /// body edit.
    pub(crate) fn check(&self, github: &GitHub) -> Result<()> {
        let current = github.closing_issues(&self.pr)?;
        self.check_known(&current)
    }
}

/// Fail with [`UntrustedEdit`] if `issue` has had an edit to its body or
/// title, since its Run `started`, by an account that is not a Trusted
/// account: a session started now would work from text no Trusted account
/// wrote.
pub(crate) fn no_untrusted_edit_since(
    author: IssueAuthor<'_>,
    started: DateTime<Utc>,
    run_name: &'static str,
) -> Result<()> {
    check_issue_edits(&GitHub::new(), author, started, run_name)
}

fn check_issue_edits(
    github: &GitHub,
    author: IssueAuthor<'_>,
    started: DateTime<Utc>,
    run_name: &'static str,
) -> Result<()> {
    match author.untrusted_edit(github, Some(started))? {
        Some(text) => Err(UntrustedEdit {
            number: author.issue().number,
            text,
            run_name,
        }
        .into()),
        None => Ok(()),
    }
}

/// Fail when `issue` must not be used as a linked closing issue: its author
/// is not a Trusted account, or an account that is not one edited its title
/// or body.
fn refuse_unusable_closing_issue(issue: &IssueUrl) -> Result<()> {
    match trust::closing_issue_trust(&GitHub::new(), issue)? {
        Some(why) => Err(trust::UnusableClosingIssue::new(issue, why).into()),
        None => Ok(()),
    }
}

/// Write `issue` to [`prompt::ISSUE_FILE`] in `worktree`, kept out of git,
/// for the session about to start to work from: its title, its body and only
/// the comments of Trusted accounts, as [`GitHub::issue_for_session`] gives
/// them. Written again before each session, so each has the latest.
pub(crate) fn hand_over_issue(author: IssueAuthor<'_>, worktree: &Path) -> Result<()> {
    skills::exclude(&Git::new(worktree), &format!("/{}", prompt::ISSUE_FILE))?;
    let text = GitHub::new()
        .session_issue(author.issue(), author.named())?
        .markdown;
    let path = worktree.join(prompt::ISSUE_FILE);
    fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))
}

fn hand_over_pull_request(
    pr: &crate::review::PullRequestUrl,
    closing_issues: &ClosingIssues,
    base: &str,
    branch: &str,
    worktree: &Path,
    ready: bool,
) -> Result<()> {
    let github = GitHub::new();
    let snapshot = github.fix_pull_request(pr)?;
    anyhow::ensure!(
        snapshot.base == base && snapshot.branch == branch,
        "pull request changed during Fix run"
    );
    if ready {
        let current = github
            .pr_snapshot(&pr.issue, &pr.url)?
            .context("pull request disappeared during Fix run")?;
        anyhow::ensure!(
            !current.pr.is_draft,
            "pull request became draft during Fix run"
        );
    }
    // Since-start edits fail first, before the issue text is read. An
    // untrusted author, or any older untrusted edit, fails in that same check.
    let linked = github.closing_issues(pr)?;
    closing_issues.check_known(&linked)?;
    let input = github.review_input(pr, &snapshot)?;
    closing_issues.check_known(&input.closing_issues)?;
    skills::exclude(&Git::new(worktree), "/.thirdshift-review-input.md")?;
    crate::processes::review::write_review_input(
        &worktree.join(".thirdshift-review-input.md"),
        &input.markdown,
    )
}

/// Issue `number`'s `text` was edited during its Run by an account that is
/// not a Trusted account, so the Run starts no further session.
#[derive(Debug)]
pub(crate) struct UntrustedEdit {
    number: u64,
    text: IssueText,
    run_name: &'static str,
}

impl std::fmt::Display for UntrustedEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "#{} {} edited since the {} started by an account that is not a Trusted account; starting no further session",
            self.number, self.text, self.run_name
        )
    }
}

impl std::error::Error for UntrustedEdit {}

/// The body of the pull request thirdshift opens for issue `number` when its
/// implement session pushed commits but opened none.
fn recovered_pr_body(number: u64) -> String {
    format!(
        "Closes #{number}\n\n\
         thirdshift opened this pull request: the implement session pushed its \
         commits but ended without opening one."
    )
}

/// A Delivery's worktree, its sessions, its Base fix, and its issue and pull
/// request on GitHub.
struct InWorktree<'a> {
    context: RepairContext<'a>,
    tracker: &'a Tracker,
    issue: &'a IssueUrl,
    worktree: &'a Worktree,
    base: &'a str,
    base_fix: &'a mut BaseFix,
    /// What a Base fix it starts is handed.
    child_asks: &'a ChildAsks,
    sessions: &'a Sessions<'a>,
    pull_request: &'a mut PullRequest,
    repair_cap: usize,
    protected_paths: &'a [String],
    scope: prompt::TicketScope,
}

impl InWorktree<'_> {
    /// A targeted Fix can hand off an already mergeable, held head before
    /// merging in a newer Base branch commit that would replace its checks.
    fn existing_sign_off_hold(&mut self) -> Result<Option<SignOffHold>> {
        let Some(hold) = &self.child_asks.sign_off_hold else {
            return Ok(None);
        };
        let head = self.worktree.head()?;
        let checks = ci::checks_with_retry(self.issue, &head)?;
        if !ci::only_sign_off_is_red(&checks, hold) {
            return Ok(None);
        }
        if let Some(closing_issues) = self.context.closing_issues() {
            closing_issues.check(&GitHub::new())?;
        }
        let mergeability = self
            .pull_request
            .sign_off_mergeability(&head, &hold.label)?;
        Ok((mergeability == Some(Mergeable::Yes)).then(|| hold.clone()))
    }
}

impl Outside for InWorktree<'_> {
    fn stage(&mut self, stage: Stage) {
        self.tracker.enter(stage);
    }

    fn catch_up(&mut self) -> Result<()> {
        self.worktree.fast_forward_to_origin()
    }

    fn session(&mut self, kind: Kind, prompt: &str) -> Result<Option<String>> {
        if matches!(kind, Kind::SpecReview) && self.child_asks.self_merge_check.is_some() {
            self.pull_request.before_opening_session()?;
        }
        let final_message = self.sessions.run(kind, prompt)?;
        self.pull_request.ensure_actionable(false)?;
        Ok(final_message)
    }

    fn implementation(
        &mut self,
        kind: Kind,
        prompt: &str,
        continuation: Option<&str>,
    ) -> Result<Option<String>> {
        let base = self.base;
        let pull_request = &mut *self.pull_request;
        if self.child_asks.self_merge_check.is_some() {
            pull_request.before_opening_session()?;
        }
        let mut continue_with = |committed: bool| {
            crate::implement::continue_with(continuation, committed, base, pull_request)
        };
        let final_message =
            self.sessions
                .run_implementation(kind, prompt, Some(&mut continue_with))?;
        self.pull_request.ensure_actionable(false)?;
        Ok(final_message)
    }

    fn confirm_needs_info(&mut self) -> Result<()> {
        crate::implement::confirm_needs_info(&GitHub::new().issue_labels(self.issue)?)
    }

    fn security_review(&mut self, prompt: &str) -> Result<SecurityOutcome> {
        step::Step {
            sessions: self.sessions,
            worktree: self.worktree,
            issue: self.issue,
            base: self.base,
        }
        .run(self.pull_request, prompt)
    }

    fn record_security_review(&mut self, entry: &str) -> Result<()> {
        self.pull_request.record_security_review(entry)
    }

    fn push(&mut self) -> Result<()> {
        if let Some(closing_issues) = self.context.closing_issues() {
            closing_issues.check(&GitHub::new())?;
        }
        self.pull_request.ensure_actionable(false)?;
        self.worktree.push_if_actionable(&mut || {
            self.context.check_before_publish(&GitHub::new())?;
            self.pull_request.ensure_actionable(false)
        })
    }

    fn open_missing_pr(&mut self) -> Result<()> {
        if self.pull_request.actionable_head(false, None)?.is_some() {
            return Ok(());
        }
        anyhow::ensure!(
            self.worktree.ahead_merge_base(self.base)?.is_some(),
            "the implement session made no commits and opened no pull request"
        );
        progress::step(format_args!(
            "the implement session pushed {} without opening a pull request; \
             opening it in the session's place",
            self.worktree.branch()
        ));
        let title = GitHub::new().issue_title(self.issue)?;
        self.pull_request
            .open_if_absent(&title, &recovered_pr_body(self.issue.number))
    }

    fn write_built_with(&mut self, choice: &Choice) -> Result<()> {
        self.pull_request.write_built_with(choice)
    }

    fn mark_pr_ready(&mut self, checklist: Option<&str>) -> Result<Identified> {
        self.pull_request.mark_ready(checklist)
    }

    fn take_to_goal(&mut self, pr_url: &str, goal: Goal) -> Result<Resolution> {
        let mut outside = RunOutside {
            tracker: self.tracker,
            issue: self.issue,
            worktree: self.worktree,
            base: self.base,
            pr_url,
            base_fix: self.base_fix,
            child_asks: self.child_asks,
            sessions: self.sessions,
            pull_request: self.pull_request,
            ci_watch: ci::Watch::new(self.issue)
                .with_sign_off_hold(self.child_asks.sign_off_hold.as_ref()),
            protected_paths: self.protected_paths,
            scope: self.scope,
            context: self.context,
        };
        let (goal, hold) =
            match repair_loop::take_to_goal(&mut outside, self.base, goal, self.repair_cap) {
                Ok(hold) => (goal, hold),
                Err(hold) if hold.is::<crate::failed_run::MergeHold>() => {
                    match self.check_merge_label() {
                        Ok(()) => return Err(hold),
                        Err(error) => log_label_withdrawal(error)?,
                    }
                    (Goal::ReadyForReview, None)
                }
                Err(error) => {
                    log_label_withdrawal(error)?;
                    (Goal::ReadyForReview, None)
                }
            };
        // Ticket/Spec and Base CI Deliveries began with agent-authored or
        // reviewed work. Preserve exact-head evidence for a later Fix run.
        // An adopted PR cannot acquire that authority merely by passing CI.
        if (goal == Goal::ReadyForReview || hold.is_some())
            && !matches!(self.context, RepairContext::PullRequest { .. })
            && let Err(error) = self.record_delivered_head(pr_url)
        {
            progress::warn(
                &error,
                format_args!("could not record the delivered agent head"),
            );
        }
        Ok(Resolution::delivered(pr_url.to_owned(), goal, hold))
    }

    fn check_merge_label(&self) -> Result<()> {
        self.pull_request.check_merge_label()
    }

    fn delete_branch(&mut self) -> Result<()> {
        self.worktree.delete_from_origin()
    }

    fn issue_is_open(&mut self) -> Result<bool> {
        GitHub::new().completion().issue_is_open(self.issue)
    }

    fn close_issue(&mut self, comment: &str) -> Result<()> {
        GitHub::new().completion().close_issue(self.issue, comment)
    }

    fn interrupted(&mut self) -> bool {
        interrupt::requested()
    }

    fn step(&mut self, line: String) {
        progress::step(line);
    }

    fn warn(&mut self, error: &anyhow::Error, warning: String) {
        progress::warn(error, format_args!("{warning}"));
    }
}

impl InWorktree<'_> {
    fn record_delivered_head(&mut self, pr_url: &str) -> Result<()> {
        self.pull_request.ensure_actionable(true)?;
        let head = self.worktree.head()?;
        let pr = crate::review::PullRequestUrl::parse(pr_url)?;
        let marker = serde_json::json!({"authored_head": head});
        GitHub::new().comment_review(
            &pr,
            &format!("Delivery completed on agent-authored or reviewed head {head}.\n\n<!-- thirdshift-review {marker} -->\n"),
        )
    }
}

/// A failed Delivery's worktree and its pull request on GitHub. Worktree
/// owns preservation and the cleanup decision when this is dropped.
struct OnFailure<'a> {
    base: &'a str,
    worktree: Worktree,
    pull_request: &'a mut PullRequest,
    context: RepairContext<'a>,
}

impl FailedOutside for OnFailure<'_> {
    fn preserve_failed_run(&mut self, reason: &str) -> Result<Preserved> {
        if let Err(error) = self.pull_request.ensure_preservable() {
            self.worktree.retain_local();
            return Err(error);
        }
        self.worktree
            .preserve_failed_run(self.base, reason, &mut || {
                if let RepairContext::Issue(guard) = self.context {
                    guard.check(&GitHub::new().completion())?;
                }
                self.pull_request.ensure_preservable()
            })
    }

    fn finish_pr(&mut self, keep_ready: bool) -> Result<Option<String>> {
        self.pull_request.finish_failed_run(keep_ready)
    }

    fn interrupted(&mut self) -> bool {
        interrupt::requested()
    }

    fn step(&mut self, line: String) {
        progress::step(line);
    }
}

/// What a Run's Repair loop reaches outside itself: the Run's worktree, its
/// Repair sessions, its Base fix, its issue and its pull request.
struct RunOutside<'a> {
    context: RepairContext<'a>,
    tracker: &'a Tracker,
    issue: &'a IssueUrl,
    worktree: &'a Worktree,
    base: &'a str,
    pr_url: &'a str,
    base_fix: &'a mut BaseFix,
    /// What a Base fix it starts is handed.
    child_asks: &'a ChildAsks,
    sessions: &'a Sessions<'a>,
    pull_request: &'a mut PullRequest,
    ci_watch: ci::Watch<'a>,
    /// Globs that hold Self-merge when a changed path matches. Empty when
    /// this Delivery has nothing to hold.
    protected_paths: &'a [String],
    scope: prompt::TicketScope,
}

impl RunOutside<'_> {
    fn check_closing_issues(&self) -> Result<()> {
        if let Some(closing_issues) = self.context.closing_issues() {
            closing_issues.check(&GitHub::new())?;
        }
        Ok(())
    }

    fn finish_session_or_fix<T>(&mut self, result: Result<T>) -> Result<()> {
        let checked = self.check_closing_issues();
        match (result, checked) {
            (_, Err(err)) if ClosingIssues::is_untrusted_closing_issue(&err) => return Err(err),
            (Err(err), _) => return Err(err),
            (Ok(_), Err(err)) => return Err(err),
            (Ok(_), Ok(())) => {}
        }
        self.refresh_built_with()
    }

    /// A Repair or Base fix may have reported a new Harness version. Refresh
    /// attribution while the PR is still actionable, before any Self-merge.
    fn refresh_built_with(&mut self) -> Result<()> {
        self.pull_request.ensure_actionable(true)?;
        if let Err(error) = self.pull_request.write_built_with(&self.child_asks.harness) {
            progress::warn(
                &error,
                format_args!("could not write the Built-with line in the pull request's body"),
            );
        }
        Ok(())
    }
}

impl repair_loop::Outside for RunOutside<'_> {
    type Pending = PendingMerge;

    fn stage(&mut self, stage: Stage) {
        self.tracker.enter(stage);
    }

    fn merge_base_branch(&mut self) -> Result<Merge> {
        self.check_closing_issues()?;
        self.pull_request.ensure_actionable(true)?;
        self.worktree.merge_base_branch(self.base)
    }

    fn merge_new_commits(&mut self, observed: ForeignCommits) -> Result<Merge> {
        self.worktree.merge_new_commits(observed)
    }

    fn ensure_merged(&mut self, pending: &PendingMerge) -> Result<()> {
        self.worktree.ensure_merged(pending)
    }

    fn push(&mut self) -> Result<()> {
        self.check_closing_issues()?;
        self.pull_request.ensure_actionable(true)?;
        self.worktree.push_if_actionable(&mut || {
            self.context.check_before_publish(&GitHub::new())?;
            self.pull_request.ensure_actionable(true)
        })
    }

    fn head(&mut self) -> Result<String> {
        self.worktree.head()
    }

    fn same_tree_as(&mut self, commit: &str) -> Result<bool> {
        self.worktree.same_tree_as(commit)
    }

    fn base_branch_moved(&mut self) -> Result<bool> {
        self.worktree.base_branch_moved(self.base)
    }

    fn new_commits_on_origin(&mut self) -> Result<ForeignCommits> {
        self.check_closing_issues()?;
        self.pull_request.ensure_actionable(true)?;
        self.worktree.new_commits_on_origin()
    }

    fn assess_ci(&mut self, head: &str, base_commit: Option<&str>) -> Result<Ci> {
        self.check_closing_issues()?;
        let closing_issues = self.context.closing_issues();
        self.ci_watch.assess(
            head,
            base_commit,
            &mut |label| {
                if let Some(closing_issues) = closing_issues {
                    closing_issues.check(&GitHub::new())?;
                }
                self.pull_request.actionable_head(true, label)
            },
            &mut |watched| Ok(self.worktree.new_commits_on_origin()?.origin_head() != watched),
        )
    }

    fn ci_fix_completed(&mut self, head: String, failed: FailedChecks) {
        self.ci_watch.after_repair(head, failed);
    }

    fn repair(&mut self, kind: Kind, repair: Repair) -> Result<()> {
        let (base, pr_url) = (self.base, self.pr_url);
        let subject = self.context.subject();
        let branch = self.worktree.branch();
        let prompt = match repair {
            Repair::Conflict(Upstream::BaseBranch) => {
                prompt::conflict_repair(subject, base, branch, pr_url, self.scope)
            }
            Repair::Conflict(Upstream::IssueBranch) => {
                prompt::conflict_repair(subject, branch, branch, pr_url, self.scope)
            }
            Repair::CiFix(failed) => {
                prompt::ci_fix_repair(subject, base, branch, pr_url, failed, self.scope)
            }
            Repair::Review { from } => {
                prompt::review_repair(subject, branch, pr_url, from, self.scope)
            }
        };
        self.check_closing_issues()?;
        self.pull_request.ensure_actionable(true)?;
        let result = self.sessions.run(kind, &prompt);
        self.finish_session_or_fix(result)
    }

    fn sees_inherited_failures(&mut self) -> bool {
        self.base_fix.sees_inherited_failures()
    }

    fn base_fix(&mut self, base_commit: &str, failed: &FailedChecks) -> Result<()> {
        self.check_closing_issues()?;
        let outside = base_fix::LaunchAndGitHub {
            launch: self.worktree.launch(),
            issue: self.issue,
            asks: self.child_asks,
            spec_pr: self.pull_request.spec_pr().cloned(),
        };
        let result = self
            .base_fix
            .fix(outside, self.pr_url, self.base, base_commit, failed);
        self.finish_session_or_fix(result)
    }

    fn pr_mergeable(&mut self) -> Result<bool> {
        self.check_closing_issues()?;
        self.pull_request.is_mergeable()
    }

    fn ensure_pr_ready_and_mergeable(&mut self) -> Result<()> {
        self.check_closing_issues()?;
        self.pull_request.ensure_ready_and_mergeable()
    }

    fn sign_off_is_ready(&mut self, head: &str, label: &str) -> Result<bool> {
        self.check_closing_issues()?;
        match self.pull_request.sign_off_mergeability(head, label)? {
            Some(Mergeable::Yes) => Ok(true),
            None | Some(Mergeable::No) => Ok(false),
            Some(Mergeable::Unknown) => anyhow::bail!(
                "GitHub has not worked out whether PR {} is mergeable",
                self.pr_url
            ),
        }
    }

    fn merge(&mut self, watched: &repair_loop::WatchedHead) -> Result<MergeAttempt> {
        self.check_closing_issues()?;
        let check = self
            .child_asks
            .self_merge_check
            .as_ref()
            .map(|check| (check, self.worktree.launch()));
        self.pull_request.merge_with_check(&watched.commit, || {
            use crate::worktree::BaseRelationship;
            use repair_loop::WatchedCi;
            let relationship = self.worktree.relationship_to_base(
                self.base,
                &watched.commit,
                watched.ci == WatchedCi::Absent,
            )?;
            let github = GitHub::new();
            match self.context {
                RepairContext::Issue(guard) => guard.check(&github)?,
                RepairContext::PullRequest { closing_issues, .. } if check.is_some() => {
                    closing_issues.check(&github)?;
                }
                RepairContext::PullRequest { .. } | RepairContext::BaseBranch(_) => {}
            }
            let missing_ci = || crate::failed_run::MergeHold {
                reason: format!(
                    "CI has not passed on {} after merging in {}; the PR stays ready for review",
                    ci::short(&watched.commit),
                    self.base,
                ),
            };
            match relationship {
                BaseRelationship::Current if watched.ci != WatchedCi::MissingAfterBaseUpdate => {
                    Ok(true)
                }
                _ if github.base_has_merge_queue(self.issue, self.base)? => Ok(true),
                BaseRelationship::Behind => Ok(false),
                BaseRelationship::Current => Err(missing_ci().into()),
                BaseRelationship::Merged(older_heads) => {
                    for head in older_heads {
                        if !github.checks_on(self.issue, &head)?.is_empty() {
                            return Err(missing_ci().into());
                        }
                    }
                    // The repository had no checks on either side of the update.
                    Ok(!matches!(
                        self.worktree
                            .relationship_to_base(self.base, &watched.commit, false)?,
                        BaseRelationship::Behind
                    ))
                }
            }
        }, check)
    }

    fn merge_hold(&mut self) -> Result<Option<String>> {
        if self.protected_paths.is_empty() {
            return Ok(None);
        }
        let spec = format!("origin/{}...HEAD", self.base);
        // `--no-renames`: include both endpoints of a move, because removing
        // a protected source still touches it. `-z`: names stay unquoted,
        // so `secrets/kéy.txt` still matches `secrets/**`.
        // Line splitting would also cut a name holding a newline in two.
        let listed = Git::new(self.worktree.path()).run_bytes(&[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &spec,
        ])?;
        Ok(protected_hold(
            self.protected_paths,
            listed
                .split(|byte| *byte == 0)
                .filter(|name| !name.is_empty()),
        ))
    }

    fn interrupt_requested(&mut self) -> bool {
        interrupt::requested()
    }

    fn progress(&mut self, line: String) {
        progress::step(line);
    }
}

/// The protected paths among `paths`, named in the hold a Self-merge reports.
/// None when nothing matches. Paths are raw diff bytes, so names git would
/// quote still match. `*` stays inside one path segment, `**` crosses
/// segments, and `?` is one character other than `/`.
fn protected_hold<'a>(
    patterns: &[String],
    paths: impl Iterator<Item = &'a [u8]>,
) -> Option<String> {
    let mut matched: Vec<&[u8]> = paths
        .filter(|path| {
            patterns
                .iter()
                .any(|pattern| glob_match(pattern.as_bytes(), path))
        })
        .collect();
    if matched.is_empty() {
        return None;
    }
    matched.sort_unstable();
    matched.dedup();
    let listed = matched
        .iter()
        .map(|path| String::from_utf8_lossy(path))
        .collect::<Vec<_>>()
        .join(", ");
    Some(if matched.len() == 1 {
        format!(
            "protected path {listed} holds the Self-merge; the pull request stays ready for review"
        )
    } else {
        format!(
            "protected paths {listed} hold the Self-merge; the pull request stays ready for review"
        )
    })
}

/// Whether `pattern` matches the whole of `path`.
fn glob_match(pattern: &[u8], path: &[u8]) -> bool {
    let mut pattern_at = 0;
    let mut path_at = 0;
    while pattern_at < pattern.len() {
        if pattern[pattern_at] == b'*' && pattern.get(pattern_at + 1) == Some(&b'*') {
            pattern_at += 2;
            if pattern.get(pattern_at) == Some(&b'/') {
                pattern_at += 1;
            }
            if pattern_at == pattern.len() {
                return true;
            }
            // The rest of the pattern starts at a segment boundary. `**` does
            // not match inside a name, so `**/key.txt` is not `mykey.txt`.
            let mut rest = path_at;
            loop {
                if glob_match(&pattern[pattern_at..], &path[rest..]) {
                    return true;
                }
                if rest >= path.len() {
                    return false;
                }
                while rest < path.len() && path[rest] != b'/' {
                    rest += 1;
                }
                if rest == path.len() {
                    return false;
                }
                rest += 1;
            }
        } else if pattern[pattern_at] == b'*' {
            pattern_at += 1;
            loop {
                if glob_match(&pattern[pattern_at..], &path[path_at..]) {
                    return true;
                }
                if path_at == path.len() || path[path_at] == b'/' {
                    return false;
                }
                path_at += 1;
            }
        } else if pattern[pattern_at] == b'?' {
            if path_at == path.len() || path[path_at] == b'/' {
                return false;
            }
            pattern_at += 1;
            path_at += utf8_char_len(&path[path_at..]);
        } else {
            if path_at == path.len() || pattern[pattern_at] != path[path_at] {
                return false;
            }
            pattern_at += 1;
            path_at += 1;
        }
    }
    path_at == path.len()
}

/// Bytes of the UTF-8 character at the start of `bytes`. A lone non-UTF-8
/// byte counts as one, so `?` still advances.
fn utf8_char_len(bytes: &[u8]) -> usize {
    let width = match bytes[0] {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => return 1,
    };
    if bytes.len() >= width && bytes[1..width].iter().all(|byte| byte & 0xC0 == 0x80) {
        width
    } else {
        1
    }
}

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
