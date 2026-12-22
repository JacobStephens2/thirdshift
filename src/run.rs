//! One Run: from an Issue URL to a checked PR, or to a Failed run. An issue
//! with sub-issues is a Spec instead, handed to a Spec run.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use chrono::{DateTime, TimeDelta, Utc};

use crate::asks::Asks;
use crate::base_fix::{Advice, BaseFix};
use crate::branch::{self, Selection};
use crate::child_run::{ChildAsks, Kind, SpecPr};
use crate::claim::{self, Claim};
use crate::command_limit;
use crate::delivery::{Delivery, Opening};
use crate::failed_run::FailedRun;
use crate::github::{GitHub, Ticket};
use crate::interrupt;
use crate::issue::IssueUrl;
use crate::launch::LaunchDirectory;
use crate::logs::{self, Work};
use crate::merge_label::MergeLabel;
use crate::progress;
#[cfg(test)]
use crate::prompt;
use crate::session::Logs;
use crate::spec_run;
use crate::trust;
use crate::worktree::Worktree;

/// Where a Run takes its PR: ready for review, or, in a Merge run, merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal {
    ReadyForReview,
    Merged,
}

impl Goal {
    /// The merge flag when the command gave one, otherwise a merge when
    /// `merge_always` is set.
    pub fn from_flag(asked: Option<Self>, merge_always: bool) -> Self {
        asked.unwrap_or(if merge_always {
            Self::Merged
        } else {
            Self::ReadyForReview
        })
    }

    /// What became of the PR once the Run reached this goal, as in
    /// "PR <url> is merged" and a Run notification's subject.
    pub fn outcome(self) -> &'static str {
        match self {
            Goal::ReadyForReview => "ready for review",
            Goal::Merged => "merged",
        }
    }
}

/// A successful Ticket run ending: a PR, a bug handed back for information,
/// a Base branch CI-fix with no commit, or a Custom process's Architecture
/// review ending before Delivery.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolution {
    PullRequest {
        url: String,
        goal: Goal,
    },
    Held {
        url: String,
        hold: Box<ReviewHold>,
    },
    NotReproduced {
        comment_url: String,
    },
    ArchitectureReview {
        url: String,
        reason: String,
    },
    BaseCiUnchanged {
        url: String,
        base: String,
        commit: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReviewHold {
    SignOff(crate::config::SignOffHold),
    SelfMergeCheck(String),
}

impl std::fmt::Display for ReviewHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignOff(hold) => hold.fmt(f),
            Self::SelfMergeCheck(reason) => {
                write!(f, "{}{reason}", crate::self_merge_check::HOLD_PREFIX)
            }
        }
    }
}

impl Resolution {
    pub fn delivered(url: String, goal: Goal, hold: Option<ReviewHold>) -> Self {
        match hold {
            Some(hold) => Self::Held {
                url,
                hold: Box::new(hold),
            },
            None => Self::PullRequest { url, goal },
        }
    }

    pub fn goal(&self) -> Option<Goal> {
        match self {
            Self::PullRequest { goal, .. } => Some(*goal),
            Self::Held { .. } => Some(Goal::ReadyForReview),
            Self::NotReproduced { .. }
            | Self::ArchitectureReview { .. }
            | Self::BaseCiUnchanged { .. } => None,
        }
    }

    pub fn review_hold(&self) -> Option<&ReviewHold> {
        match self {
            Self::Held { hold, .. } => Some(hold),
            Self::PullRequest { .. }
            | Self::NotReproduced { .. }
            | Self::ArchitectureReview { .. }
            | Self::BaseCiUnchanged { .. } => None,
        }
    }

    /// The PR, triage comment, review issue or unchanged Base branch commit.
    pub fn url(&self) -> &str {
        match self {
            Self::PullRequest { url, .. } | Self::Held { url, .. } => url,
            Self::NotReproduced { comment_url } => comment_url,
            Self::ArchitectureReview { url, .. } => url,
            Self::BaseCiUnchanged { url, .. } => url,
        }
    }
}

/// A Ticket run, or a Spec run, that completed without failure.
pub struct Reached {
    pub resolution: Resolution,
    /// The issue labelling that authorized a completed Self-merge.
    pub(crate) merge_label: Option<Box<MergeLabel>>,
    /// The most recent session's log, if a session was started.
    pub log: Option<PathBuf>,
    /// In a Spec run, a line on each Ticket it landed; empty in a Run.
    pub ticket_lines: Vec<String>,
}

/// How much earlier than its start a Run counts untrusted edits from. It
/// covers the gap since the trust check that let it start, and GitHub's
/// clock running behind this machine's: an edit in either is still caught.
pub(crate) const STARTED_MARGIN: TimeDelta = TimeDelta::minutes(5);

/// How a Run, or a Spec run, ended.
pub struct Ended {
    pub outcome: Result<Reached, FailedRun>,
    /// What became of the Base fix it started or waited on, if any, as
    /// [`BaseFix::report`] tells it.
    pub base_fix: Option<String>,
    /// What it says after its cause, if Inherited failures failed it with no
    /// Base fix taken, as [`BaseFix::into_advice`] gives it.
    pub advice: Vec<Advice>,
}

/// What started a Run, or a Spec run, which says where its Base branch comes
/// from when it isn't a Continuation's open pull request that says.
#[derive(Clone, Copy)]
pub enum StartedBy<'a> {
    /// `thirdshift <Issue URL>`: the Base branch is the branch checked out
    /// in the Launch directory.
    Command {
        authors: &'a [String],
        security_fix_harness: Option<&'a crate::harness::Choice>,
    },
    /// A Pass, dispatching an issue: the Base branch is that Pass's, whatever the
    /// Launch directory has checked out.
    Dispatch {
        base: &'a str,
        authors: &'a [String],
    },
    /// A Pickup Pass carries its author exclusions into a dispatched Spec run.
    Pickup {
        base: &'a str,
        skip_authors: &'a crate::skip_authors::SkipAuthors,
        authors: &'a [String],
        /// The Claim count observed when Pickup refreshed its Ready issue.
        claim_generation: usize,
        first_pr_bodies: &'a branch::FirstPrBodies,
    },
    /// Another thirdshift, as this child Run, a Ticket's Run in a Spec run or
    /// a Base fix: the Base branch is the one the child Run was given.
    Child {
        kind: &'a Kind,
        named_author: Option<&'a str>,
    },
}

impl<'a> StartedBy<'a> {
    /// The child Run this is, if another thirdshift started it.
    fn child(self) -> Option<&'a Kind> {
        match self {
            StartedBy::Child { kind, .. } => Some(kind),
            StartedBy::Command { .. } | StartedBy::Dispatch { .. } | StartedBy::Pickup { .. } => {
                None
            }
        }
    }

    /// Whether the Run, or the Spec run, makes the Claim on its issue: a
    /// child Run makes none, so that only the issue the Day shift would look
    /// at carries one.
    fn makes_claim(self) -> bool {
        self.child().is_none()
    }

    /// The Base branch the Run was given, if what started it gave one.
    fn given_base(self) -> Option<&'a str> {
        match self {
            StartedBy::Command { .. } => None,
            StartedBy::Dispatch { base, .. } | StartedBy::Pickup { base, .. } => Some(base),
            StartedBy::Child { kind, .. } => Some(kind.base()),
        }
    }

    fn authors(self) -> &'a [String] {
        match self {
            Self::Command { authors, .. }
            | Self::Dispatch { authors, .. }
            | Self::Pickup { authors, .. } => authors,
            Self::Child { .. } => &[],
        }
    }
}

/// [`run`] the Run on `issue` that `started_by` started and that is asked
/// `asks`, to its end, with the Model and Effort in `asks` settled on the
/// Harness's names for them once checked. Its Run notification, if `asks`
/// has it send one, is for what started the Run to send, once it has ended.
pub fn run_to_end(issue: &IssueUrl, asks: &mut Asks, started_by: StartedBy) -> Ended {
    run_process_to_end(issue, asks, started_by, "ticket-run")
}

/// Dispatch still chooses Spec or Ticket; only a Ticket runs `process`.
pub(crate) fn run_process_to_end(
    issue: &IssueUrl,
    asks: &mut Asks,
    started_by: StartedBy,
    process: &str,
) -> Ended {
    let mut base_fix = BaseFix::new(started_by.child(), asks.base_fix.clone());
    let mut outcome = run(issue, asks, started_by, &mut base_fix, process);
    if let Err(failed) = &mut outcome
        && let Some(recovery) = &mut failed.recovery
    {
        if crate::failed_run::out_of_disk(&failed.error) {
            recovery.add_out_of_disk();
        }
        recovery.add_child_work(base_fix.local_work().iter().cloned());
    }
    Ended {
        outcome,
        base_fix: base_fix.report(),
        advice: base_fix.into_advice(),
    }
}

/// Take `issue` to a ready PR, or in a Merge run a merged one. Any failure
/// after the worktree exists, including a merge that fails, goes through the
/// Failed run path. The worktree and the local
/// Issue branch are gone when this returns, except
/// that a Failed run whose work did not reach origin keeps the worktree and
/// branch. With `asks.launch_pull`, the Launch directory's checkout of the
/// Base branch, if that is the branch checked out, is first brought up to
/// date with origin.
///
/// The Launch directory is opened first, with its Origin match, the check
/// that `issue` is open and the git identity check. A Run started by its
/// command then checks the Harness, Model and Effort its sessions run on, as
/// `asks` say, and those of its Security review where they differ, settling
/// the Model and Effort in them on the Harness's names:
/// one started by another thirdshift, or dispatched by a pass, runs on what
/// that command checked. Only then is what it hands on to every child Run
/// built from `asks`. The rest is [`start`], through the Launch directory,
/// GitHub and the logs.
///
/// `base_fix` is the one Base fix the Run, or a Spec run for its Spec PR, may
/// start, or wait on, when its only red checks are Inherited failures: what
/// `asks` ask about one is already in it.
fn run(
    issue: &IssueUrl,
    asks: &mut Asks,
    started_by: StartedBy,
    base_fix: &mut BaseFix,
    process: &str,
) -> Result<Reached, FailedRun> {
    let directory = LaunchDirectory::open_for_run(issue)?;
    let started = Utc::now() - STARTED_MARGIN;
    let direct = matches!(started_by, StartedBy::Command { .. });
    if direct {
        // An explicit command counts toward Pass admission and is never refused a slot.
        command_limit::hold_slot(&issue.repo());
    }
    let github = GitHub::new();
    let author = match started_by {
        StartedBy::Command { authors, .. } | StartedBy::Pickup { authors, .. } => {
            let author =
                trust::IssueAuthor::authorize(&github, issue, authors)?.ok_or_else(|| {
                    anyhow::anyhow!("#{} {}", issue.number, trust::UntrustedIssue::Author)
                })?;
            match author.ready_trust(&github, direct) {
                Ok(None) => {}
                Ok(Some(check)) if direct && !matches!(check, trust::UntrustedIssue::Edited(_)) => {
                    progress::step(format!("warning: #{} {check}", issue.number));
                }
                Ok(Some(check)) => return Err(anyhow::anyhow!("#{} {check}", issue.number).into()),
                Err(error) if direct && author.named().is_none() => progress::step(format!(
                    "warning: could not check trust for #{}: {error:#}",
                    issue.number
                )),
                Err(error) => return Err(error.into()),
            }
            if let Some(login) = author.named() {
                logs::named_issue_author(issue, login);
            }
            author
        }
        StartedBy::Child { named_author, .. } => trust::IssueAuthor::from_run(issue, named_author),
        StartedBy::Dispatch { .. } => trust::IssueAuthor::repository(issue),
    };
    if let StartedBy::Command {
        security_fix_harness: Some(choice),
        ..
    } = started_by
        && *choice != asks.harness
        && crate::asks::issue_uses_security_routes(&github.issue_labels(issue)?)
    {
        asks.harness = choice.clone();
    }
    let tickets = match started_by.child() {
        Some(_) => Vec::new(),
        None => github.tickets(issue)?,
    };
    let checked_spec_route = !tickets.is_empty()
        && !matches!(started_by, StartedBy::Pickup { .. })
        && spec_run::check_spec_route(&github, issue, asks)?;
    if direct && !checked_spec_route {
        asks.harness.check_with_security_review(
            &mut asks.security_review_harness,
            asks.security_review_default.as_mut(),
        )?;
    }
    let asks = &*asks;
    let child_asks = ChildAsks::of(asks);
    let mut outside = LaunchAndGitHub {
        retry: match started_by {
            StartedBy::Pickup {
                claim_generation: 0,
                ..
            } => crate::worktree::Retry::IssueUrl(issue, &asks.trust_authors),
            StartedBy::Pickup { .. }
            | StartedBy::Command { .. }
            | StartedBy::Dispatch { .. }
            | StartedBy::Child { .. } => crate::worktree::Retry::OriginalCommand,
        },
        skip_authors: match started_by {
            StartedBy::Pickup { skip_authors, .. } => skip_authors,
            StartedBy::Command { .. } | StartedBy::Dispatch { .. } | StartedBy::Child { .. } => {
                &Default::default()
            }
        },
        authors: started_by.authors(),
        author,
        directory: &directory,
        first_pr_bodies: match started_by {
            StartedBy::Pickup {
                first_pr_bodies, ..
            } => Some(first_pr_bodies),
            StartedBy::Command { .. } | StartedBy::Dispatch { .. } | StartedBy::Child { .. } => {
                None
            }
        },
        goal: asks.goal,
        merge_label_from: &asks.merge_label_from,
        merge_label: None,
        security_review: child_asks.security_review,
        child_asks: &child_asks,
        base_fix,
        logs: Logs::of_run(issue),
        claim: None,
        issue_branch: None,
        child: started_by.child().is_some(),
        scope: crate::prompt::TicketScope::for_child(started_by.child()),
        diagnose_bugs: !matches!(started_by.child(), Some(Kind::BaseFix { .. })),
        spec_pr: started_by.child().and_then(Kind::spec_pr).cloned(),
        started,
        process,
    };
    let outcome = start(
        &mut outside,
        issue,
        asks,
        started_by,
        directory.checked_out(),
        tickets,
    );
    outside.record_branch_left();
    outcome
}

/// [`run`], once the Launch directory is open, with `checked_out` the branch
/// checked out there, through `outside`.
///
/// The Base branch `started_by` gave the Run, if it gave one, stands in for
/// the checked-out branch as the Base branch: the Spec branch or the Base
/// branch of the Run that started a child Run, or the Base branch of the
/// Pass that dispatched this one. A Continuation's
/// open pull request's base beats either. Unless the Run is a child Run, an
/// issue with sub-issues is a Spec, taken on by a Spec run instead, whose
/// Spec branch is picked like an Issue branch, running as many Tickets at
/// once as `asks.tickets_at_once` says. A `parallel` the command asked for,
/// as `asks.parallel_asked` says, on an issue with no sub-issues fails before
/// any work, as does a Spec whose Tickets are all closed with no Spec branch
/// to continue.
///
/// Once those checks pass, and the Base branch is settled and, if asked,
/// pulled, an interrupt stops the Run. Then, before the worktree is created,
/// the Run, or the Spec run, makes the Claim on `issue`, unless it is a child
/// Run. A Claim that can't be made fails it there, before any work. Once the
/// Run, or the Spec run, has ended, the Claim is ended with the goal it
/// reached, or none if it failed: see [`claim::Claim::end`].
fn start<O: Outside>(
    outside: &mut O,
    issue: &IssueUrl,
    asks: &Asks,
    started_by: StartedBy,
    checked_out: Option<&str>,
    tickets: Vec<Ticket>,
) -> Result<Reached, FailedRun> {
    outside.started(match (started_by.child(), tickets.is_empty()) {
        (Some(Kind::BaseFix { .. }), _) => Work::BaseFix(issue),
        (_, true) => Work::Run(issue),
        (_, false) => Work::SpecRun(issue),
    });
    if asks.parallel_asked && tickets.is_empty() {
        return Err(anyhow!(
            "parallel is only for a Spec, and #{} has no sub-issues",
            issue.number
        )
        .into());
    }
    let selection = outside.select()?;
    // A Spec implemented some other way: the Spec run leaves it be.
    if matches!(selection, Selection::Fresh { .. })
        && spec_run::all_closed(tickets.iter().map(|ticket| ticket.is_open))
    {
        return Err(
            anyhow!("every Ticket is closed and there is no Spec branch; nothing to do").into(),
        );
    }
    let given = started_by.given_base();
    let named = selection
        .pr_base(given, checked_out, |line| outside.step(line))
        .or(given);
    let base = outside.prepare_base_branch(named, asks.launch_pull)?;

    if outside.interrupted() {
        return Err(FailedRun {
            interrupted: true,
            ..anyhow!("interrupted").into()
        });
    }
    let claims = started_by.makes_claim();
    if claims {
        outside.make_claim()?;
    }
    let is_spec = !tickets.is_empty();
    let scope = crate::prompt::TicketScope::for_child(started_by.child());
    let mut outcome = start_in_worktree(
        outside,
        issue,
        tickets,
        &selection,
        &base,
        asks.tickets_at_once,
        scope,
    );
    if let Err(failed) = &outcome
        && crate::session::limits::plan_usage_paused(&failed.error).is_some()
    {
        // A Paused Command's record keeps the command that continues it.
        logs::resumable(&crate::args::continuation(issue, asks, is_spec));
    }
    if let Err(failed) = &mut outcome
        && let Some(recovery) = &mut failed.recovery
    {
        recovery.add_command_context(
            crate::recovery::Continuation {
                command: crate::args::continuation(issue, asks, is_spec),
                launch: outside.launch_path().to_path_buf(),
                base: base.clone(),
                branch: selection.branch().to_string(),
            },
            matches!(selection, Selection::Continuation { .. }),
        );
        if let Some(review) = &asks.security_review_harness
            && review.chosen_by == crate::harness::ChosenBy::SecurityConfig
            && review.harness != asks.harness.harness
        {
            recovery.add_security_review_harness(review.harness);
        }
    }
    if claims {
        let comment = outcome
            .as_ref()
            .err()
            .map(|failed| failed.comment(Some(selection.branch())));
        outside.end_claim(claim_ending(&outcome), comment);
    }
    outcome
}

/// How `outcome`, a Run's or a Spec run's, ends its Claim.
fn claim_ending(outcome: &Result<Reached, FailedRun>) -> claim::Ending {
    match outcome {
        Ok(reached) => match &reached.resolution {
            Resolution::PullRequest { goal, .. } => claim::Ending::Reached(*goal),
            Resolution::Held { .. } => claim::Ending::Reached(Goal::ReadyForReview),
            Resolution::NotReproduced { .. } => claim::Ending::NotReproduced,
            Resolution::ArchitectureReview { .. } | Resolution::BaseCiUnchanged { .. } => {
                claim::Ending::BeforeDelivery
            }
        },
        // A refusal on every route still holds Self-merge, and it also
        // waits for the Day shift: the Claim becomes `agent-failed`.
        Err(failed) if failed.held() && hold_refused_every_route(&failed.error) => {
            claim::Ending::RoutesRefused
        }
        Err(failed) if failed.held() => claim::Ending::Held,
        Err(failed) if failed.waiting() => claim::Ending::Waiting,
        Err(failed) => claim::Ending::failed(&failed.error),
    }
}

/// A Security hold raised because every route refused. Other holds leave
/// the pull request ready without `agent-failed`.
fn hold_refused_every_route(error: &anyhow::Error) -> bool {
    error.chain().any(|layer| {
        layer
            .downcast_ref::<crate::security::review::Hold>()
            .is_some_and(crate::security::review::Hold::routes_refused)
    })
}

/// [`start`], from the worktree on: create it for the branch `selection`
/// picked, on the Base branch `base`, and take `issue` there, as a Spec run,
/// running up to `parallel` at once, if it has `tickets`.
fn start_in_worktree<O: Outside>(
    outside: &mut O,
    issue: &IssueUrl,
    tickets: Vec<Ticket>,
    selection: &Selection,
    base: &str,
    parallel: NonZeroUsize,
    scope: crate::prompt::TicketScope,
) -> Result<Reached, FailedRun> {
    let branch = selection.branch();
    let checkout = match selection {
        Selection::Fresh { .. } => Checkout::Fresh,
        Selection::Continuation { .. } => Checkout::Continuation,
    };
    let opening = crate::implement::opening(issue, base, selection, scope);
    let worktree = outside.worktree(checkout, branch, base)?;
    if !tickets.is_empty() {
        return outside.spec_run(tickets, worktree, selection, base, parallel);
    }
    outside.deliver(worktree, base, opening, selection)
}

/// How a Run's worktree comes by its Issue branch: started fresh from the
/// Base branch, or continued from origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Checkout {
    Fresh,
    Continuation,
}

/// What a Run's start does or reads outside itself, for its issue: the
/// Tickets, the logs, Issue branch selection, the Launch directory's Base
/// branch, the interrupt, the Claim, the worktree, the Spec run, the
/// Delivery and its progress lines.
trait Outside {
    /// The worktree the Run's work is done in.
    type Worktree;

    fn launch_path(&self) -> &Path;

    /// Record `work` as started.
    fn started(&mut self, work: Work);
    /// Select the Issue branch.
    fn select(&mut self) -> Result<Selection>;
    /// Settle the Base branch from `named`, the branch named for the Run, if
    /// any, else the branch checked out in the Launch directory: see
    /// [`LaunchDirectory::prepare_base_branch`], including its optional
    /// checkout update when `pull` is requested.
    fn prepare_base_branch(&mut self, named: Option<&str>, pull: bool) -> Result<String>;
    /// Whether the Run was interrupted.
    fn interrupted(&mut self) -> bool;
    /// Make the Claim on the issue.
    fn make_claim(&mut self) -> Result<()>;
    /// End the Claim made, as `ending` says the Run ended, posting
    /// `comment` on the issue if that ending owes it one.
    fn end_claim(&mut self, ending: claim::Ending, comment: Option<String>);
    /// Create the worktree for the Issue branch `branch`, by `checkout`, on
    /// the Base branch `base`.
    fn worktree(&mut self, checkout: Checkout, branch: &str, base: &str) -> Result<Self::Worktree>;
    /// Take the Spec, from its Spec branch in `worktree`, through a Spec run
    /// into the Base branch `base` with `tickets`, `parallel` at once.
    fn spec_run(
        &mut self,
        tickets: Vec<Ticket>,
        worktree: Self::Worktree,
        selection: &Selection,
        base: &str,
        parallel: NonZeroUsize,
    ) -> Result<Reached, FailedRun>;
    /// Take the issue, from its Issue branch in `worktree`, through the
    /// Delivery into the Base branch `base`, opening with `opening`.
    fn deliver(
        &mut self,
        worktree: Self::Worktree,
        base: &str,
        opening: Opening,
        selection: &Selection,
    ) -> Result<Reached, FailedRun>;
    /// Hand on the progress line `line`.
    fn step(&mut self, line: String);
}

/// The outside world of a Run on `issue` from the opened Launch directory
/// `directory`: GitHub, its git, the logs, the Claim it made, the worktree,
/// the Spec run and the Delivery to `goal`, with `base_fix` and the Run's
/// Session `logs`, its sessions on the Harness in `child_asks`, which it
/// hands on to every child Run.
struct LaunchAndGitHub<'a> {
    retry: crate::worktree::Retry<'a>,
    skip_authors: &'a crate::skip_authors::SkipAuthors,
    authors: &'a [String],
    author: trust::IssueAuthor<'a>,
    directory: &'a LaunchDirectory,
    first_pr_bodies: Option<&'a branch::FirstPrBodies>,
    goal: Goal,
    merge_label_from: &'a [String],
    merge_label: Option<MergeLabel>,
    /// Whether the Run runs its own Security review.
    security_review: bool,
    child_asks: &'a ChildAsks,
    base_fix: &'a mut BaseFix,
    logs: Logs,
    claim: Option<Claim<'a>>,
    issue_branch: Option<String>,
    child: bool,
    /// Child Ticket runs in a Spec run keep UI verification local.
    scope: crate::prompt::TicketScope,
    /// Base fixes have their own reproduction flow.
    diagnose_bugs: bool,
    /// The Spec PR a Ticket's Self-merge into its Spec branch depends on.
    spec_pr: Option<SpecPr>,
    /// When the Run began, less [`STARTED_MARGIN`], for its sessions' check
    /// for untrusted edits.
    started: DateTime<Utc>,
    /// The Process for this Ticket, after Spec dispatch has been decided.
    process: &'a str,
}

impl LaunchAndGitHub<'_> {
    /// Observe retained resources after acquisition, preservation and cleanup
    /// have finished. Neither success nor failure implies branch absence.
    fn record_branch_left(&self) {
        let Some(branch) = self.issue_branch.as_deref() else {
            return;
        };
        let git = self.directory.git().completion();
        let observed = (|| -> Result<bool> {
            let reference = format!("refs/heads/{branch}");
            if git
                .run(&["for-each-ref", "--format=%(refname)", &reference])?
                .lines()
                .any(|name| name == reference)
            {
                return Ok(true);
            }
            git.on_origin(branch)
        })();
        match observed {
            Ok(left) => logs::issue_branch(left.then_some(branch)),
            Err(error) => {
                logs::issue_branch(Some(branch));
                progress::step(format_args!(
                    "warning: could not check whether Issue branch {branch} remains: {error:#}"
                ));
            }
        }
    }

    /// The Delivery of the issue into the Base branch `base`.
    fn delivery<'d>(&'d mut self, base: &'d str) -> Delivery<'d> {
        Delivery {
            security_review: self.security_review,
            scope: self.scope,
            child_asks: self.child_asks,
            issue: self.author,
            base,
            goal: if self.merge_label.is_some() {
                Goal::Merged
            } else {
                self.goal
            },
            merge_label: self.merge_label.clone(),
            base_fix: self.base_fix,
            logs: &self.logs,
            started: self.started,
            repair_cap: self.child_asks.delivery_limits.repair_cap,
            protected_paths: &self.child_asks.delivery_limits.protected_paths,
        }
    }
}

impl<'a> Outside for LaunchAndGitHub<'a> {
    type Worktree = Worktree;

    fn launch_path(&self) -> &Path {
        self.directory.git().dir()
    }

    fn started(&mut self, work: Work) {
        logs::started(work, &self.child_asks.harness);
        if self.child {
            logs::issue_title(GitHub::new().issue_title(self.author.issue()).ok());
        }
    }

    fn select(&mut self) -> Result<Selection> {
        let mut selection = branch::select(
            self.directory.git(),
            &GitHub::new(),
            self.author.issue(),
            self.retry,
        )?;
        if let Some(first_pr_bodies) = self.first_pr_bodies {
            selection.retain_earlier_bodies(first_pr_bodies);
        }
        self.issue_branch = Some(selection.branch().into());
        logs::issue_branch(Some(selection.branch()));
        Ok(selection)
    }

    fn prepare_base_branch(&mut self, named: Option<&str>, pull: bool) -> Result<String> {
        let base = self.directory.prepare_base_branch(named)?;
        if pull {
            base.pull();
        }
        Ok(base.name().to_string())
    }

    fn interrupted(&mut self) -> bool {
        interrupt::requested()
    }

    fn make_claim(&mut self) -> Result<()> {
        let github = GitHub::new();
        let issue = self.author.issue();
        let merge_label = MergeLabel::before_claim(&github, issue, self.merge_label_from);
        interrupt::check()?;
        self.claim = Some(claim::make(
            self.author,
            self.directory.git(),
            self.issue_branch
                .as_deref()
                .expect("branch selected before Claim"),
        )?);
        match merge_label {
            Ok(label) => self.merge_label = label,
            Err(error) => progress::warn(
                &error,
                format_args!("could not check the merge label on #{}", issue.number),
            ),
        }
        logs::issue_title(github.issue_title(issue).ok());
        Ok(())
    }

    fn end_claim(&mut self, ending: claim::Ending, comment: Option<String>) {
        if let Some(claim) = self.claim.take() {
            claim.end(ending, comment);
        }
    }

    fn worktree(&mut self, checkout: Checkout, branch: &str, base: &str) -> Result<Worktree> {
        let (launch, repo) = (self.directory.git(), &self.author.issue().repo);
        match checkout {
            Checkout::Fresh => Worktree::create_fresh(launch, repo, branch, base),
            Checkout::Continuation => Worktree::continue_existing(launch, repo, branch, base),
        }
    }

    fn spec_run(
        &mut self,
        tickets: Vec<Ticket>,
        worktree: Worktree,
        selection: &Selection,
        base: &str,
        parallel: NonZeroUsize,
    ) -> Result<Reached, FailedRun> {
        let skip_authors = self.skip_authors;
        let authors = self.authors;
        spec_run::run(
            tickets,
            worktree,
            selection,
            self.delivery(base),
            parallel,
            skip_authors,
            authors,
        )
    }

    fn deliver(
        &mut self,
        worktree: Worktree,
        base: &str,
        opening: Opening,
        selection: &Selection,
    ) -> Result<Reached, FailedRun> {
        if self.process != "ticket-run" {
            let process = self.process;
            let spec_pr = self.spec_pr.clone();
            return crate::processes::ticket::run_custom(
                process,
                self.delivery(base),
                worktree,
                selection,
                spec_pr,
            );
        }
        let issue = self.author.issue();
        let labels = self
            .diagnose_bugs
            .then(|| GitHub::new().issue_labels(issue))
            .transpose()?;
        let opening = crate::implement::prepare(issue, base, &worktree, opening, labels.as_ref())?;
        let mut pull_request =
            crate::pull_request::PullRequest::for_selection(issue, selection, base, GitHub::new());
        if let Some(spec_pr) = self.spec_pr.clone() {
            pull_request.gate_self_merge_on(spec_pr);
        }
        self.delivery(base)
            .ticket_run(worktree, opening, &mut pull_request)
    }

    fn step(&mut self, line: String) {
        progress::step(line);
    }
}

#[cfg(test)]
mod tests {
    use anyhow::bail;

    use super::*;
    use crate::base_fix::BaseFixAsk;
    use crate::delivery::OpeningSession;
    use crate::github::{PrState, PullRequest};
    use crate::harness::Choice;
    use crate::labels::Labels;
    use crate::notification::NotificationAsk;

    /// What the Run's start did outside itself, in the order it did it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Call {
        /// Read the issue's Tickets.
        Tickets,
        /// Recorded the work as started: a Spec run if true, else a Run.
        Started { spec_run: bool },
        /// Selected the Issue branch.
        Select,
        /// Prepared the named Base branch with this checkout update policy.
        PrepareBaseBranch { named: Option<String>, pull: bool },
        /// Asked whether the Run was interrupted.
        Interrupted,
        /// Made the Claim.
        MakeClaim,
        /// Ended the Claim as this says the Run ended.
        EndClaim(claim::Ending),
        /// Created the worktree for this Issue branch, so, on this Base
        /// branch.
        Worktree(Checkout, String, String),
        /// Handed the worktree created so to the Spec run, with this many
        /// Tickets, into this Base branch, this many at once.
        SpecRun(Checkout, usize, String, usize),
        /// Handed the worktree created so to the Delivery, into this Base
        /// branch, opening with this prompt.
        Deliver(Checkout, String, String),
        /// Wrote this progress line.
        Step(String),
    }

    /// What the outside world answers. The Issue branch is a fresh
    /// `issue-7`, the issue has no Tickets, the checked-out `main` settles
    /// the Base branch when none is named, and nothing fails or is
    /// interrupted, unless scripted otherwise.
    #[derive(Default)]
    struct Script {
        /// Whether each Ticket is open.
        tickets: Vec<bool>,
        /// The Issue branch selected.
        selection: Option<Selection>,
        base_fails: bool,
        interrupted: bool,
        claim_fails: bool,
        worktree_fails: bool,
        /// Whether the Spec run or the Delivery fails.
        work_fails: bool,
        /// Whether the Delivery fails for a merge hold, its pull request
        /// left ready.
        work_held: bool,
    }

    /// The outside world as `script` answers it, with each call recorded in
    /// `calls`. The Spec run and the Delivery reach `goal`.
    struct Scripted {
        script: Script,
        goal: Goal,
        calls: Vec<Call>,
    }

    impl Scripted {
        fn new(script: Script) -> Self {
            Scripted {
                script,
                goal: Goal::ReadyForReview,
                calls: Vec::new(),
            }
        }

        /// How the Spec run or the Delivery ends.
        fn work_ends(&self) -> Result<Reached, FailedRun> {
            if self.script.work_fails {
                return Err(anyhow!("the work failed").into());
            }
            if self.script.work_held {
                return Err(anyhow::Error::new(crate::failed_run::MergeHold {
                    reason: "a protected path changed".to_string(),
                })
                .into());
            }
            Ok(Reached {
                merge_label: None,
                resolution: Resolution::PullRequest {
                    url: PR_URL.to_string(),
                    goal: self.goal,
                },
                log: None,
                ticket_lines: Vec::new(),
            })
        }
    }

    impl Outside for Scripted {
        /// How it was created.
        type Worktree = Checkout;

        fn launch_path(&self) -> &Path {
            Path::new("/launch")
        }

        fn started(&mut self, work: Work) {
            let spec_run = match work {
                Work::Run(_) | Work::BaseFix(_) => false,
                Work::SpecRun(_) => true,
                Work::Starting { .. }
                | Work::PickupRun(_)
                | Work::ArchitectRun(_)
                | Work::SecurityRun(_)
                | Work::ScoringRun(_)
                | Work::ReviewRun(_)
                | Work::FixRun(_)
                | Work::ReleaseRun(_)
                | Work::TriageRun { .. }
                | Work::Experiment(_)
                | Work::Process { .. }
                | Work::StewardTick => {
                    panic!("not a Run's work")
                }
            };
            self.calls.push(Call::Started { spec_run });
        }

        fn select(&mut self) -> Result<Selection> {
            self.calls.push(Call::Select);
            Ok(self.script.selection.take().unwrap_or_else(fresh))
        }

        fn prepare_base_branch(&mut self, named: Option<&str>, pull: bool) -> Result<String> {
            self.calls.push(Call::PrepareBaseBranch {
                named: named.map(String::from),
                pull,
            });
            if self.script.base_fails {
                bail!(
                    "base branch gone does not exist on origin or locally; \
                     create or obtain that branch first, or select a valid Base branch"
                );
            }
            Ok(named.unwrap_or(CHECKED_OUT).to_string())
        }

        fn interrupted(&mut self) -> bool {
            self.calls.push(Call::Interrupted);
            self.script.interrupted
        }

        fn make_claim(&mut self) -> Result<()> {
            self.calls.push(Call::MakeClaim);
            if self.script.claim_fails {
                bail!("could not make the Claim on #7");
            }
            Ok(())
        }

        fn end_claim(&mut self, ending: claim::Ending, _: Option<String>) {
            self.calls.push(Call::EndClaim(ending));
        }

        fn worktree(&mut self, checkout: Checkout, branch: &str, base: &str) -> Result<Checkout> {
            self.calls.push(Call::Worktree(
                checkout,
                branch.to_string(),
                base.to_string(),
            ));
            if self.script.worktree_fails {
                bail!("could not create the worktree");
            }
            Ok(checkout)
        }

        fn spec_run(
            &mut self,
            tickets: Vec<Ticket>,
            worktree: Checkout,
            _selection: &Selection,
            base: &str,
            parallel: NonZeroUsize,
        ) -> Result<Reached, FailedRun> {
            self.calls.push(Call::SpecRun(
                worktree,
                tickets.len(),
                base.to_string(),
                parallel.get(),
            ));
            self.work_ends()
        }

        fn deliver(
            &mut self,
            worktree: Checkout,
            base: &str,
            opening: Opening,
            _selection: &Selection,
        ) -> Result<Reached, FailedRun> {
            assert_eq!(opening.session, OpeningSession::Implementation);
            self.calls
                .push(Call::Deliver(worktree, base.to_string(), opening.prompt));
            self.work_ends()
        }

        fn step(&mut self, line: String) {
            self.calls.push(Call::Step(line));
        }
    }

    const PR_URL: &str = "https://github.com/acme/widgets/pull/1";

    /// The branch checked out in the Launch directory.
    const CHECKED_OUT: &str = "main";

    fn seven() -> IssueUrl {
        IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap()
    }

    fn ticket(number: u64, is_open: bool) -> Ticket {
        Ticket {
            issue: IssueUrl::parse(&format!("https://github.com/acme/widgets/issues/{number}"))
                .unwrap(),
            title: None,
            is_open,
            labels: Labels::default(),
            has_sub_issues: false,
            blockers: Vec::new(),
            open_blockers: Vec::new(),
        }
    }

    fn fresh() -> Selection {
        Selection::Fresh {
            branch: "issue-7".to_string(),
        }
    }

    /// A Continuation of `issue-7`, with its open PR into `pr_base` if any.
    fn continued(pr_base: Option<&str>) -> Selection {
        Selection::Continuation {
            branch: "issue-7".to_string(),
            pr: pr_base.map(|base| PullRequest {
                number: 1,
                url: PR_URL.to_string(),
                state: PrState::Open,
                head: "issue-7".to_string(),
                base: base.to_string(),
                is_draft: false,
                body: None,
            }),
            first_bodies: Default::default(),
        }
    }

    /// What a Run started by its command is asked, by default.
    fn asks() -> Asks {
        Asks {
            trust_authors: vec![],
            merge_label_from: Vec::new(),
            delivery_limits: crate::delivery::Limits::default(),
            sign_off_hold: None,
            self_merge_check: None,
            self_merge_check_override: None,
            security_review_harness: None,
            security_review_default: None,
            security_fix: false,
            security_close: false,
            security_review: false,
            goal: Goal::ReadyForReview,
            notification: NotificationAsk::Skip,
            tickets_at_once: NonZeroUsize::new(1).unwrap(),
            parallel_asked: false,
            base_fix: BaseFixAsk::Forbid,
            launch_pull: false,
            harness: Choice::default(),
            harness_flags: Default::default(),
            has_issue_routes: false,
            ticket_fallback: None,
        }
    }

    /// Start the Run on issue #7, asked `asks` and started by `started_by`,
    /// against `outside`, with `main` checked out.
    fn start_by(
        outside: &mut Scripted,
        asks: &Asks,
        started_by: StartedBy,
    ) -> Result<Reached, FailedRun> {
        let tickets = if started_by.child().is_some() {
            Vec::new()
        } else {
            outside.calls.push(Call::Tickets);
            outside
                .script
                .tickets
                .iter()
                .enumerate()
                .map(|(at, &is_open)| ticket(10 + at as u64, is_open))
                .collect()
        };
        start(
            outside,
            &seven(),
            asks,
            started_by,
            Some(CHECKED_OUT),
            tickets,
        )
    }

    /// The calls of a Run its command started on `script`, and how it ended.
    fn run_on(script: Script) -> (Vec<Call>, Result<Reached, FailedRun>) {
        run_asked(script, &asks())
    }

    /// [`run_on`], asked `asks`.
    fn run_asked(script: Script, asks: &Asks) -> (Vec<Call>, Result<Reached, FailedRun>) {
        let mut outside = Scripted::new(script);
        let ended = start_by(
            &mut outside,
            asks,
            StartedBy::Command {
                authors: &[],
                security_fix_harness: None,
            },
        );
        (outside.calls, ended)
    }

    /// The cause a Run failed with.
    fn cause(ended: Result<Reached, FailedRun>) -> String {
        match ended {
            Ok(_) => panic!("the Run reached its goal"),
            Err(failed) => format!("{:#}", failed.error),
        }
    }

    fn base_branch(named: Option<&str>) -> Call {
        Call::PrepareBaseBranch {
            named: named.map(String::from),
            pull: false,
        }
    }

    fn worktree(checkout: Checkout, base: &str) -> Call {
        Call::Worktree(checkout, "issue-7".to_string(), base.to_string())
    }

    /// The Delivery of a fresh `issue-7` into `base`, with the fresh prompt.
    fn deliver_fresh(base: &str) -> Call {
        Call::Deliver(
            Checkout::Fresh,
            base.to_string(),
            prompt::fresh(&seven(), base, "issue-7", prompt::TicketScope::Standard),
        )
    }

    /// Assert that `calls` made `in_turn`, one straight after another.
    fn assert_in_turn(calls: &[Call], in_turn: &[Call]) {
        assert!(
            calls.windows(in_turn.len()).any(|window| window == in_turn),
            "{in_turn:?} not in turn in {calls:?}"
        );
    }

    fn made_claim_or_worktree(calls: &[Call]) -> bool {
        calls
            .iter()
            .any(|call| matches!(call, Call::MakeClaim | Call::Worktree(..)))
    }

    // What started the Run.

    #[test]
    fn a_child_run_reads_no_tickets_and_makes_no_claim() {
        let kind = Kind::Ticket {
            spec_branch: "issue-3".to_string(),
            spec_pr: None,
        };
        let mut outside = Scripted::new(Script::default());

        let ended = start_by(
            &mut outside,
            &asks(),
            StartedBy::Child {
                kind: &kind,
                named_author: None,
            },
        );

        assert!(ended.is_ok());
        assert_eq!(
            outside.calls,
            [
                Call::Started { spec_run: false },
                Call::Select,
                base_branch(Some("issue-3")),
                Call::Interrupted,
                worktree(Checkout::Fresh, "issue-3"),
                Call::Deliver(
                    Checkout::Fresh,
                    "issue-3".to_string(),
                    prompt::fresh(
                        &seven(),
                        "issue-3",
                        "issue-7",
                        prompt::TicketScope::SpecTicket,
                    ),
                ),
            ]
        );
    }

    #[test]
    fn a_base_fix_child_run_keeps_the_standard_fresh_prompt() {
        let kind = Kind::BaseFix {
            base: "main".to_string(),
            spec_pr: None,
        };
        let mut outside = Scripted::new(Script::default());

        let ended = start_by(
            &mut outside,
            &asks(),
            StartedBy::Child {
                kind: &kind,
                named_author: None,
            },
        );

        assert!(ended.is_ok());
        assert_eq!(
            outside.calls,
            [
                Call::Started { spec_run: false },
                Call::Select,
                base_branch(Some("main")),
                Call::Interrupted,
                worktree(Checkout::Fresh, "main"),
                deliver_fresh("main"),
            ]
        );
    }

    #[test]
    fn a_run_its_command_started_makes_the_claim_before_the_worktree_and_ends_it() {
        let (calls, ended) = run_on(Script::default());

        assert_eq!(
            ended
                .ok()
                .map(|reached| reached.resolution.url().to_string()),
            Some(PR_URL.to_string())
        );
        assert_eq!(
            calls,
            [
                Call::Tickets,
                Call::Started { spec_run: false },
                Call::Select,
                base_branch(None),
                Call::Interrupted,
                Call::MakeClaim,
                worktree(Checkout::Fresh, "main"),
                deliver_fresh("main"),
                Call::EndClaim(claim::Ending::Reached(Goal::ReadyForReview)),
            ]
        );
    }

    #[test]
    fn a_dispatched_run_makes_the_claim_and_ends_it() {
        let mut outside = Scripted::new(Script::default());

        let ended = start_by(
            &mut outside,
            &asks(),
            StartedBy::Dispatch {
                base: "develop",
                authors: &[],
            },
        );

        assert!(ended.is_ok());
        assert_eq!(
            outside.calls,
            [
                Call::Tickets,
                Call::Started { spec_run: false },
                Call::Select,
                base_branch(Some("develop")),
                Call::Interrupted,
                Call::MakeClaim,
                worktree(Checkout::Fresh, "develop"),
                deliver_fresh("develop"),
                Call::EndClaim(claim::Ending::Reached(Goal::ReadyForReview)),
            ]
        );
    }

    // The work recorded as started, and the refusals.

    #[test]
    fn parallel_on_an_issue_with_no_sub_issues_is_recorded_as_a_run_and_fails_before_selection() {
        let asks = Asks {
            parallel_asked: true,
            ..asks()
        };

        let (calls, ended) = run_asked(Script::default(), &asks);

        assert_eq!(
            cause(ended),
            "parallel is only for a Spec, and #7 has no sub-issues"
        );
        assert_eq!(calls, [Call::Tickets, Call::Started { spec_run: false }]);
    }

    #[test]
    fn a_fresh_spec_with_every_ticket_closed_is_recorded_as_a_spec_run_and_fails_before_its_base() {
        let (calls, ended) = run_on(Script {
            tickets: vec![false, false],
            ..Script::default()
        });

        assert_eq!(
            cause(ended),
            "every Ticket is closed and there is no Spec branch; nothing to do"
        );
        assert_eq!(
            calls,
            [
                Call::Tickets,
                Call::Started { spec_run: true },
                Call::Select
            ]
        );
    }

    #[test]
    fn neither_refusal_makes_a_claim_or_a_worktree() {
        let parallel = Asks {
            parallel_asked: true,
            ..asks()
        };
        let all_closed = Script {
            tickets: vec![false],
            ..Script::default()
        };

        for (calls, ended) in [run_asked(Script::default(), &parallel), run_on(all_closed)] {
            assert!(ended.is_err());
            assert!(!made_claim_or_worktree(&calls), "{calls:?}");
        }
    }

    #[test]
    fn a_continuation_of_a_spec_with_every_ticket_closed_goes_on_to_the_spec_run() {
        let (calls, ended) = run_on(Script {
            tickets: vec![false, false],
            selection: Some(continued(None)),
            ..Script::default()
        });

        assert!(ended.is_ok());
        assert!(calls.contains(&Call::SpecRun(
            Checkout::Continuation,
            2,
            "main".to_string(),
            1
        )));
    }

    #[test]
    fn an_issue_with_no_sub_issues_is_never_refused_as_all_closed() {
        let (calls, ended) = run_on(Script::default());

        assert!(ended.is_ok());
        assert!(calls.contains(&deliver_fresh("main")));
    }

    // The Base branch.

    #[test]
    fn a_continuations_open_pr_names_the_base_branch_over_the_one_given() {
        let mut outside = Scripted::new(Script {
            selection: Some(continued(Some("release"))),
            ..Script::default()
        });

        let ended = start_by(
            &mut outside,
            &asks(),
            StartedBy::Dispatch {
                base: "develop",
                authors: &[],
            },
        );

        assert!(ended.is_ok());
        let line = format!(
            "continuing issue-7 and its PR {PR_URL}, so the Base branch is release, \
             not the given develop"
        );
        assert_in_turn(
            &outside.calls,
            &[Call::Select, Call::Step(line), base_branch(Some("release"))],
        );
    }

    #[test]
    fn a_continuations_open_pr_names_the_base_branch_over_the_one_checked_out() {
        let (calls, _) = run_on(Script {
            selection: Some(continued(Some("release"))),
            ..Script::default()
        });

        let line = format!(
            "continuing issue-7 and its PR {PR_URL}, so the Base branch is release, \
             not the checked-out main"
        );
        assert_in_turn(
            &calls,
            &[Call::Select, Call::Step(line), base_branch(Some("release"))],
        );
    }

    #[test]
    fn an_open_pr_into_the_branch_checked_out_says_nothing_of_it() {
        let (calls, _) = run_on(Script {
            selection: Some(continued(Some("main"))),
            ..Script::default()
        });

        assert_in_turn(&calls, &[Call::Select, base_branch(Some("main"))]);
    }

    #[test]
    fn without_an_open_pr_the_branch_given_names_the_base_branch() {
        let mut outside = Scripted::new(Script {
            selection: Some(continued(None)),
            ..Script::default()
        });

        let ended = start_by(
            &mut outside,
            &asks(),
            StartedBy::Dispatch {
                base: "develop",
                authors: &[],
            },
        );

        assert!(ended.is_ok());
        assert_in_turn(
            &outside.calls,
            &[Call::Select, base_branch(Some("develop"))],
        );
    }

    #[test]
    fn with_nothing_given_no_branch_is_named_and_the_checked_out_branch_settles_it() {
        let (calls, _) = run_on(Script::default());

        assert_in_turn(&calls, &[Call::Select, base_branch(None)]);
        assert!(calls.contains(&worktree(Checkout::Fresh, CHECKED_OUT)));
    }

    #[test]
    fn a_base_branch_that_cannot_be_settled_fails_before_the_claim() {
        let (calls, ended) = run_on(Script {
            base_fails: true,
            ..Script::default()
        });

        assert_eq!(
            cause(ended),
            "base branch gone does not exist on origin or locally; \
             create or obtain that branch first, or select a valid Base branch"
        );
        assert_eq!(calls.last(), Some(&base_branch(None)));
    }

    // The pull.

    #[test]
    fn the_pull_asked_for_pulls_the_settled_base_branch_before_the_claim() {
        let asks = Asks {
            launch_pull: true,
            ..asks()
        };
        let mut outside = Scripted::new(Script::default());

        let ended = start_by(
            &mut outside,
            &asks,
            StartedBy::Dispatch {
                base: "develop",
                authors: &[],
            },
        );

        assert!(ended.is_ok());
        assert_in_turn(
            &outside.calls,
            &[
                Call::PrepareBaseBranch {
                    named: Some("develop".to_string()),
                    pull: true,
                },
                Call::Interrupted,
                Call::MakeClaim,
            ],
        );
    }

    #[test]
    fn a_continuing_spec_prepares_its_open_prs_base_with_pull_before_the_claim() {
        let asks = Asks {
            launch_pull: true,
            ..asks()
        };
        let mut outside = Scripted::new(Script {
            tickets: vec![true],
            selection: Some(continued(Some("release"))),
            ..Script::default()
        });

        let ended = start_by(
            &mut outside,
            &asks,
            StartedBy::Dispatch {
                base: "develop",
                authors: &[],
            },
        );

        assert!(ended.is_ok());
        assert_in_turn(
            &outside.calls,
            &[
                Call::PrepareBaseBranch {
                    named: Some("release".to_string()),
                    pull: true,
                },
                Call::Interrupted,
                Call::MakeClaim,
                worktree(Checkout::Continuation, "release"),
                Call::SpecRun(Checkout::Continuation, 1, "release".to_string(), 1),
            ],
        );
    }

    #[test]
    fn without_the_pull_nothing_is_pulled() {
        let (calls, _) = run_on(Script::default());

        assert!(calls.contains(&base_branch(None)));
    }

    // The interrupt.

    #[test]
    fn an_interrupt_before_the_claim_fails_the_run_as_interrupted() {
        let (calls, ended) = run_on(Script {
            interrupted: true,
            ..Script::default()
        });

        let failed = ended.err().expect("the Run reached its goal");
        assert!(failed.interrupted);
        assert_eq!(failed.error.to_string(), "interrupted");
        assert_eq!(calls.last(), Some(&Call::Interrupted));
        assert!(!made_claim_or_worktree(&calls), "{calls:?}");
    }

    // The Claim.

    #[test]
    fn a_claim_that_cannot_be_made_fails_the_run_before_the_worktree() {
        let (calls, ended) = run_on(Script {
            claim_fails: true,
            ..Script::default()
        });

        assert_eq!(cause(ended), "could not make the Claim on #7");
        assert_eq!(calls.last(), Some(&Call::MakeClaim));
    }

    #[test]
    fn the_claim_is_ended_with_the_goal_the_run_reached() {
        let mut outside = Scripted::new(Script::default());
        outside.goal = Goal::Merged;

        let ended = start_by(
            &mut outside,
            &asks(),
            StartedBy::Command {
                authors: &[],
                security_fix_harness: None,
            },
        );

        assert!(ended.is_ok());
        assert_eq!(
            outside.calls.last(),
            Some(&Call::EndClaim(claim::Ending::Reached(Goal::Merged)))
        );
    }

    #[test]
    fn the_claim_is_ended_as_failed_when_the_worktree_cannot_be_created() {
        let (calls, ended) = run_on(Script {
            worktree_fails: true,
            ..Script::default()
        });

        assert_eq!(cause(ended), "could not create the worktree");
        assert_eq!(
            calls[calls.len() - 2..],
            [
                worktree(Checkout::Fresh, "main"),
                Call::EndClaim(claim::Ending::Failed)
            ]
        );
    }

    #[test]
    fn the_claim_is_ended_as_failed_when_the_delivery_fails() {
        let (calls, ended) = run_on(Script {
            work_fails: true,
            ..Script::default()
        });

        assert!(ended.is_err());
        assert_eq!(
            calls[calls.len() - 2..],
            [deliver_fresh("main"), Call::EndClaim(claim::Ending::Failed)]
        );
    }

    #[test]
    fn the_claim_is_ended_as_held_when_a_hold_left_the_pull_request_ready() {
        let (calls, ended) = run_on(Script {
            work_held: true,
            ..Script::default()
        });

        assert!(ended.is_err());
        assert_eq!(
            calls[calls.len() - 2..],
            [deliver_fresh("main"), Call::EndClaim(claim::Ending::Held)]
        );
    }

    #[test]
    fn the_claim_is_ended_as_failed_when_the_spec_run_fails() {
        let (calls, ended) = run_on(Script {
            tickets: vec![true],
            work_fails: true,
            ..Script::default()
        });

        assert!(ended.is_err());
        assert_eq!(
            calls[calls.len() - 2..],
            [
                Call::SpecRun(Checkout::Fresh, 1, "main".to_string(), 1),
                Call::EndClaim(claim::Ending::Failed),
            ]
        );
    }

    // The hand-off.

    #[test]
    fn a_fresh_selection_creates_a_fresh_worktree_and_opens_with_the_fresh_prompt() {
        let (calls, _) = run_on(Script::default());

        assert_in_turn(
            &calls,
            &[worktree(Checkout::Fresh, "main"), deliver_fresh("main")],
        );
    }

    #[test]
    fn a_continuation_continues_the_worktree_and_opens_with_the_continuation_prompt() {
        for pr_base in [None, Some("main")] {
            let (calls, _) = run_on(Script {
                selection: Some(continued(pr_base)),
                ..Script::default()
            });

            let pr_url = pr_base.map(|_| PR_URL);
            let prompt = prompt::continuation(
                &seven(),
                "main",
                "issue-7",
                pr_url,
                prompt::TicketScope::Standard,
            );
            assert_in_turn(
                &calls,
                &[
                    worktree(Checkout::Continuation, "main"),
                    Call::Deliver(Checkout::Continuation, "main".to_string(), prompt),
                ],
            );
        }
    }

    #[test]
    fn tickets_hand_the_worktree_to_the_spec_run_with_the_number_to_run_at_once() {
        let asks = Asks {
            tickets_at_once: NonZeroUsize::new(3).unwrap(),
            ..asks()
        };

        let (calls, ended) = run_asked(
            Script {
                tickets: vec![true, false],
                ..Script::default()
            },
            &asks,
        );

        assert!(ended.is_ok());
        assert!(calls.contains(&Call::Started { spec_run: true }));
        assert_in_turn(
            &calls,
            &[
                worktree(Checkout::Fresh, "main"),
                Call::SpecRun(Checkout::Fresh, 2, "main".to_string(), 3),
            ],
        );
    }
}
