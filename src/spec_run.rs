//! A Spec run: each of a Spec's Tickets, in dependency order and several at
//! once, taken by a Ticket's Run, a Merge run into the Spec branch in a child `thirdshift`
//! (ADR-0006), then the Spec review, optional Security review and the Spec PR from the Spec branch into
//! the Base branch, kept mergeable and green like a Run's PR, and Self-merged
//! when the Spec run was asked to merge.
//!
//! Its lifecycle reaches the child Runs, GitHub, the Spec PR, the Delivery,
//! the interrupt and the progress lines only through [`Outside`]:
//! [`ChildRunsAndGitHub`] does that for real; `Scripted`, in tests, from a
//! script, recording each call.

mod ticket_board;

use std::num::NonZeroUsize;
use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::base_fix::BaseFixAsk;
use crate::child_run::{ChildAsks, Ended, Kind, Runs};
use crate::config::UserConfig;
use crate::delivery::{Delivery, Opening};
use crate::failed_run::{FailedRun, interrupted_or};
use crate::github::{GitHub, Ticket};
use crate::interrupt;
use crate::issue::IssueUrl;
use crate::labels::Label;
use crate::processes::builtin::Step;
use crate::progress;
use crate::pull_request::{PullRequest, SpecPrChanged};
use crate::recovery::{Preservation, Recovery, Stage, TicketProgress};
use crate::run::Reached;
use crate::trust;
use crate::worktree::Worktree;

use ticket_board::TicketBoard;

mod route;
pub(crate) use route::check_spec_route;

/// Whether an issue has Tickets, as a Spec has, and every one is closed:
/// `open` says of each of its sub-issues whether it is open.
pub fn all_closed(open: impl IntoIterator<Item = bool>) -> bool {
    let mut open = open.into_iter().peekable();
    open.peek().is_some() && open.all(|is_open| !is_open)
}

/// Why a Ticket can't start in a Spec run on `spec`, as if no Ticket were
/// running yet: the first of these that applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unstartable {
    /// It is closed.
    Closed,
    /// It is in another repository than the Spec's.
    OutsideRepo,
    /// It has this label, which makes an Unready Ticket.
    Unready(Label),
    /// It has sub-issues of its own.
    HasSubIssues,
    /// It has an open blocker, its `open_blockers`.
    Blocked,
}

/// Why `ticket` can't start in a Spec run on `spec`, or none if it is a
/// startable Ticket. The one rule both a Spec run's choice of its next
/// Ticket and a Pickup run's search for a Ready issue use.
pub fn unstartable(spec: &IssueUrl, ticket: &Ticket) -> Option<Unstartable> {
    if !ticket.is_open {
        Some(Unstartable::Closed)
    } else if !spec.in_same_repo(&ticket.issue) {
        Some(Unstartable::OutsideRepo)
    } else if let Some(label) = ticket.labels.unready() {
        Some(Unstartable::Unready(label))
    } else if ticket.has_sub_issues {
        Some(Unstartable::HasSubIssues)
    } else if !ticket.open_blockers.is_empty() {
        Some(Unstartable::Blocked)
    } else {
        None
    }
}

/// Take the Spec, `delivery`'s issue, whose Tickets were last read as
/// `tickets`, from its Spec branch, checked out in `worktree`, to a Spec PR
/// into `delivery`'s Base branch that reaches its goal, as the Built-in Process
/// specifies, once the Spec PR, if it is open, is turned back into a draft. The
/// worktree is cleaned up when this returns, or kept by the Failed run path
/// if its work did not reach origin. If `delivery`'s Base fix may start one,
/// so may each Ticket's Run, into the Spec branch.
pub fn run(
    tickets: Vec<Ticket>,
    worktree: Worktree,
    selection: &crate::branch::Selection,
    delivery: Delivery,
    parallel: NonZeroUsize,
    skip_authors: &crate::skip_authors::SkipAuthors,
    authors: &[String],
) -> Result<Reached, FailedRun> {
    let sequence = crate::processes::spec::sequence()?;
    let (spec, base) = (delivery.issue.issue(), delivery.base);
    let mut spec_pr = PullRequest::for_selection(spec, selection, base, GitHub::new());
    spec_pr.resume_spec()?;
    let config = UserConfig::load()?;
    let mut held = Some(worktree);
    let mut outside = ChildRunsAndGitHub::new(
        &mut held,
        delivery,
        &mut spec_pr,
        &sequence.process,
        skip_authors,
        authors,
        &config,
    );
    crate::processes::spec::run_through(
        &mut outside,
        spec,
        base,
        selection.branch(),
        tickets,
        parallel,
        sequence.delivery,
    )
}

/// The catalogue Step: gather Tickets and finish their accounting, retaining
/// the Spec checkout and draft PR for later Steps. It shares the Built-in
/// Spec run's scheduler, trust gates and failure accounting.
pub(crate) fn land(
    spec: &IssueUrl,
    worktree: &mut Option<Worktree>,
    spec_pr: &mut PullRequest,
    child_asks: &ChildAsks,
    parallel: NonZeroUsize,
    process: &str,
    config: &UserConfig,
) -> Result<AccountedTickets, FailedRun> {
    let tickets = GitHub::new().tickets(spec)?;
    spec_pr.resume_spec()?;
    let mut outside = ChildRunsAndGitHub {
        skip_authors: &Default::default(),
        authors: &[],
        spec,
        children: Runs::default(),
        active: std::collections::BTreeMap::new(),
        worktree,
        delivery: None,
        base_fix: BaseFixAsk::Forbid,
        child_asks,
        config,
        spec_pr,
        process,
    };
    let accounted = account_tickets(&mut outside, spec, tickets, parallel)?;
    outside.worktree().fast_forward_to_origin()?;
    Ok(accounted)
}

pub(crate) struct AccountedTickets {
    pub checklist: String,
    pub pr_url: String,
    pub(crate) lines: Vec<String>,
    progress: TicketProgress,
    local_work: Vec<String>,
}

impl AccountedTickets {
    /// Carry the Ticket loop's evidence into a later catalogue Step's failure.
    pub(crate) fn record_failure(&self, failed: &mut FailedRun) {
        let recovery = failed.recovery.get_or_insert_with(|| {
            Box::new(Recovery::new(Stage::SpecReview, Preservation::Remote))
        });
        recovery.add_tickets(self.progress, true);
        recovery.add_child_work(self.local_work.clone());
        failed.ticket_lines = self.lines.clone();
    }
}

pub(crate) fn account_tickets(
    outside: &mut impl Outside,
    spec: &IssueUrl,
    tickets: Vec<Ticket>,
    parallel: NonZeroUsize,
) -> Result<AccountedTickets, FailedRun> {
    let Landing {
        lines: ticket_lines,
        failed_log,
        progress,
        pushed,
        landed,
        local_work,
    } = land_tickets(outside, spec, tickets, parallel);
    // Every Ticket landed only once the Spec PR is told so.
    let landed = landed.and_then(|checklist| {
        let spec_pr_url = outside.landed(&checklist)?;
        Ok((checklist, spec_pr_url))
    });
    let spec_pr_changed = landed
        .as_ref()
        .is_err_and(|error| error.is::<SpecPrChanged>());
    match landed {
        Ok((checklist, pr_url)) => Ok(AccountedTickets {
            checklist,
            pr_url,
            lines: ticket_lines,
            progress,
            local_work,
        }),
        Err(error) => {
            let interrupted = outside.interrupted();
            let mut recovery = Recovery::new(
                if pushed { Stage::Tickets } else { Stage::Push },
                if pushed {
                    Preservation::Remote
                } else {
                    Preservation::None
                },
            );
            recovery.add_tickets(progress, false);
            recovery.add_child_work(local_work);
            if spec_pr_changed {
                recovery.add_spec_pr_changed();
            }
            Err(FailedRun {
                error: interrupted_or(error, interrupted),
                pr_url: outside.spec_pr_url(),
                release_url: None,
                log: failed_log,
                interrupted,
                ticket_lines,
                recovery: Some(Box::new(recovery)),
            })
        }
    }
}

/// What the Spec run does or reads outside itself: the push of the Spec
/// branch, the Tickets' child Runs, the graph read again, the Spec PR, the
/// Delivery, the interrupt and its progress lines.
pub(crate) trait Outside {
    /// Record the board independently of the children's owned records.
    fn record_tickets(&mut self, _board: &TicketBoard) {}
    /// Push the Spec branch to origin.
    fn push(&mut self) -> Result<()>;
    /// Start `ticket`'s Run, a Merge run into the Spec branch.
    fn start_ticket(&mut self, ticket: &IssueUrl) -> Result<()>;
    /// Wait for the next running Ticket's Run to end: its Issue URL and how it
    /// ended.
    fn next_ending(&mut self) -> (IssueUrl, Result<Ended>);
    /// The Spec's Tickets, read again.
    fn tickets(&mut self) -> Result<Vec<Ticket>>;
    /// Show `checklist` as the Spec PR's Tickets checklist, if it is open.
    /// Fails only on a Spec PR changed under the Spec run.
    fn show(&mut self, checklist: &str) -> Result<()>;
    /// Fail if the Spec PR, once captured, changed under the Spec run.
    fn ensure_spec_pr_unchanged(&mut self) -> Result<()>;
    /// A Ticket landed: open the Spec PR as a draft with `checklist`, or
    /// show it. Returns the Spec PR's URL.
    fn landed(&mut self, checklist: &str) -> Result<String>;
    /// The Spec PR's URL, if it is open.
    fn spec_pr_url(&mut self) -> Option<String>;
    /// Take the Spec PR to its goal, restoring `checklist` before readiness.
    /// Called at most once, after the Ticket loop.
    fn deliver(
        &mut self,
        opening: Opening,
        checklist: &str,
        steps: Vec<Step>,
    ) -> Result<Reached, FailedRun>;
    /// Whether the Spec run was interrupted.
    fn interrupted(&mut self) -> bool;
    /// Write the progress line `line`.
    fn step(&mut self, line: String);
    /// Why `ticket` fails the trust rule or this Pass's author exclusions.
    fn ticket_refusal(&mut self, ticket: &IssueUrl) -> Result<Option<String>>;
}

/// The outside world of a Spec run on `delivery`'s Spec, from its Spec
/// branch checked out in `worktree`: child `thirdshift` Runs, each of which
/// may start a Base fix if `base_fix` allows one, and is handed
/// `child_asks`, owned together in `children`, GitHub, the Spec PR
/// `spec_pr`, and `delivery`, which takes the
/// worktree when it starts.
struct ChildRunsAndGitHub<'a> {
    skip_authors: &'a crate::skip_authors::SkipAuthors,
    authors: &'a [String],
    spec: &'a IssueUrl,
    /// Fields drop in declaration order: stop and drain child salvage before
    /// Worktree cleanup, including when the Spec run owner unwinds.
    children: Runs,
    /// Full identities of local Tickets keyed by the child supervisor's number.
    active: std::collections::BTreeMap<u64, IssueUrl>,
    /// Held until the Delivery starts, which takes it.
    worktree: &'a mut Option<Worktree>,
    /// Held until it starts.
    delivery: Option<Delivery<'a>>,
    base_fix: BaseFixAsk,
    child_asks: &'a ChildAsks,
    config: &'a UserConfig,
    spec_pr: &'a mut PullRequest,
    process: &'a str,
}

impl<'a> ChildRunsAndGitHub<'a> {
    /// The outside world of a Spec run, as the struct says, with no Ticket's
    /// Run started yet.
    fn new(
        worktree: &'a mut Option<Worktree>,
        delivery: Delivery<'a>,
        spec_pr: &'a mut PullRequest,
        process: &'a str,
        skip_authors: &'a crate::skip_authors::SkipAuthors,
        authors: &'a [String],
        config: &'a UserConfig,
    ) -> Self {
        Self {
            skip_authors,
            authors,
            spec: delivery.issue.issue(),
            children: Runs::default(),
            active: std::collections::BTreeMap::new(),
            worktree,
            base_fix: delivery.base_fix.ask_of_tickets(),
            child_asks: delivery.child_asks,
            config,
            delivery: Some(delivery),
            spec_pr,
            process,
        }
    }

    /// The worktree, before the Delivery takes it.
    fn worktree(&self) -> &Worktree {
        self.worktree
            .as_ref()
            .expect("the Ticket loop runs before the Delivery")
    }

    fn ticket_author<'ticket>(
        &self,
        ticket: &'ticket IssueUrl,
    ) -> Result<Result<trust::IssueAuthor<'ticket>, String>>
    where
        'a: 'ticket,
    {
        let github = GitHub::new();
        let Some(author) = trust::IssueAuthor::authorize(&github, ticket, self.authors)? else {
            return Ok(Err(trust::UntrustedIssue::Author.to_string()));
        };
        if let Some(reason) = author.ticket_trust(&github, self.spec)? {
            return Ok(Err(reason.to_string()));
        }
        if let Some(reason) = self.skip_authors.reason(&github, ticket)? {
            return Ok(Err(reason));
        }
        Ok(Ok(author))
    }
}

impl Outside for ChildRunsAndGitHub<'_> {
    fn record_tickets(&mut self, board: &TicketBoard) {
        crate::logs::tickets(board.records());
    }
    fn push(&mut self) -> Result<()> {
        match &self.delivery {
            Some(delivery) => self
                .worktree()
                .push_if_actionable(&mut || delivery.check_issue()),
            None => self.worktree().push(),
        }
    }

    fn start_ticket(&mut self, ticket: &IssueUrl) -> Result<()> {
        if !self.spec.in_same_repo(ticket) {
            bail!("a Ticket outside the Spec's repository cannot start");
        }
        let kind = Kind::Ticket {
            spec_branch: self.worktree().branch().to_string(),
            spec_pr: self.spec_pr.captured_spec_pr(),
        };
        if let Some(delivery) = &self.delivery {
            delivery.check_issue()?;
        }
        let author = self
            .ticket_author(ticket)?
            .map_err(|check| anyhow::anyhow!("Ticket #{}: {check}", ticket.number))?;
        let mut asks = self.child_asks.clone();
        asks.harness = if self.delivery.is_some() {
            route::ticket(ticket, self.config, self.child_asks)?
        } else {
            route::inherited(ticket, self.config, self.child_asks)?
        };
        if asks.harness.chosen_by == crate::harness::ChosenBy::Ticket {
            asks.ticket_fallback = Some(self.child_asks.harness.clone());
            if asks.security_review && asks.security_review_harness.is_none() {
                asks.security_review_harness =
                    crate::asks::security_review_choice(self.config, &asks.harness);
            }
        }
        self.children.start(
            ticket,
            kind,
            self.base_fix.clone(),
            &asks,
            self.process,
            author.named(),
        )?;
        if let Some(login) = author.named() {
            crate::logs::named_issue_author(ticket, login);
        }
        self.active.insert(ticket.number, ticket.clone());
        Ok(())
    }

    fn next_ending(&mut self) -> (IssueUrl, Result<Ended>) {
        let (number, ending) = self
            .children
            .next_ending()
            .expect("the Ticket board has an outstanding Run");
        if let Ok(ended) = &ending {
            progress::step(match ended {
                Ended::NotReproduced { comment_url } => {
                    format!("#{number} bug not reproduced: {comment_url}")
                }
                Ended::ArchitectureReview { reason } => {
                    format!("#{number} Architecture review ended: {reason}")
                }
                Ended::Held { pr_url, hold } => {
                    format!("#{number} did not land: {hold} on {pr_url}")
                }
                Ended::Reached { .. } => format!("#{number} landed"),
                Ended::Interrupted { .. } => format!("#{number} interrupted"),
                Ended::Paused { .. } => format!("#{number} paused"),
                Ended::Failed { .. } => format!("#{number} failed"),
            });
        }
        let ticket = self
            .active
            .remove(&number)
            .expect("an outstanding Ticket keeps its Issue URL");
        (ticket, ending)
    }

    fn tickets(&mut self) -> Result<Vec<Ticket>> {
        GitHub::new().completion().tickets(self.spec)
    }

    fn show(&mut self, checklist: &str) -> Result<()> {
        self.spec_pr.show_checklist(checklist)
    }

    fn ensure_spec_pr_unchanged(&mut self) -> Result<()> {
        self.spec_pr.ensure_spec_pr_unchanged()
    }

    fn landed(&mut self, checklist: &str) -> Result<String> {
        self.spec_pr.land_spec(checklist)
    }

    fn spec_pr_url(&mut self) -> Option<String> {
        self.spec_pr.info().map(|pr| pr.url)
    }

    fn deliver(
        &mut self,
        opening: Opening,
        checklist: &str,
        steps: Vec<Step>,
    ) -> Result<Reached, FailedRun> {
        let worktree = self.worktree.take().expect("the Delivery starts once");
        let delivery = self.delivery.take().expect("the Delivery starts once");
        delivery.spec_review(worktree, opening.prompt, self.spec_pr, checklist, steps)
    }

    fn interrupted(&mut self) -> bool {
        interrupt::requested()
    }

    fn step(&mut self, line: String) {
        progress::step(line);
    }

    fn ticket_refusal(&mut self, ticket: &IssueUrl) -> Result<Option<String>> {
        Ok(self.ticket_author(ticket)?.err())
    }
}

/// Push the Spec branch, then keep up to `parallel` of the Tickets, last
/// read as `tickets`, running, each time one ends starting ready ones,
/// lowest number first, until none is ready and none is running, showing
/// the Tickets checklist on the Spec PR as Tickets start and end, and
/// telling it when a Ticket lands, all through `outside`. Returns a line on
/// each Ticket that landed or is not done, none if the Spec branch could not
/// be pushed, and the last Tickets checklist if every Ticket is done: if
/// not, it fails, after putting those lines on stderr unless an interrupt or
/// another error ended it first.
struct Landing {
    lines: Vec<String>,
    /// The Session trace of the one failed Ticket's session the landing
    /// failed on, if just one failed.
    failed_log: Option<PathBuf>,
    progress: TicketProgress,
    pushed: bool,
    landed: Result<String>,
    local_work: Vec<String>,
}

fn land_tickets(
    outside: &mut impl Outside,
    spec: &IssueUrl,
    tickets: Vec<Ticket>,
    parallel: NonZeroUsize,
) -> Landing {
    let mut board = TicketBoard::new(spec, tickets, parallel);
    outside.record_tickets(&board);
    if let Err(error) = outside.push() {
        return Landing {
            lines: Vec::new(),
            failed_log: None,
            progress: board.progress(),
            pushed: false,
            landed: Err(error),
            local_work: Vec::new(),
        };
    }
    let landing = run_ready_tickets(outside, &mut board);
    let lines = board.lines();
    // Only a landing that ran to its end failed on its Tickets alone.
    let failed_log = landing
        .is_ok()
        .then(|| board.failed_log())
        .flatten()
        .map(PathBuf::from);
    let landed = landing.and_then(|()| {
        let not_done = board.not_done();
        if not_done.is_empty() {
            return Ok(board.checklist());
        }
        for line in &lines {
            outside.step(line.clone());
        }
        if let Some(number) = board.paused()
            && board.only_paused()
            && untrusted_ticket(outside, &board).is_none()
        {
            return Err(crate::session::limits::PlanUsagePaused::recorded(
                crate::plan_usage::latest_limit().unwrap_or_default(),
                Some(format!("Ticket #{number} paused")),
            ));
        }
        let untrusted = if board.only_waiting() {
            untrusted_ticket(outside, &board)
        } else {
            None
        };
        Err(TicketsNotDone {
            not_done,
            in_public: board.not_done_in_public(),
            only_waiting: board.only_waiting() && untrusted.is_none(),
            untrusted,
        }
        .into())
    });
    Landing {
        lines,
        failed_log,
        progress: board.progress(),
        local_work: board.local_work(),
        pushed: true,
        landed,
    }
}

/// Keep the Tickets on `board` running as it offers them, until it offers
/// none and none is running, telling it as each starts and ends and as the
/// graph is read again, and showing the Spec PR the Tickets checklist as
/// they start and end, and telling it when one lands, all through
/// `outside`. An interrupt, or an error other than a Ticket failing, stops
/// any more from starting, and fails this once those running have ended.
fn run_ready_tickets(outside: &mut impl Outside, board: &mut TicketBoard) -> Result<()> {
    let mut error = None;
    loop {
        let mut started = false;
        loop {
            if error.is_some() || outside.interrupted() {
                board.stop();
            }
            let Some(ticket) = board.next_to_start() else {
                break;
            };
            if let Err(changed) = outside.ensure_spec_pr_unchanged() {
                keep_cause(&mut error, changed);
                continue;
            }
            outside.step(format!("starting #{}", ticket.number));
            match outside.start_ticket(&ticket) {
                Ok(()) => {
                    board.started(&ticket);
                    outside.record_tickets(board);
                    started = true;
                }
                Err(start_error) => error = Some(start_error),
            }
        }
        if started && let Err(show_error) = outside.show(&board.checklist()) {
            keep_cause(&mut error, show_error);
        }
        if !board.any_running() {
            break;
        }
        let (ticket, result) = outside.next_ending();
        // Once there is an error, the rest are only waited for, but each
        // still has its line in the checklist, from the last graph read.
        let ending = result.unwrap_or_else(|finish_error| {
            let cause = format!("{finish_error:#}");
            error.get_or_insert(finish_error);
            Ended::Failed {
                cause,
                log: None,
                local_work: Vec::new(),
            }
        });
        let landed = matches!(ending, Ended::Reached { .. });
        if matches!(ending, Ended::Paused { .. }) {
            // No route has Plan usage: the Tickets running finish or
            // salvage, but none queued starts.
            outside.step(format!(
                "#{} paused: starting no more Tickets until Plan usage allows",
                ticket.number
            ));
            board.stop();
        }
        board.ended(&ticket, ending);
        match outside.tickets() {
            Ok(reread) => board.reread(reread),
            Err(reread_error) => {
                error.get_or_insert(reread_error);
            }
        }
        let list = board.checklist();
        outside.record_tickets(board);
        if landed {
            if let Err(open_error) = outside.landed(&list) {
                keep_cause(&mut error, open_error);
            }
        } else if let Err(show_error) = outside.show(&list) {
            keep_cause(&mut error, show_error);
        }
    }
    if let Some(error) = error {
        return Err(error);
    }
    if outside.interrupted() {
        bail!("interrupted");
    }
    Ok(())
}

/// Why the first open Ticket in the Spec's repository that fails the
/// Trusted-account check for Tickets, through `outside`, fails it, if one
/// does. Handing a waiting Spec back labels it `ready-for-agent` again, which
/// would excuse an untrusted edit of a Ticket made before then, so a Ticket
/// that fails the check, or cannot be checked, fails the Spec run instead.
fn untrusted_ticket(outside: &mut impl Outside, board: &TicketBoard) -> Option<String> {
    board
        .open_here()
        .find_map(|ticket| match outside.ticket_refusal(ticket) {
            Ok(None) => None,
            Ok(Some(check)) => {
                let reason = format!("Ticket #{}: {check}", ticket.number);
                outside.step(reason.clone());
                Some(reason)
            }
            Err(error) => {
                outside.step(format!(
                    "could not check Ticket #{} against the Trusted account rule: {error:#}",
                    ticket.number
                ));
                Some(format!(
                    "could not check Ticket #{} against the Trusted account rule",
                    ticket.number
                ))
            }
        })
}

/// A Spec run's Tickets not done, `not_done`, and whether the Spec run is
/// `only_waiting`, on a person or on other work, with none failed or
/// interrupted: its Claim then hands the Spec back instead of labelling it
/// `agent-failed`. If it would have been, but a Ticket failed the
/// Trusted-account check for Tickets, `untrusted` says why.
#[derive(Debug)]
pub(crate) struct TicketsNotDone {
    not_done: Vec<String>,
    /// `not_done` without a failed Ticket's cause, for GitHub.
    in_public: Vec<String>,
    pub(crate) only_waiting: bool,
    untrusted: Option<String>,
}

impl TicketsNotDone {
    /// A Spec run whose one Ticket not done waits on a person.
    #[cfg(test)]
    pub(crate) fn waiting() -> Self {
        Self {
            not_done: vec!["#2 waits on you".into()],
            in_public: vec!["#2 waits on you".into()],
            only_waiting: true,
            untrusted: None,
        }
    }

    /// The comment a waiting Spec run posts on its Spec: each Ticket not
    /// done and what it waits on.
    pub(crate) fn comment(&self) -> String {
        let mut text = format!(
            "{}\n\nthirdshift's Spec run on this Spec ended only waiting: no Ticket failed, \
             and each Ticket not done waits on a person or on other work.\n\n",
            crate::github::GENERATED
        );
        for ticket in &self.not_done {
            text += &format!("- {ticket}\n");
        }
        text += "\nWhile the Spec is labelled `ready-for-agent`, Pickup continues it once a \
                 Ticket can start.\n";
        text
    }

    /// As it is displayed, without a failed Ticket's cause: the Recovery
    /// comment's cause.
    pub(crate) fn in_public(&self) -> String {
        Self {
            not_done: self.in_public.clone(),
            in_public: Vec::new(),
            only_waiting: self.only_waiting,
            untrusted: self.untrusted.clone(),
        }
        .to_string()
    }
}

impl std::error::Error for TicketsNotDone {}

impl std::fmt::Display for TicketsNotDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tickets not done: {}", self.not_done.join(", "))?;
        if let Some(untrusted) = &self.untrusted {
            write!(f, "; not handed back, as {untrusted}")?;
        }
        Ok(())
    }
}

/// Keep the first error as the Ticket loop's cause, unless `new` says the
/// Spec PR changed under the Spec run: that decides the Recovery.
fn keep_cause(error: &mut Option<anyhow::Error>, new: anyhow::Error) {
    let changed = |error: &anyhow::Error| error.is::<SpecPrChanged>();
    if error
        .as_ref()
        .is_none_or(|kept| changed(&new) && !changed(kept))
    {
        *error = Some(new);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;

    use anyhow::anyhow;

    use super::*;
    use crate::delivery::OpeningSession;
    use crate::prompt;
    use crate::pull_request::SpecPrChange;
    use crate::run::Goal;

    /// The Spec PR's URL, once it is open.
    const SPEC_PR: &str = "https://github.com/acme/widgets/pull/2";

    /// The Delivery's Session trace.
    const DELIVERY_LOG: &str = "/logs/20-spec-review.jsonl";

    /// What the Spec run did outside itself, in the order it did it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Did {
        /// Pushed the Spec branch.
        Push,
        /// Started this Ticket's Run, or tried to.
        Start(u64),
        /// Received that this Ticket's Run ended.
        Ended(u64),
        /// Read the Spec's Tickets again.
        ReadTickets,
        /// Showed this checklist on the Spec PR.
        Show(String),
        /// Told the Spec PR a Ticket landed, with this checklist.
        Landed(String),
        /// Put this checklist back in the Spec PR's body.
        PutBack(String),
        /// Started the Delivery, opening with the session of this kind and
        /// prompt, caught up from origin first if `catch_up`.
        Deliver {
            kind: crate::session::Kind,
            prompt: String,
            catch_up: bool,
        },
        /// The Delivery marked the Spec PR ready.
        Ready,
        /// Wrote this progress line.
        Line(String),
    }

    /// A Ticket as GitHub has it: its open blockers follow from the graph.
    struct Node {
        issue: IssueUrl,
        is_open: bool,
        labels: Vec<&'static str>,
        blockers: Vec<IssueUrl>,
    }

    /// How a read of the Spec's Tickets goes.
    enum Read {
        /// It reads the graph as it stands.
        Graph,
        /// It reads the graph once this has changed it.
        Changes(fn(&mut Vec<Node>)),
        /// It fails with this error.
        Fails(&'static str),
    }

    /// What the outside world answers, call by call. The push, each start,
    /// each read and each Spec PR opening work, and the Run started first of
    /// those running reaches its goal, unless scripted otherwise.
    #[derive(Default)]
    struct Script {
        /// The Spec's Tickets.
        tickets: Vec<Node>,
        /// The issues outside the Spec that are open.
        open_outside: Vec<IssueUrl>,
        /// Whether the push of the Spec branch fails.
        push_fails: bool,
        /// The Tickets whose Runs cannot be started.
        start_fails: Vec<u64>,
        /// Which Run ends next, and how, in order.
        endings: VecDeque<(u64, Result<Ended>)>,
        /// How each read of the Spec's Tickets goes, in order.
        reads: VecDeque<Read>,
        /// Whether opening the Spec PR, once a Ticket lands, fails.
        landed_fails: bool,
        /// Whether the Spec PR is open before any Ticket lands.
        spec_pr_open: bool,
        /// The check of the Spec PR, counting from 1, from which on it is
        /// found closed under the Spec run.
        spec_pr_closed_at_check: Option<usize>,
        /// Whether putting the checklist back fails.
        put_back_fails: bool,
        /// Whether the Delivery's opening session fails, before the step
        /// before ready.
        review_fails: bool,
        /// Whether the Delivery fails once the Spec PR is ready.
        delivery_fails: bool,
        /// How many times the Spec run is found not interrupted before it is.
        interrupted_after: Option<usize>,
    }

    /// The outside world as `script` answers it, with what the Spec run did
    /// there recorded in `did`. A Ticket whose Run reached its goal is
    /// closed, as its Run's Self-merge closes it on GitHub, and the Spec PR
    /// is open once opening it works.
    struct Scripted {
        script: Script,
        did: Vec<Did>,
        started_urls: Vec<IssueUrl>,
        /// The Tickets whose Runs are running, in the order they started.
        running: Vec<u64>,
        /// How many times the Spec run was found not interrupted.
        not_interrupted: usize,
        /// Whether the Spec PR is open.
        spec_pr_open: bool,
        /// How many times the Spec PR was checked.
        spec_pr_checks: usize,
    }

    impl Scripted {
        fn new(script: Script) -> Self {
            Scripted {
                spec_pr_open: script.spec_pr_open,
                script,
                did: Vec::new(),
                started_urls: Vec::new(),
                running: Vec::new(),
                not_interrupted: 0,
                spec_pr_checks: 0,
            }
        }

        /// The Spec's Tickets as GitHub has them now.
        fn graph(&self) -> Vec<Ticket> {
            let is_open = |issue: &IssueUrl| match self
                .script
                .tickets
                .iter()
                .find(|node| node.issue.identity() == issue.identity())
            {
                Some(node) => node.is_open,
                None => self
                    .script
                    .open_outside
                    .iter()
                    .any(|open| open.identity() == issue.identity()),
            };
            self.script
                .tickets
                .iter()
                .map(|node| Ticket {
                    issue: node.issue.clone(),
                    title: None,
                    is_open: node.is_open,
                    labels: node.labels.iter().copied().collect(),
                    has_sub_issues: false,
                    blockers: node.blockers.clone(),
                    open_blockers: node
                        .blockers
                        .iter()
                        .filter(|blocker| is_open(blocker))
                        .cloned()
                        .map(Into::into)
                        .collect(),
                })
                .collect()
        }

        /// What the Spec run did that is one of `kinds`.
        fn did_only(&self, kinds: fn(&Did) -> bool) -> Vec<Did> {
            self.did.iter().filter(|did| kinds(did)).cloned().collect()
        }
    }

    impl Outside for Scripted {
        fn push(&mut self) -> Result<()> {
            self.did.push(Did::Push);
            if self.script.push_fails {
                bail!("git push origin issue-20 failed");
            }
            Ok(())
        }

        fn start_ticket(&mut self, ticket: &IssueUrl) -> Result<()> {
            let number = ticket.number;
            self.started_urls.push(ticket.clone());
            self.did.push(Did::Start(number));
            if self.script.start_fails.contains(&number) {
                bail!("could not start #{number}'s Run");
            }
            self.running.push(number);
            Ok(())
        }

        fn next_ending(&mut self) -> (IssueUrl, Result<Ended>) {
            let (number, ended) = self.script.endings.pop_front().unwrap_or_else(|| {
                let first = *self.running.first().expect("no Ticket's Run is running");
                (first, Ok(reached()))
            });
            let at = self
                .running
                .iter()
                .position(|running| *running == number)
                .unwrap_or_else(|| panic!("#{number} ends, but its Run is not running"));
            self.running.remove(at);
            self.did.push(Did::Ended(number));
            let issue = self
                .started_urls
                .iter()
                .find(|issue| issue.number == number)
                .unwrap()
                .clone();
            if let Ok(Ended::Reached { .. }) = ended {
                let node = self
                    .script
                    .tickets
                    .iter_mut()
                    .find(|node| node.issue.identity() == issue.identity());
                node.expect("a Ticket of the Spec").is_open = false;
            }
            (issue, ended)
        }

        fn tickets(&mut self) -> Result<Vec<Ticket>> {
            self.did.push(Did::ReadTickets);
            match self.script.reads.pop_front().unwrap_or(Read::Graph) {
                Read::Graph => {}
                Read::Changes(change) => change(&mut self.script.tickets),
                Read::Fails(error) => return Err(anyhow!(error)),
            }
            Ok(self.graph())
        }

        fn show(&mut self, checklist: &str) -> Result<()> {
            self.did.push(Did::Show(checklist.to_string()));
            self.ensure_spec_pr_unchanged()
        }

        fn ensure_spec_pr_unchanged(&mut self) -> Result<()> {
            self.spec_pr_checks += 1;
            if self
                .script
                .spec_pr_closed_at_check
                .is_some_and(|at| self.spec_pr_checks >= at)
            {
                return Err(SpecPrChanged {
                    url: SPEC_PR.to_string(),
                    change: SpecPrChange::NotOpen(crate::github::PrState::Closed),
                }
                .into());
            }
            Ok(())
        }

        fn landed(&mut self, checklist: &str) -> Result<String> {
            self.did.push(Did::Landed(checklist.to_string()));
            if self.script.landed_fails {
                bail!("could not open the Spec PR");
            }
            self.ensure_spec_pr_unchanged()?;
            self.spec_pr_open = true;
            Ok(SPEC_PR.to_string())
        }

        fn spec_pr_url(&mut self) -> Option<String> {
            self.spec_pr_open.then(|| SPEC_PR.to_string())
        }

        fn deliver(
            &mut self,
            opening: Opening,
            checklist: &str,
            _steps: Vec<Step>,
        ) -> Result<Reached, FailedRun> {
            self.did.push(Did::Deliver {
                kind: opening.session.kind(),
                catch_up: opening.session == OpeningSession::SpecReview,
                prompt: opening.prompt,
            });
            let delivered = if self.script.review_fails {
                Err(anyhow!("the spec-review session failed"))
            } else {
                self.did.push(Did::PutBack(checklist.to_string()));
                if self.script.put_back_fails {
                    Err(anyhow!("could not put the Tickets checklist back"))
                } else {
                    Ok(())
                }
            };
            let delivered = delivered.and_then(|()| {
                self.did.push(Did::Ready);
                if self.script.delivery_fails {
                    bail!("checks failed on the Spec PR");
                }
                Ok(())
            });
            match delivered {
                Ok(()) => Ok(Reached {
                    merge_label: None,
                    resolution: crate::run::Resolution::PullRequest {
                        url: SPEC_PR.to_string(),
                        goal: Goal::ReadyForReview,
                    },
                    log: Some(PathBuf::from(DELIVERY_LOG)),
                    ticket_lines: Vec::new(),
                }),
                Err(error) => Err(FailedRun {
                    error,
                    pr_url: Some(SPEC_PR.to_string()),
                    release_url: None,
                    log: Some(PathBuf::from(DELIVERY_LOG)),
                    interrupted: false,
                    recovery: None,
                    ticket_lines: Vec::new(),
                }),
            }
        }

        fn ticket_refusal(&mut self, _: &IssueUrl) -> Result<Option<String>> {
            Ok(None)
        }

        fn interrupted(&mut self) -> bool {
            if self
                .script
                .interrupted_after
                .is_some_and(|after| self.not_interrupted >= after)
            {
                return true;
            }
            self.not_interrupted += 1;
            false
        }

        fn step(&mut self, line: String) {
            self.did.push(Did::Line(line));
        }
    }

    fn issue(number: u64) -> IssueUrl {
        IssueUrl::parse(&format!("https://github.com/acme/widgets/issues/{number}")).unwrap()
    }

    /// Open Ticket `number`, blocked by `blockers`.
    fn open(number: u64, blockers: &[u64]) -> Node {
        Node {
            issue: issue(number),
            is_open: true,
            labels: Vec::new(),
            blockers: blockers.iter().copied().map(issue).collect(),
        }
    }

    /// Open Ticket `number`, labelled `label`.
    fn labelled(number: u64, label: &'static str) -> Node {
        Node {
            labels: vec![label],
            ..open(number, &[])
        }
    }

    /// Closed Ticket `number`, blocked by none.
    fn closed(number: u64) -> Node {
        Node {
            is_open: false,
            ..open(number, &[])
        }
    }

    fn reached() -> Ended {
        Ended::Reached {
            pr_url: None,
            base_fix: None,
        }
    }

    fn failed(cause: &str) -> Ended {
        Ended::Failed {
            cause: cause.to_string(),
            log: Some("/logs/session.jsonl".to_string()),
            local_work: Vec::new(),
        }
    }

    /// Land the Spec's Tickets, as `outside` has them, up to `parallel` at
    /// once.
    fn land(outside: &mut Scripted, parallel: usize) -> (Vec<String>, Result<String>) {
        let tickets = outside.graph();
        let landing = land_tickets(
            outside,
            &IssueUrl::parse("https://github.com/acme/widgets/issues/20").unwrap(),
            tickets,
            NonZeroUsize::new(parallel).unwrap(),
        );
        (landing.lines, landing.landed)
    }

    /// Take Spec #20, its Tickets as `outside` has them, up to `parallel`
    /// at once, from its Spec branch `issue-20` to a Spec PR into `main`.
    fn spec_run(outside: &mut Scripted, parallel: usize) -> Result<Reached, FailedRun> {
        let spec = IssueUrl::parse("https://github.com/acme/widgets/issues/20").unwrap();
        let tickets = outside.graph();
        let parallel = NonZeroUsize::new(parallel).unwrap();
        crate::processes::spec::run_through(
            outside,
            &spec,
            "main",
            "issue-20",
            tickets,
            parallel,
            crate::processes::spec::sequence()?.delivery,
        )
    }

    /// The Reached of `ended`, which must be one.
    fn reached_of(ended: Result<Reached, FailedRun>) -> Reached {
        match ended {
            Ok(reached) => reached,
            Err(failed) => panic!("failed: {:#}", failed.error),
        }
    }

    /// The Failed spec run of `ended`, which must be one.
    fn failed_of(ended: Result<Reached, FailedRun>) -> FailedRun {
        match ended {
            Ok(reached) => panic!("reached {}", reached.resolution.url()),
            Err(failed) => failed,
        }
    }

    /// The Spec review's Opening, as the Delivery of Spec #20 starts it.
    fn spec_review_opening() -> Did {
        let spec = IssueUrl::parse("https://github.com/acme/widgets/issues/20").unwrap();
        Did::Deliver {
            kind: crate::session::Kind::SpecReview,
            prompt: prompt::spec_review(&spec, "main", "issue-20", SPEC_PR),
            catch_up: true,
        }
    }

    /// Spec PR calls and the Delivery's steps only.
    fn after_the_loop(did: &Did) -> bool {
        matches!(
            did,
            Did::Landed(_) | Did::Show(_) | Did::PutBack(_) | Did::Deliver { .. } | Did::Ready
        )
    }

    /// The error of `result`, which must be one.
    fn error(result: Result<String>) -> String {
        format!("{:#}", result.expect_err("did not fail"))
    }

    /// The Tickets checklist of `lines`.
    fn checklist(lines: &[&str]) -> String {
        let mut list = "## Tickets\n\n".to_string();
        for line in lines {
            list += &format!("- {line}\n");
        }
        list
    }

    fn line(line: &str) -> Did {
        Did::Line(line.to_string())
    }

    /// Starts and endings only.
    fn runs(did: &Did) -> bool {
        matches!(did, Did::Start(_) | Did::Ended(_))
    }

    /// Spec PR calls only.
    fn spec_pr_calls(did: &Did) -> bool {
        matches!(did, Did::Show(_) | Did::Landed(_))
    }

    /// Progress lines only.
    fn progress_lines(did: &Did) -> bool {
        matches!(did, Did::Line(_))
    }

    #[test]
    fn scripted_endings_close_the_started_issue_without_a_foreign_number_collision() {
        let mut foreign = open(21, &[]);
        foreign.issue = IssueUrl::parse("https://github.com/other/widgets/issues/21").unwrap();

        let mut outside = Scripted::new(Script {
            tickets: vec![foreign, open(21, &[])],
            ..Script::default()
        });

        outside.start_ticket(&issue(21)).unwrap();
        let (ended_issue, ending) = outside.next_ending();
        assert_eq!(ended_issue.identity(), issue(21).identity());
        assert!(matches!(ending, Ok(Ended::Reached { .. })));

        let tickets = outside.graph();
        assert!(
            tickets[0].is_open,
            "ending the local Run closed the foreign Ticket"
        );
        assert!(!tickets[1].is_open, "the local Ticket stayed open");
    }

    #[test]
    fn start_ticket_receives_the_graphs_full_issue_url() {
        let mut ticket = open(21, &[]);
        ticket.issue = IssueUrl::parse("https://github.com/Acme/Widgets/issues/21/").unwrap();
        let mut outside = Scripted::new(Script {
            tickets: vec![ticket],
            ..Script::default()
        });
        reached_of(spec_run(&mut outside, 1));
        assert_eq!(
            outside.started_urls,
            [IssueUrl::parse("https://github.com/Acme/Widgets/issues/21/").unwrap()]
        );
    }

    #[test]
    fn a_foreign_blocker_with_a_tickets_number_holds_its_dependent_without_a_false_cycle() {
        let mut blocked = open(21, &[]);
        let foreign = IssueUrl::parse("https://github.com/other/widgets/issues/21").unwrap();
        blocked.blockers = vec![foreign.clone()];
        let mut outside = Scripted::new(Script {
            tickets: vec![blocked, open(22, &[])],
            open_outside: vec![foreign],
            ..Script::default()
        });
        let failed = failed_of(spec_run(&mut outside, 2));
        assert_eq!(outside.did_only(runs), [Did::Start(22), Did::Ended(22)]);
        assert_eq!(
            failed.ticket_lines,
            [
                "#21 blocked by https://github.com/other/widgets/issues/21 (outside the Spec)",
                "#22 landed"
            ]
        );
    }

    #[test]
    fn an_unready_label_and_a_foreign_ticket_are_named_with_reasons_in_the_cause() {
        let mut foreign = open(21, &[]);
        foreign.issue = IssueUrl::parse("https://github.com/other/widgets/issues/21").unwrap();
        let mut outside = Scripted::new(Script {
            tickets: vec![foreign, labelled(22, "ready-for-human"), open(23, &[])],
            ..Script::default()
        });

        let failed = failed_of(spec_run(&mut outside, 2));

        assert_eq!(outside.did_only(runs), [Did::Start(23), Did::Ended(23)]);
        assert_eq!(
            format!("{:#}", failed.error),
            "Tickets not done: https://github.com/other/widgets/issues/21 (outside the Spec's repository), #22 (labelled ready-for-human)"
        );
        assert_eq!(
            failed.ticket_lines,
            [
                "https://github.com/other/widgets/issues/21 unready: outside the Spec's repository",
                "#22 unready: labelled ready-for-human",
                "#23 landed"
            ]
        );
        assert!(outside.did.iter().any(|did| matches!(did, Did::Landed(list)
            if list.contains("- [ ] https://github.com/other/widgets/issues/21 unready: outside the Spec's repository"))));
    }

    #[test]
    fn it_pushes_then_lands_each_ticket_telling_the_spec_pr_the_checklist_read_after_each() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[21])],
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 3);

        let done = checklist(&["[x] #21 landed", "[x] #22 landed"]);
        assert_eq!(landed.unwrap(), done);
        assert_eq!(lines, ["#21 landed", "#22 landed"]);
        assert_eq!(
            outside.did,
            [
                Did::Push,
                line("starting #21"),
                Did::Start(21),
                Did::Show(checklist(&["[ ] #21 running", "[ ] #22 blocked by #21"])),
                Did::Ended(21),
                Did::ReadTickets,
                Did::Landed(checklist(&["[x] #21 landed", "[ ] #22 not started"])),
                line("starting #22"),
                Did::Start(22),
                Did::Show(checklist(&["[x] #21 landed", "[ ] #22 running"])),
                Did::Ended(22),
                Did::ReadTickets,
                Did::Landed(done),
            ]
        );
    }

    #[test]
    fn a_push_that_fails_starts_nothing_and_returns_no_lines() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[])],
            push_fails: true,
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 3);

        assert_eq!(error(landed), "git push origin issue-20 failed");
        assert!(lines.is_empty());
        assert_eq!(outside.did, [Did::Push]);
    }

    #[test]
    fn up_to_parallel_start_lowest_first_and_the_ticket_blocked_by_two_waits_for_both() {
        let mut outside = Scripted::new(Script {
            tickets: vec![
                open(21, &[]),
                open(22, &[]),
                open(23, &[21, 22]),
                open(24, &[]),
            ],
            endings: VecDeque::from([(22, Ok(reached()))]),
            ..Script::default()
        });

        let (_, landed) = land(&mut outside, 2);

        landed.unwrap();
        assert_eq!(
            outside.did_only(runs),
            [
                Did::Start(21),
                Did::Start(22),
                Did::Ended(22),
                Did::Start(24),
                Did::Ended(21),
                Did::Start(23),
                Did::Ended(24),
                Did::Ended(23),
            ]
        );
    }

    #[test]
    fn closed_tickets_are_never_started() {
        let mut outside = Scripted::new(Script {
            tickets: vec![closed(21), open(22, &[21])],
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 3);

        landed.unwrap();
        assert_eq!(lines, ["#22 landed"]);
        assert_eq!(outside.did_only(runs), [Did::Start(22), Did::Ended(22)]);
    }

    #[test]
    fn a_failed_ticket_is_not_started_again_nor_what_it_blocks_while_an_independent_one_lands() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[21]), open(23, &[])],
            endings: VecDeque::from([(21, Ok(failed("claude exited 1")))]),
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 1);

        assert_eq!(
            error(landed),
            "Tickets not done: #21 (failed: claude exited 1), #22 (blocked by #21)"
        );
        let expected = [
            "#21 failed: claude exited 1 (session trace: /logs/session.jsonl)",
            "#22 blocked by #21",
            "#23 landed",
        ];
        assert_eq!(lines, expected);
        assert_eq!(
            outside.did_only(runs),
            [
                Did::Start(21),
                Did::Ended(21),
                Did::Start(23),
                Did::Ended(23)
            ]
        );
        assert!(outside.did.ends_with(&expected.map(line)));
    }

    #[test]
    fn an_unready_ticket_and_what_it_blocks_are_not_started_and_are_named_in_the_lines() {
        let mut outside = Scripted::new(Script {
            tickets: vec![labelled(21, "needs-info"), open(22, &[21]), open(23, &[])],
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 3);

        assert_eq!(
            error(landed),
            "Tickets not done: #21 (labelled needs-info), #22 (blocked by #21)"
        );
        assert_eq!(
            lines,
            [
                "#21 unready: labelled needs-info",
                "#22 blocked by #21",
                "#23 landed"
            ]
        );
        assert_eq!(outside.did_only(runs), [Did::Start(23), Did::Ended(23)]);
    }

    #[test]
    fn an_open_outside_blocker_holds_a_ticket_back_and_a_closed_one_does_not() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[90]), open(22, &[91])],
            open_outside: vec![issue(90)],
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 3);

        assert_eq!(
            error(landed),
            "Tickets not done: #21 (blocked by #90 (outside the Spec))"
        );
        assert_eq!(
            lines,
            ["#21 blocked by #90 (outside the Spec)", "#22 landed"]
        );
        assert_eq!(outside.did_only(runs), [Did::Start(22), Did::Ended(22)]);
    }

    #[test]
    fn tickets_in_a_cycle_are_not_started_and_their_lines_name_the_cycle() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[22]), open(22, &[21]), open(23, &[])],
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 3);

        assert_eq!(
            error(landed),
            "Tickets not done: #21 (in a cycle: #21 blocked by #22 blocked by #21), #22 (in a cycle: #22 blocked by #21 blocked by #22)"
        );
        assert_eq!(
            lines,
            [
                "#21 in a cycle: #21 blocked by #22 blocked by #21",
                "#22 in a cycle: #22 blocked by #21 blocked by #22",
                "#23 landed",
            ]
        );
        assert_eq!(outside.did_only(runs), [Did::Start(23), Did::Ended(23)]);
    }

    /// Whether the Spec run on `outside` ends only waiting, failed as it must.
    fn ends_waiting(outside: &mut Scripted, parallel: usize) -> bool {
        failed_of(spec_run(outside, parallel)).waiting()
    }

    #[test]
    fn a_spec_run_whose_undone_tickets_are_unready_or_blocked_behind_them_is_only_waiting() {
        for label in crate::labels::UNREADY {
            let mut outside = Scripted::new(Script {
                tickets: vec![
                    labelled(21, label.name()),
                    open(22, &[21]),
                    open(23, &[22]),
                    open(24, &[]),
                ],
                ..Script::default()
            });

            assert!(ends_waiting(&mut outside, 2), "{label}");
            assert_eq!(outside.did_only(runs), [Did::Start(24), Did::Ended(24)]);
        }
    }

    #[test]
    fn a_spec_run_waiting_on_an_outside_blocker_or_a_foreign_ticket_is_only_waiting() {
        let mut foreign = open(21, &[]);
        foreign.issue = IssueUrl::parse("https://github.com/other/widgets/issues/21").unwrap();
        let mut outside = Scripted::new(Script {
            tickets: vec![foreign, open(22, &[90]), open(23, &[22]), open(24, &[])],
            open_outside: vec![issue(90)],
            ..Script::default()
        });

        assert!(ends_waiting(&mut outside, 2));
    }

    #[test]
    fn a_failed_or_interrupted_ticket_fails_the_spec_run_though_others_only_wait() {
        let interrupted = || Ended::Interrupted {
            local_work: Vec::new(),
        };
        for ending in [failed("claude exited 1"), interrupted()] {
            let mut outside = Scripted::new(Script {
                tickets: vec![
                    labelled(21, "ready-for-human"),
                    open(22, &[21]),
                    open(23, &[]),
                ],
                endings: VecDeque::from([(23, Ok(ending))]),
                ..Script::default()
            });

            assert!(!ends_waiting(&mut outside, 2));
        }
    }

    #[test]
    fn a_blocking_cycle_fails_the_spec_run_though_its_tickets_are_unready() {
        for tickets in [
            vec![open(21, &[22]), open(22, &[21])],
            vec![labelled(21, "needs-info"), open(22, &[23]), open(23, &[22])],
            vec![
                Node {
                    labels: vec!["needs-info"],
                    ..open(21, &[22])
                },
                open(22, &[21]),
            ],
        ] {
            let mut outside = Scripted::new(Script {
                tickets,
                ..Script::default()
            });

            assert!(!ends_waiting(&mut outside, 2));
        }
    }

    #[test]
    fn an_interrupted_spec_run_is_not_only_waiting() {
        let mut outside = Scripted::new(Script {
            tickets: vec![labelled(21, "needs-info"), open(22, &[])],
            interrupted_after: Some(1),
            ..Script::default()
        });

        let failed = failed_of(spec_run(&mut outside, 2));

        assert!(failed.interrupted);
        assert!(!failed.waiting());
    }

    #[test]
    fn a_ticket_whose_bug_was_not_reproduced_waits_once_it_is_labelled_needs_info() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[21])],
            endings: VecDeque::from([(
                21,
                Ok(Ended::NotReproduced {
                    comment_url: "https://github.com/acme/widgets/issues/21#c".to_string(),
                }),
            )]),
            reads: VecDeque::from([Read::Changes(|tickets| {
                tickets[0].labels = vec!["needs-info"]
            })]),
            ..Script::default()
        });

        assert!(ends_waiting(&mut outside, 2));
    }

    #[test]
    fn a_reread_that_removes_an_unready_label_lets_that_ticket_start_once_another_ends() {
        let mut outside = Scripted::new(Script {
            tickets: vec![labelled(21, "needs-info"), open(22, &[])],
            reads: VecDeque::from([Read::Changes(|tickets| tickets[0].labels.clear())]),
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 3);

        landed.unwrap();
        assert_eq!(lines, ["#21 landed", "#22 landed"]);
        assert_eq!(
            outside.did_only(runs),
            [
                Did::Start(22),
                Did::Ended(22),
                Did::Start(21),
                Did::Ended(21)
            ]
        );
    }

    #[test]
    fn a_reread_that_fails_is_the_error_once_the_running_tickets_end_and_starts_nothing_more() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[]), open(23, &[])],
            reads: VecDeque::from([Read::Fails("gh: GitHub stopped answering")]),
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 2);

        assert_eq!(error(landed), "gh: GitHub stopped answering");
        assert_eq!(lines, ["#21 landed", "#22 landed", "#23 not started"]);
        assert_eq!(
            outside.did_only(runs),
            [
                Did::Start(21),
                Did::Start(22),
                Did::Ended(21),
                Did::Ended(22)
            ]
        );
        assert_eq!(
            outside.did_only(progress_lines),
            [line("starting #21"), line("starting #22")]
        );
    }

    #[test]
    fn a_ticket_that_could_not_be_started_is_the_error_and_nothing_more_starts() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[]), open(23, &[])],
            start_fails: vec![22],
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 3);

        assert_eq!(error(landed), "could not start #22's Run");
        assert_eq!(lines, ["#21 landed", "#22 not started", "#23 not started"]);
        assert_eq!(
            outside.did_only(runs),
            [Did::Start(21), Did::Start(22), Did::Ended(21)]
        );
        assert_eq!(
            outside.did_only(progress_lines),
            [line("starting #21"), line("starting #22")]
        );
    }

    #[test]
    fn a_run_that_could_not_be_waited_on_ends_failed_with_its_error_as_cause_and_the_loops_error() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[])],
            endings: VecDeque::from([(21, Err(anyhow!("could not wait for #21's Run")))]),
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 1);

        assert_eq!(error(landed), "could not wait for #21's Run");
        assert_eq!(
            lines,
            [
                "#21 failed: could not wait for #21's Run",
                "#22 not started"
            ]
        );
        assert_eq!(outside.did_only(runs), [Did::Start(21), Did::Ended(21)]);
    }

    #[test]
    fn the_first_error_wins_over_later_ones() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[]), open(23, &[])],
            endings: VecDeque::from([
                (21, Err(anyhow!("could not wait for #21's Run"))),
                (22, Ok(reached())),
                (23, Err(anyhow!("could not wait for #23's Run"))),
            ]),
            reads: VecDeque::from([Read::Graph, Read::Fails("gh: GitHub stopped answering")]),
            landed_fails: true,
            ..Script::default()
        });

        let (_, landed) = land(&mut outside, 3);

        assert_eq!(error(landed), "could not wait for #21's Run");
        // After #22 lands, its re-read fails and so does opening the Spec PR.
        assert_eq!(
            outside.did_only(|did| matches!(did, Did::Ended(_) | Did::Landed(_))),
            [
                Did::Ended(21),
                Did::Ended(22),
                Did::Landed(checklist(&[
                    "[ ] #21 failed: could not wait for #21's Run",
                    "[ ] #22 landed, but is still open",
                    "[ ] #23 running"
                ])),
                Did::Ended(23),
            ]
        );
    }

    #[test]
    fn the_checklist_is_shown_after_each_round_that_started_a_ticket_and_not_after_one_that_started_none()
     {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[]), open(23, &[21, 22])],
            endings: VecDeque::from([(22, Ok(failed("claude exited 1")))]),
            ..Script::default()
        });

        let (_, landed) = land(&mut outside, 2);

        assert_eq!(
            error(landed),
            "Tickets not done: #22 (failed: claude exited 1), #23 (blocked by #22)"
        );
        assert_eq!(
            outside.did_only(spec_pr_calls),
            [
                Did::Show(checklist(&[
                    "[ ] #21 running",
                    "[ ] #22 running",
                    "[ ] #23 blocked by #21, #22"
                ])),
                Did::Show(checklist(&[
                    "[ ] #21 running",
                    "[ ] #22 failed: claude exited 1",
                    "[ ] #23 blocked by #21, #22"
                ])),
                Did::Landed(checklist(&[
                    "[x] #21 landed",
                    "[ ] #22 failed: claude exited 1",
                    "[ ] #23 blocked by #22"
                ])),
            ]
        );
    }

    #[test]
    fn a_ticket_that_failed_or_was_interrupted_only_shows_the_checklist() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[])],
            endings: VecDeque::from([
                (21, Ok(failed("claude exited 1"))),
                (
                    22,
                    Ok(Ended::Interrupted {
                        local_work: Vec::new(),
                    }),
                ),
            ]),
            ..Script::default()
        });

        let (_, landed) = land(&mut outside, 2);

        assert_eq!(
            error(landed),
            "Tickets not done: #21 (failed: claude exited 1), #22 (interrupted)"
        );
        assert_eq!(
            outside.did_only(spec_pr_calls),
            [
                Did::Show(checklist(&["[ ] #21 running", "[ ] #22 running"])),
                Did::Show(checklist(&[
                    "[ ] #21 failed: claude exited 1",
                    "[ ] #22 running"
                ])),
                Did::Show(checklist(&[
                    "[ ] #21 failed: claude exited 1",
                    "[ ] #22 interrupted"
                ])),
            ]
        );
    }

    #[test]
    fn a_spec_pr_that_could_not_be_opened_is_the_error_and_nothing_more_starts() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[])],
            landed_fails: true,
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 1);

        assert_eq!(error(landed), "could not open the Spec PR");
        assert_eq!(lines, ["#21 landed", "#22 not started"]);
        assert_eq!(outside.did_only(runs), [Did::Start(21), Did::Ended(21)]);
    }

    #[test]
    fn an_interrupt_before_any_ticket_starts_starts_none_and_each_is_not_started() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[])],
            interrupted_after: Some(0),
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 3);

        assert_eq!(error(landed), "interrupted");
        assert_eq!(lines, ["#21 not started", "#22 not started"]);
        assert_eq!(outside.did, [Did::Push]);
    }

    #[test]
    fn an_interrupt_while_tickets_run_lets_them_end_and_starts_no_more() {
        // Found not interrupted before #21, before #22 and once two run.
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[]), open(23, &[])],
            interrupted_after: Some(3),
            ..Script::default()
        });

        let (lines, landed) = land(&mut outside, 2);

        assert_eq!(error(landed), "interrupted");
        assert_eq!(lines, ["#21 landed", "#22 landed", "#23 not started"]);
        assert_eq!(
            outside.did_only(runs),
            [
                Did::Start(21),
                Did::Start(22),
                Did::Ended(21),
                Did::Ended(22)
            ]
        );
        assert_eq!(
            outside.did_only(progress_lines),
            [line("starting #21"), line("starting #22")]
        );
    }

    #[path = "process.rs"]
    mod process;

    #[test]
    fn a_spec_run_failed_by_one_tickets_session_names_that_sessions_log() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[])],
            endings: VecDeque::from([(21, Ok(failed("claude exited 1")))]),
            ..Script::default()
        });
        let failed = failed_of(spec_run(&mut outside, 1));
        assert_eq!(failed.log, Some(PathBuf::from("/logs/session.jsonl")));
    }

    #[test]
    fn a_spec_run_whose_other_ticket_is_blocked_names_the_failed_tickets_log() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[21])],
            endings: VecDeque::from([(21, Ok(failed("claude exited 1")))]),
            ..Script::default()
        });
        let failed = failed_of(spec_run(&mut outside, 1));
        assert_eq!(
            format!("{:#}", failed.error),
            "Tickets not done: #21 (failed: claude exited 1), #22 (blocked by #21)"
        );
        assert_eq!(failed.log, Some(PathBuf::from("/logs/session.jsonl")));
    }

    #[test]
    fn a_spec_run_failed_by_several_tickets_sessions_names_no_single_log() {
        let mut outside = Scripted::new(Script {
            tickets: vec![open(21, &[]), open(22, &[])],
            endings: VecDeque::from([
                (21, Ok(failed("claude exited 1"))),
                (22, Ok(failed("claude exited 1"))),
            ]),
            ..Script::default()
        });
        let failed = failed_of(spec_run(&mut outside, 1));
        assert_eq!(
            format!("{:#}", failed.error),
            "Tickets not done: #21 (failed: claude exited 1), #22 (failed: claude exited 1)"
        );
        assert_eq!(failed.log, None);
    }
}
