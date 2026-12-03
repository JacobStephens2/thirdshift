//! An Architect run: an Architecture review of the Base branch, the one its
//! command named or else the one checked out in the Launch directory, from
//! the Launch directory with no Issue URL, then the checks on the Architect
//! plan it published and the label change that marks it ready and labels it
//! `architect-plan`, then, unless the command asked to stop at the plan, the
//! plan dispatched on the Base branch. A review that found no Strong
//! candidate published no plan, and the Architect run ends on the issue it
//! named instead, labelled an
//! Architect idea: the idea issue it filed for its top recommendation, or the
//! open issue that already covers it. That issue is refused unless it is in
//! the repository at origin, before it is viewed or its labels change. An
//! issue in that repository is labelled even when it was created before the
//! Architect run. One started while its repository is
//! at its Command limit on this machine, or while another Architect run
//! runs there, is skipped, before any review. So is
//! one that finds an Architect plan still open on the repository: it never
//! retries or dispatches an Architect plan that is already there. And so is
//! one that finds an Architect idea there waiting for triage: the factory has
//! run out of Strong ideas until the Day shift decides on it. And so, last,
//! is one that finds a Ready issue there, or one that meets every Ready
//! issue condition except settling:
//! work a human shaped goes first.

use std::fmt;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};

use crate::asks::Flags;
use crate::command_limit::{NotAdmitted, PassKind, Sharing};
use crate::config::UserConfig;
use crate::failed_run::FailedRun;
use crate::github::{Issue, ListedIssue};
use crate::harness::Choice;
use crate::issue::IssueUrl;
use crate::labels::{Edit, Label, NEEDS_TRIAGE, READY_FOR_AGENT};
use crate::launch::{self, Launch, Start};
use crate::logs::{self, Pass};
use crate::pass::{LaunchAndGitHub, Outside};
use crate::processes::architect::{self as process, ArchitectRun};
use crate::prompt;
use crate::ready::{PriorityIssue, ReadyIssue};
use crate::run::Ended;

mod conclusion;

#[cfg(test)]
pub(crate) mod test_support;

/// The label thirdshift marks an Architect plan with, which a later Architect
/// run finds an open one by.
const ARCHITECT_PLAN: Label = Label::new(
    "architect-plan",
    "An Architect plan: the Spec or Ticket an Architecture review published",
);

/// The label thirdshift marks an Architect idea with, which, with
/// `needs-triage`, a later Architect run finds one waiting for triage by.
const ARCHITECT_IDEA: Label = Label::new(
    "architect-idea",
    "An Architect idea: the issue an Architecture review with no Strong candidate ended on",
);

/// Whether `name` is an Architect plan or idea mark, whatever its case.
pub(crate) fn is_mark(name: &str) -> bool {
    ARCHITECT_PLAN.is_named(name) || ARCHITECT_IDEA.is_named(name)
}

/// How an Architect run ended.
pub enum Outcome {
    /// Skipped, before any review, having done nothing.
    Skipped(Skipped),
    /// It was not skipped: how its Architecture review ended, failing if
    /// anything before it did, and how the run it dispatched its plan as
    /// ended, if it dispatched one.
    Ran {
        review: Result<Reviewed, FailedRun>,
        dispatched: Option<Ended>,
    },
}

/// Why an Architect run was skipped. Its `Display` is the reason, as the
/// skipped run's progress line gives it.
#[derive(Debug)]
pub enum Skipped {
    /// GitHub is in a Quota wait, or its repository is at its Command limit
    /// on this machine, the Spec run
    /// or Run each Pass dispatched counted, or another Architect run is
    /// still running there.
    NotAdmitted(NotAdmitted),
    /// These Architect plans are still open on this repository: at least
    /// one.
    OpenPlans(Vec<ListedIssue>),
    /// These Architect ideas are open on this repository and waiting for
    /// triage: at least one.
    IdeasWaiting(Vec<ListedIssue>),
    /// This Ready issue, the lowest-numbered on this repository, goes first.
    ReadyIssue(ListedIssue),
    /// This issue meets every Ready issue condition except settling.
    SettlingIssue(ListedIssue),
}

impl Skipped {
    /// The URLs of the issues the Architect run was skipped for, as its
    /// stdout carries them: each open Architect plan, or each Architect idea
    /// waiting for triage, or the Ready issue. None when it was skipped at
    /// its start, at the Command limit or beside another Architect run.
    pub fn urls(&self) -> Vec<&str> {
        match self {
            Self::NotAdmitted(_) => Vec::new(),
            Self::OpenPlans(issues) | Self::IdeasWaiting(issues) => issues
                .iter()
                .map(|listed| listed.issue.url.as_str())
                .collect(),
            Self::ReadyIssue(listed) | Self::SettlingIssue(listed) => {
                vec![listed.issue.url.as_str()]
            }
        }
    }
}

impl fmt::Display for Skipped {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NotAdmitted(running) => running.fmt(f),
            Self::OpenPlans(plans) => write_joined(f, plans, |plan, title| {
                format!(
                    "Architect plan #{} \"{title}\" is still open: pick it up with thirdshift {}",
                    plan.number, plan.url
                )
            }),
            Self::IdeasWaiting(ideas) => write_joined(f, ideas, |idea, title| {
                format!(
                    "Architect idea #{} \"{title}\" is waiting for triage: {}",
                    idea.number, idea.url
                )
            }),
            Self::ReadyIssue(ListedIssue { issue, title, .. }) => write!(
                f,
                "Ready issue #{} \"{title}\" goes first: {}",
                issue.number, issue.url
            ),
            Self::SettlingIssue(ListedIssue { issue, title, .. }) => write!(
                f,
                "Ready issue #{} \"{title}\" goes first once it settles: {}",
                issue.number, issue.url
            ),
        }
    }
}

/// Write what `says` of each of `issues`, with its title, joined by `; `.
fn write_joined(
    f: &mut fmt::Formatter,
    issues: &[ListedIssue],
    says: impl Fn(&IssueUrl, &str) -> String,
) -> fmt::Result {
    let said: Vec<String> = issues
        .iter()
        .map(|listed| says(&listed.issue, &listed.title))
        .collect();
    f.write_str(&said.join("; "))
}

/// How an Architecture review ended, short of a failure, with the issue it
/// ended on. Its `Display` is the line that says how it ended, naming that
/// issue.
#[derive(Debug, PartialEq, Eq)]
pub enum Reviewed {
    /// The plan the review published is marked ready.
    PlanReady(IssueUrl, Option<String>),
    /// The review found no Strong candidate, and filed its top
    /// recommendation as this issue.
    IdeaFiled(IssueUrl, Option<String>, Option<Strength>),
    /// The review found no Strong candidate, and filed nothing: this open
    /// issue already covers its top recommendation.
    AlreadyFiled(IssueUrl, Option<String>, Option<Strength>),
}

/// The Architecture review's rating of its top recommendation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strength {
    Strong,
    WorthExploring,
    Speculative,
}

impl Strength {
    /// Read the metadata line immediately before the final issue line.
    /// Older or malformed output leaves the rating unknown.
    fn read(final_message: &str) -> Option<Self> {
        let line = final_message
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .rev()
            .nth(1)?;
        match line.strip_prefix(prompt::STRENGTH_LINE)? {
            "Strong" => Some(Self::Strong),
            "Worth exploring" => Some(Self::WorthExploring),
            "Speculative" => Some(Self::Speculative),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Strong => "Strong",
            Self::WorthExploring => "Worth exploring",
            Self::Speculative => "Speculative",
        }
    }
}

impl Reviewed {
    /// The top recommendation's strength, as the Run notification says it.
    pub fn strength(&self) -> &'static str {
        match self {
            Self::PlanReady(..) => "Strong",
            Self::IdeaFiled(_, _, strength) | Self::AlreadyFiled(_, _, strength) => {
                strength.map(Strength::as_str).unwrap_or("not reported")
            }
        }
    }

    /// How the Architecture review ended, as the Architect run's Run
    /// notification says it.
    pub fn review(&self) -> &'static str {
        match self {
            Self::PlanReady(..) => "plan published",
            Self::IdeaFiled(..) => "idea filed",
            Self::AlreadyFiled(..) => "idea already filed",
        }
    }

    /// The URL of the issue the Architecture review ended on.
    pub fn url(&self) -> &str {
        &self.issue().url
    }

    /// The validated issue the Architecture review ended on.
    pub(crate) fn issue(&self) -> &IssueUrl {
        match self {
            Self::PlanReady(issue, _)
            | Self::IdeaFiled(issue, _, _)
            | Self::AlreadyFiled(issue, _, _) => issue,
        }
    }

    /// The issue's title, captured when the review concluded, if known.
    pub fn title(&self) -> Option<&str> {
        match self {
            Self::PlanReady(_, title)
            | Self::IdeaFiled(_, title, _)
            | Self::AlreadyFiled(_, title, _) => title.as_deref(),
        }
    }
}

impl fmt::Display for Reviewed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let url = self.url();
        match self {
            Self::PlanReady(..) => write!(f, "plan {url} is ready for an agent"),
            Self::IdeaFiled(..) => write!(
                f,
                "no Strong candidate: the Architecture review filed the idea {url}"
            ),
            Self::AlreadyFiled(..) => write!(
                f,
                "no Strong candidate: {url} already covers the Architecture review's top recommendation, so it filed nothing"
            ),
        }
    }
}

/// Run an Architecture review of the Base branch, pointed at `focus` if
/// given, and mark the plan it publishes ready, then, unless `plan_only`,
/// dispatch it as `thirdshift <plan URL>` with `flags` would run it, but on
/// the Base branch. The Base branch is `base`, the branch the command named,
/// whatever the Launch directory has checked out, or without one the branch
/// checked out there. A review that reports an idea issue it filed, or the
/// open issue that already covers its top recommendation, instead of a plan,
/// has that issue labelled an Architect idea when it is in the repository at
/// origin, including one created before the run, and dispatches nothing. An
/// issue outside that repository is refused before it is viewed or labelled.
/// With `config`'s `launch.pull`, the Launch directory's checkout of the Base
/// branch, if that is the branch checked out, is first brought up to date
/// with origin. The review's worktree is gone when the review is concluded.
/// A failure after the plan is published leaves its labels as the review
/// left them. A failure before the review, the preflight checks included, is
/// a failed review too.
///
/// Once the preflight checks pass, and before anything else, the Architect
/// run is skipped, with nothing done, if its repository is at its Command
/// limit on this machine, or another Architect run is still running there:
/// see [`launch::start`]. A
/// skip is recorded in the repository's Activity log. The rest, from the
/// gates to the dispatch, is [`run_through`], through the Launch directory,
/// GitHub, the logs and `harness`, the Harness, Model and Effort its review,
/// and the run it dispatches, run their sessions on, and `flags` and
/// `config`, which ask that run.
pub fn run(
    focus: Option<&str>,
    base: Option<&str>,
    plan_only: bool,
    flags: &Flags,
    config: &UserConfig,
    harness: &mut Choice,
) -> Outcome {
    if flags.self_merge_check == Some(true)
        && let Err(error) =
            launch::repo().and_then(|repo| flags.validate_merge_check(&repo, config))
    {
        return failed(error.into());
    }
    let started = Utc::now();
    let Launch {
        directory,
        repo,
        base,
    } = match launch::start(
        base,
        config.command_limit,
        Sharing::OneOfAKind(PassKind::Architect),
        harness,
    ) {
        Ok(Start::Clear(launch)) => launch,
        Ok(Start::NotAdmitted(running)) => {
            logs::skipped(Pass::Architect, &running.repo, &running);
            return Outcome::Skipped(Skipped::NotAdmitted(running));
        }
        Err(error) => return failed(error.into()),
    };
    let mut outside = LaunchAndGitHub {
        skip_authors: &Default::default(),
        authors: &config.implementation_authors(&repo, &[]),
        launch: directory.git(),
        base: &base,
        repo: &repo,
        harness,
        flags,
        config,
        security_review_harness: None,
    };
    let architect_run = ArchitectRun {
        repo: &repo,
        base: base.name(),
        origin: directory.origin(),
        focus,
        started,
        pull: config.launch_pull,
        plan_only,
    };
    run_through(&mut outside, &architect_run)
}

/// Decide the Pass's skip gates before entering the compiled Architect
/// Process. A skipped Pass records its reason and starts no Step.
fn run_through(outside: &mut impl Outside, architect_run: &ArchitectRun) -> Outcome {
    match gates(outside) {
        Ok(Decision::GoAhead) => {}
        Ok(Decision::Skip(skipped)) => {
            outside.skipped(Pass::Architect, &skipped);
            return Outcome::Skipped(skipped);
        }
        Err(error) => return failed(error.into()),
    }
    process::run(outside, architect_run)
}

/// The Architect run failed, as `run` says, before any review got
/// anywhere: nothing to dispatch.
fn failed(run: FailedRun) -> Outcome {
    Outcome::Ran {
        review: Err(run),
        dispatched: None,
    }
}

/// What an Architect run's gates decided.
enum Decision {
    /// It is skipped, for this reason.
    Skip(Skipped),
    /// It goes ahead to its review.
    GoAhead,
}

/// The gates of an Architect run, reaching its repository through `outside`: a
/// skip for the open Architect plans, if it has any, then for the
/// Architect ideas waiting for triage, then for its lowest-numbered
/// issue that is Ready or would be Ready once settled. An idea labelled
/// `needs-triage` and a label that keeps the Triage Pass from taking it is
/// not waiting: it is noted through `outside` and does not skip the run.
/// No gate is read once one skips.
fn gates(outside: &mut impl Outside) -> Result<Decision> {
    let open_plans = outside.open_issues(ARCHITECT_PLAN)?;
    if !open_plans.is_empty() {
        return Ok(Decision::Skip(Skipped::OpenPlans(open_plans)));
    }
    let mut waiting = Vec::new();
    for idea in outside.open_issues(ARCHITECT_IDEA)? {
        if idea.labels.waiting_for_triage() {
            waiting.push(idea);
        } else if idea.labels.has(NEEDS_TRIAGE) {
            let conflicting: Vec<String> = idea
                .labels
                .triage_disqualifiers()
                .iter()
                .map(|label| label.to_string())
                .collect();
            outside.conflicted_architect_idea(
                idea.issue.number,
                format!(
                    "Architect idea #{} \"{}\" is labelled {NEEDS_TRIAGE} and {}, \
                     so it is not waiting for triage: {}",
                    idea.issue.number,
                    idea.title,
                    conflicting.join(", "),
                    idea.issue.url
                ),
            );
        }
    }
    if !waiting.is_empty() {
        return Ok(Decision::Skip(Skipped::IdeasWaiting(waiting)));
    }
    Ok(match outside.before_architect()? {
        Some(PriorityIssue::Ready(ReadyIssue { listed, .. })) => {
            Decision::Skip(Skipped::ReadyIssue(listed))
        }
        Some(PriorityIssue::Settling(listed)) => Decision::Skip(Skipped::SettlingIssue(listed)),
        None => Decision::GoAhead,
    })
}

/// What an Architecture review reported in the last line of its final
/// message.
#[derive(Debug, PartialEq, Eq)]
enum Report {
    /// The plan it published: a Spec, or a single Ticket.
    Plan(IssueUrl),
    /// The issue it filed for a top recommendation that is not Strong.
    Idea(IssueUrl),
    /// The open issue that already covers that recommendation.
    AlreadyFiled(IssueUrl),
}

impl Report {
    /// Read the last line of `final_message` that isn't blank. `None` unless
    /// it is one of the lines the Architecture review prompt asks for, with
    /// an Issue URL and nothing else after it.
    fn read(final_message: &str) -> Option<Self> {
        let line = final_message
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())?;
        let naming = |start: &str, kind: fn(IssueUrl) -> Report| {
            let url = line.strip_prefix(start)?;
            IssueUrl::parse(url).ok().map(kind)
        };
        naming(prompt::PLAN_LINE, Report::Plan)
            .or_else(|| naming(prompt::IDEA_LINE, Report::Idea))
            .or_else(|| naming(prompt::ALREADY_FILED_LINE, Report::AlreadyFiled))
    }
}

/// End the Architecture review on the issue the last line of its
/// `final_message` names, reaching it through `outside`: a
/// plan is reserved and marked ready, and an idea issue, or the issue that
/// already covers the top recommendation, is labelled an Architect idea when
/// it is in the repository at `origin`. An idea outside that repository is
/// refused before it is viewed or its labels change. Fails, with no call
/// made, if the session had no final message or its last line is not one the
/// prompt asks for, and fails if the plan can't be reserved or marked ready
/// or the idea labelled. The caller supplies its reservation policy and holds
/// the returned reservation through dispatch.
pub(crate) fn conclude<O: conclusion::Outside, R>(
    outside: &mut O,
    final_message: Option<&str>,
    origin: &str,
    started: DateTime<Utc>,
    reserve: impl FnOnce(&mut O, &IssueUrl) -> Result<R>,
) -> Result<(Reviewed, Option<R>)> {
    match final_message.and_then(Report::read) {
        Some(Report::Plan(plan)) => {
            let (title, reservation) = mark_plan_ready(outside, &plan, origin, started, reserve)?;
            Ok((Reviewed::PlanReady(plan, title), Some(reservation)))
        }
        Some(Report::Idea(idea)) => {
            let title = label_idea(outside, &idea, origin)?;
            let strength = final_message.and_then(Strength::read);
            Ok((Reviewed::IdeaFiled(idea, title, strength), None))
        }
        Some(Report::AlreadyFiled(issue)) => {
            let title = label_idea(outside, &issue, origin)?;
            let strength = final_message.and_then(Strength::read);
            Ok((Reviewed::AlreadyFiled(issue, title, strength), None))
        }
        None => bail!("the Architecture review ended without the final line its prompt asks for"),
    }
}

/// Mark `plan` ready: check it, reserve it on origin, so that an
/// overlapping Pickup run never takes it, then swap its `needs-triage` for
/// `ready-for-agent` and label it `architect-plan`, in one request that
/// keeps its other labels, as viewed for the checks, having added each label
/// it puts on to the repository if it lacks it. Fails, changing no label, if
/// the plan fails its checks or can't be reserved. Returns its title, as
/// viewed, if known, and its reservation.
fn mark_plan_ready<O: conclusion::Outside, R>(
    outside: &mut O,
    plan: &IssueUrl,
    origin: &str,
    started: DateTime<Utc>,
    reserve: impl FnOnce(&mut O, &IssueUrl) -> Result<R>,
) -> Result<(Option<String>, R)> {
    outside.step(format!(
        "the Architecture review published the plan {}",
        plan.url
    ));
    let issue = check_plan(outside, plan, origin, started)?;
    if outside.interrupted() {
        bail!("interrupted");
    }
    let reservation = reserve(outside, plan)?;
    outside.step(format!(
        "marking the plan ready: swapping {NEEDS_TRIAGE} for {READY_FOR_AGENT} and adding {ARCHITECT_PLAN} on #{}",
        plan.number
    ));
    outside.apply(&Edit::of(
        plan,
        issue.labels,
        &[NEEDS_TRIAGE],
        &[READY_FOR_AGENT, ARCHITECT_PLAN],
    ))?;
    Ok((issue.title, reservation))
}

/// Label `idea` an Architect idea when it is in the repository at `origin`:
/// put `needs-triage` and `architect-idea` on it, in one request that keeps
/// its other labels, as viewed, having added each to the repository if it
/// lacks it. `needs-triage` goes back on an issue that had been triaged,
/// including one created before the Architect run: the factory again takes
/// it for the best next move. An issue outside that repository is refused
/// before it is viewed or its labels change. Returns its title, as viewed,
/// if known.
fn label_idea(
    outside: &mut impl conclusion::Outside,
    idea: &IssueUrl,
    origin: &str,
) -> Result<Option<String>> {
    if !idea.matches_origin(origin) {
        bail!(
            "the issue {} is not in the repository at origin {origin}",
            idea.url
        );
    }
    if outside.interrupted() {
        bail!("interrupted");
    }
    outside.step(format!(
        "labelling #{} an Architect idea: adding {NEEDS_TRIAGE} and {ARCHITECT_IDEA}",
        idea.number
    ));
    outside
        .issue(idea)
        .and_then(|viewed| {
            outside.apply(&Edit::of(
                idea,
                viewed.labels,
                &[],
                &[NEEDS_TRIAGE, ARCHITECT_IDEA],
            ))?;
            Ok(viewed.title)
        })
        .with_context(|| format!("could not label the Architect idea #{}", idea.number))
}

/// Check `plan`, viewing it: fails unless it is in the repository at
/// `origin`, which is checked before the view, open, created since the
/// Architect run `started`, and has no label but `needs-triage` that makes
/// an Unready Ticket. Returns the issue, as viewed.
fn check_plan(
    outside: &mut impl conclusion::Outside,
    plan: &IssueUrl,
    origin: &str,
    started: DateTime<Utc>,
) -> Result<Issue> {
    if !plan.matches_origin(origin) {
        bail!(
            "the plan {} is not in the repository at origin {origin}",
            plan.url
        );
    }
    let issue = outside.issue(plan)?;
    if !issue.is_open {
        bail!("the plan {} is closed", plan.url);
    }
    // GitHub's times are to the second.
    if issue.created.timestamp() < started.timestamp() {
        bail!(
            "the plan {} was created before this Architect run started",
            plan.url
        );
    }
    if let Some(unready) = issue.labels.swapped(&[NEEDS_TRIAGE], &[]).unready() {
        bail!("the plan {} is labelled {unready}", plan.url);
    }
    Ok(issue)
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::pass::{Call, InMemory, widgets};

    const URL: &str = "https://github.com/acme/widgets/issues/8";

    fn issue() -> IssueUrl {
        IssueUrl::parse(URL).unwrap()
    }

    #[test]
    fn the_report_is_the_last_line_whichever_of_the_three_it_is() {
        for (line, report) in [
            ("Architecture review plan: ", Report::Plan(issue())),
            ("Architecture review idea: ", Report::Idea(issue())),
            (
                "Architecture review already filed: ",
                Report::AlreadyFiled(issue()),
            ),
        ] {
            let message = format!("Reviewed the codebase.\n\n{line}{URL}\n\n");
            assert_eq!(Report::read(&message), Some(report), "{line}");
        }
    }

    #[test]
    fn a_final_message_without_the_line_as_asked_for_reports_nothing() {
        for message in [
            "",
            "Published the plan.",
            "Architecture review plan: https://github.com/acme/widgets/pull/8",
            "Architecture review plan: #8",
            "Architecture review plan: https://github.com/acme/widgets/issues/8 (a Spec)",
            "The plan: https://github.com/acme/widgets/issues/8",
            "Architecture review plan: https://github.com/acme/widgets/issues/8\nThat's all.",
        ] {
            assert_eq!(Report::read(message), None, "{message:?}");
        }
    }

    /// The gates of an Architect run on `repo`: the reason it is skipped,
    /// as its line, or `None` for the go-ahead, the URLs the skip names,
    /// and what the gates did.
    fn decide(mut repo: InMemory) -> (Option<String>, Vec<String>, Vec<Call>) {
        let decision = gates(&mut repo).unwrap();
        let (line, urls) = match decision {
            Decision::Skip(skipped) => (
                Some(skipped.to_string()),
                skipped.urls().into_iter().map(String::from).collect(),
            ),
            Decision::GoAhead => (None, Vec::new()),
        };
        (line, urls, repo.calls)
    }

    const PLANS: Call = Call::Open("architect-plan");
    const IDEAS: Call = Call::Open("architect-idea");

    #[test]
    fn with_no_plan_idea_or_ready_issue_the_architect_run_goes_ahead_having_read_each_gate() {
        // #7 is a plan a review that failed left half-published, never
        // labelled an Architect plan nor an Architect idea.
        let repo = InMemory::default()
            .issue(3, false, &["architect-plan"])
            .issue(4, false, &["architect-idea", "needs-triage"])
            .issue(7, true, &["needs-triage", "architecture"]);

        let (line, _, calls) = decide(repo);

        assert_eq!(line, None);
        assert_eq!(calls, [PLANS, IDEAS, Call::ReadySearch]);
    }

    #[test]
    fn an_open_plan_skips_naming_each_plan_with_no_read_after() {
        let repo = InMemory::default()
            .issue(5, true, &["architect-plan"])
            .issue(6, true, &["architect-plan", "ready-for-agent"])
            .issue(7, true, &["architect-idea", "needs-triage"])
            .ready(8, false);

        let (line, urls, calls) = decide(repo);

        assert_eq!(
            line.unwrap(),
            format!(
                "Architect plan #5 \"Issue 5\" is still open: pick it up with thirdshift {}; \
                 Architect plan #6 \"Issue 6\" is still open: pick it up with thirdshift {}",
                url(5),
                url(6)
            )
        );
        assert_eq!(urls, [url(5), url(6)]);
        assert_eq!(calls, [PLANS]);
    }

    #[test]
    fn a_waiting_idea_skips_naming_each_waiting_idea_with_no_ready_issue_search() {
        let repo = InMemory::default()
            .issue(5, true, &["architect-idea", "needs-triage"])
            .issue(6, true, &["architect-idea", "ready-for-agent"])
            .issue(7, true, &["Architect-Idea", "Needs-Triage"])
            .ready(8, false);

        let (line, urls, calls) = decide(repo);

        assert_eq!(
            line.unwrap(),
            format!(
                "Architect idea #5 \"Issue 5\" is waiting for triage: {}; \
                 Architect idea #7 \"Issue 7\" is waiting for triage: {}",
                url(5),
                url(7)
            )
        );
        assert_eq!(urls, [url(5), url(7)]);
        assert_eq!(calls, [PLANS, IDEAS]);
    }

    fn conflicted(number: u64, label: &str) -> Call {
        Call::ConflictedArchitectIdea(format!(
            "Architect idea #{number} \"Issue {number}\" is labelled needs-triage and {label}, \
             so it is not waiting for triage: {}",
            url(number)
        ))
    }

    #[test]
    fn an_idea_labelled_needs_triage_and_a_disqualifier_does_not_skip_but_is_noted() {
        for (given, canonical) in [
            ("ready-for-agent", "ready-for-agent"),
            ("Ready-For-Human", "ready-for-human"),
            ("needs-info", "needs-info"),
            ("wontfix", "wontfix"),
            ("in-progress", "in-progress"),
            ("agent-failed", "agent-failed"),
        ] {
            let repo =
                InMemory::default().issue(5, true, &["architect-idea", "needs-triage", given]);

            let (line, urls, calls) = decide(repo);

            assert_eq!(line, None, "{given}");
            assert_eq!(urls, Vec::<String>::new(), "{given}");
            assert_eq!(
                calls,
                [PLANS, IDEAS, conflicted(5, canonical), Call::ReadySearch],
                "{given}"
            );
        }
    }

    #[test]
    fn a_conflicted_idea_beside_a_waiting_one_is_noted_and_only_the_waiting_one_skips() {
        let repo = InMemory::default()
            .issue(5, true, &["architect-idea", "needs-triage"])
            .issue(
                6,
                true,
                &["architect-idea", "needs-triage", "ready-for-human"],
            )
            .ready(8, false);

        let (line, urls, calls) = decide(repo);

        assert_eq!(
            line.unwrap(),
            format!(
                "Architect idea #5 \"Issue 5\" is waiting for triage: {}",
                url(5)
            )
        );
        assert_eq!(urls, [url(5)]);
        assert_eq!(calls, [PLANS, IDEAS, conflicted(6, "ready-for-human")]);
    }

    #[test]
    fn an_idea_no_longer_labelled_needs_triage_does_not_skip() {
        for decided in ["ready-for-agent", "wontfix", "ready-for-human"] {
            let repo = InMemory::default().issue(5, true, &["architect-idea", decided]);

            let (line, _, calls) = decide(repo);

            assert_eq!(line, None, "{decided}");
            assert_eq!(calls, [PLANS, IDEAS, Call::ReadySearch], "{decided}");
        }
    }

    #[test]
    fn a_ready_issue_skips_naming_it() {
        let repo = InMemory::default().ready(9, true);

        let (line, urls, calls) = decide(repo);

        assert_eq!(
            line.unwrap(),
            format!("Ready issue #9 \"Issue 9\" goes first: {}", url(9))
        );
        assert_eq!(urls, [url(9)]);
        assert_eq!(calls, [PLANS, IDEAS, Call::ReadySearch]);
    }

    #[test]
    fn an_open_plan_wins_over_a_waiting_idea_and_a_ready_issue() {
        for idea in [true, false] {
            let mut repo = InMemory::default()
                .issue(5, true, &["architect-plan"])
                .ready(8, false);
            if idea {
                repo = repo.issue(6, true, &["architect-idea", "needs-triage"]);
            }

            let (_, urls, _) = decide(repo);

            assert_eq!(urls, [url(5)], "with an idea waiting: {idea}");
        }
    }

    #[test]
    fn an_idea_triaged_ready_for_agent_skips_as_the_ready_issue_it_is() {
        let repo = InMemory::default()
            .issue(7, true, &["architect-idea", "ready-for-agent"])
            .ready(7, false);

        let (line, urls, calls) = decide(repo);

        assert!(line.unwrap().starts_with("Ready issue #7"));
        assert_eq!(urls, [url(7)]);
        assert_eq!(calls, [PLANS, IDEAS, Call::ReadySearch]);
    }

    #[test]
    fn a_waiting_idea_wins_over_a_ready_issue() {
        let repo = InMemory::default()
            .issue(6, true, &["architect-idea", "needs-triage"])
            .ready(8, false);

        let (line, urls, _) = decide(repo);

        assert!(line.unwrap().starts_with("Architect idea #6"));
        assert_eq!(urls, [url(6)]);
    }

    /// The Architect run's conclusion on `final_message`, through `repo`:
    /// how the review ended, or the cause it failed with, and what it did.
    fn concluded(mut repo: InMemory, final_message: &str) -> (Result<String, String>, Vec<Call>) {
        let ended = conclude(
            &mut repo,
            Some(final_message),
            ORIGIN,
            started(),
            Outside::reserve,
        )
        .map(|(reviewed, _)| reviewed.to_string())
        .map_err(|error| format!("{error:#}"));
        (ended, repo.calls)
    }

    fn edit(issue: u64, off: &[&'static str], on: &[&'static str], labels: &[&str]) -> Call {
        Call::Edit {
            issue,
            off: off.to_vec(),
            on: on.to_vec(),
            labels: labels.iter().map(|label| label.to_string()).collect(),
        }
    }

    const PUBLISHED: &str =
        "the Architecture review published the plan https://github.com/acme/widgets/issues/8";
    const MARKING: &str = "marking the plan ready: swapping needs-triage for ready-for-agent and adding architect-plan on #8";
    const LABELLING: &str =
        "labelling #8 an Architect idea: adding needs-triage and architect-idea";

    #[test]
    fn a_plan_is_viewed_once_reserved_and_marked_ready_in_one_edit_keeping_its_other_labels() {
        let repo = InMemory::default().viewable(
            8,
            viewed(true, 0, &["architecture", "needs-triage", "Spec"]),
        );

        let (ended, calls) = concluded(repo, &message(prompt::PLAN_LINE));

        assert_eq!(
            ended.unwrap(),
            format!("plan {} is ready for an agent", url(8))
        );
        assert_eq!(
            calls,
            [
                step(PUBLISHED),
                Call::View(8),
                Call::Reserve(8),
                step(MARKING),
                edit(
                    8,
                    &["needs-triage"],
                    &["ready-for-agent", "architect-plan"],
                    &["architecture", "Spec", "ready-for-agent", "architect-plan"],
                ),
            ]
        );
    }

    #[test]
    fn a_plan_another_run_holds_reserved_is_refused_with_no_edit() {
        let repo = InMemory::default()
            .viewable(8, viewed(true, 0, &["needs-triage"]))
            .reserved_elsewhere(8);

        let (ended, calls) = concluded(repo, &message(prompt::PLAN_LINE));

        assert_eq!(ended.unwrap_err(), "#8 is already reserved on origin");
        assert_eq!(calls, [step(PUBLISHED), Call::View(8), Call::Reserve(8)]);
    }

    #[test]
    fn a_plan_with_needs_triage_in_another_case_has_it_taken_off() {
        let repo = InMemory::default().viewable(8, viewed(true, 0, &["Needs-Triage"]));

        let (ended, calls) = concluded(repo, &message(prompt::PLAN_LINE));

        assert!(ended.is_ok());
        assert_eq!(
            calls.last().unwrap(),
            &edit(
                8,
                &["needs-triage"],
                &["ready-for-agent", "architect-plan"],
                &["ready-for-agent", "architect-plan"],
            )
        );
    }

    #[test]
    fn a_plan_in_another_repository_is_refused_without_a_view() {
        let repo = InMemory::default().viewable(8, viewed(true, 0, &["needs-triage"]));
        let other = "Architecture review plan: https://github.com/other/widgets/issues/8";

        let (ended, calls) = concluded(repo, other);

        assert_eq!(
            ended.unwrap_err(),
            format!(
                "the plan https://github.com/other/widgets/issues/8 is not in the repository at origin {ORIGIN}"
            )
        );
        assert_eq!(
            calls,
            [step(
                "the Architecture review published the plan https://github.com/other/widgets/issues/8"
            )]
        );
    }

    #[test]
    fn an_idea_outside_the_origin_repository_is_refused_before_it_is_viewed_or_labelled() {
        let other = "https://github.com/other/widgets/issues/8";
        for line in [prompt::IDEA_LINE, prompt::ALREADY_FILED_LINE] {
            // The same number is viewable here. A check after the view would
            // still record it, and a label edit would follow.
            let repo = InMemory::default().viewable(8, viewed(true, -3600, &["needs-triage"]));

            let (ended, calls) = concluded(repo, &format!("Reviewed.\n\n{line}{other}\n"));

            assert_eq!(
                ended.unwrap_err(),
                format!("the issue {other} is not in the repository at origin {ORIGIN}"),
                "{line}"
            );
            assert_eq!(calls, [], "{line}");
        }
    }

    #[test]
    fn a_plan_failing_a_check_is_refused_with_its_cause_and_no_edit() {
        for (plan, cause) in [
            (viewed(false, 0, &["needs-triage"]), "is closed"),
            (
                viewed(true, -1, &["needs-triage"]),
                "was created before this Architect run started",
            ),
            (
                viewed(true, 0, &["needs-triage", "ready-for-human"]),
                "is labelled ready-for-human",
            ),
            (
                viewed(true, 0, &["needs-triage", "Needs-Info"]),
                "is labelled needs-info",
            ),
            (viewed(true, 0, &["wontfix"]), "is labelled wontfix"),
        ] {
            let repo = InMemory::default().viewable(8, plan);

            let (ended, calls) = concluded(repo, &message(prompt::PLAN_LINE));

            assert_eq!(ended.unwrap_err(), format!("the plan {} {cause}", url(8)));
            assert_eq!(calls, [step(PUBLISHED), Call::View(8)], "{cause}");
        }
    }

    #[test]
    fn a_plan_created_in_the_second_the_run_started_passes() {
        // The run started 0.75 s into its second; GitHub gives the plan's
        // creation to the second.
        let mut plan = viewed(true, 0, &["needs-triage"]);
        plan.created = DateTime::parse_from_rfc3339("2026-10-04T09:00:00Z")
            .unwrap()
            .to_utc();
        let repo = InMemory::default().viewable(8, plan);

        let (ended, _) = concluded(repo, &message(prompt::PLAN_LINE));

        assert!(ended.is_ok(), "{ended:?}");
    }

    #[test]
    fn an_interrupt_after_the_plans_checks_makes_no_edit() {
        let repo = InMemory::default()
            .viewable(8, viewed(true, 0, &["needs-triage"]))
            .interrupted();

        let (ended, calls) = concluded(repo, &message(prompt::PLAN_LINE));

        assert_eq!(ended.unwrap_err(), "interrupted");
        assert_eq!(calls, [step(PUBLISHED), Call::View(8)]);
    }

    #[test]
    fn an_idea_filed_or_already_filed_is_labelled_an_architect_idea_keeping_its_other_labels() {
        for (line, ending) in [
            (
                prompt::IDEA_LINE,
                format!(
                    "no Strong candidate: the Architecture review filed the idea {}",
                    url(8)
                ),
            ),
            (
                prompt::ALREADY_FILED_LINE,
                format!(
                    "no Strong candidate: {} already covers the Architecture review's top recommendation, so it filed nothing",
                    url(8)
                ),
            ),
        ] {
            let repo = InMemory::default()
                .viewable(8, viewed(true, -3600, &["architecture", "needs-triage"]));

            let (ended, calls) = concluded(repo, &message(line));

            assert_eq!(ended.unwrap(), ending);
            assert_eq!(
                calls,
                [
                    step(LABELLING),
                    Call::View(8),
                    edit(
                        8,
                        &[],
                        &["architect-idea"],
                        &["architecture", "needs-triage", "architect-idea"],
                    ),
                ],
                "{line}"
            );
        }
    }

    #[test]
    fn an_idea_already_filed_and_triaged_goes_back_to_needs_triage_keeping_its_other_labels() {
        for (triaged, on, after) in [
            (
                &["ready-for-human", "architecture"][..],
                &["needs-triage", "architect-idea"][..],
                &[
                    "ready-for-human",
                    "architecture",
                    "needs-triage",
                    "architect-idea",
                ][..],
            ),
            (
                &["Architecture", "WONTFIX", "Architect-Idea"],
                &["needs-triage"],
                &["Architecture", "WONTFIX", "needs-triage", "architect-idea"],
            ),
            (
                &["needs-info"],
                &["needs-triage", "architect-idea"],
                &["needs-info", "needs-triage", "architect-idea"],
            ),
            (
                &[],
                &["needs-triage", "architect-idea"],
                &["needs-triage", "architect-idea"],
            ),
        ] {
            let repo = InMemory::default().viewable(8, viewed(true, -3600, triaged));

            let (ended, calls) = concluded(repo, &message(prompt::ALREADY_FILED_LINE));

            assert!(ended.is_ok(), "{triaged:?}: {ended:?}");
            assert_eq!(
                calls,
                [step(LABELLING), Call::View(8), edit(8, &[], on, after)],
                "{triaged:?}"
            );
        }
    }

    #[test]
    fn an_idea_that_cannot_be_viewed_fails_naming_it_ahead_of_the_cause() {
        let (ended, calls) = concluded(InMemory::default(), &message(prompt::IDEA_LINE));

        assert_eq!(
            ended.unwrap_err(),
            "could not label the Architect idea #8: gh: Could not resolve to an issue with the number of 8"
        );
        assert_eq!(calls, [step(LABELLING), Call::View(8)]);
    }

    #[test]
    fn an_idea_that_cannot_be_edited_fails_naming_it_ahead_of_the_cause() {
        let repo = InMemory::default()
            .viewable(8, viewed(true, 0, &["bug"]))
            .edit_failing(8);

        let (ended, calls) = concluded(repo, &message(prompt::ALREADY_FILED_LINE));

        assert_eq!(
            ended.unwrap_err(),
            "could not label the Architect idea #8: gh: could not edit #8"
        );
        assert_eq!(
            calls,
            [
                step(LABELLING),
                Call::View(8),
                edit(
                    8,
                    &[],
                    &["needs-triage", "architect-idea"],
                    &["bug", "needs-triage", "architect-idea"],
                ),
            ]
        );
    }

    #[test]
    fn an_interrupt_before_an_idea_is_viewed_makes_no_call() {
        let repo = InMemory::default()
            .viewable(8, viewed(true, 0, &[]))
            .interrupted();

        let (ended, calls) = concluded(repo, &message(prompt::IDEA_LINE));

        assert_eq!(ended.unwrap_err(), "interrupted");
        assert_eq!(calls, []);
    }

    #[test]
    fn a_final_message_without_the_line_as_asked_for_fails_with_no_call_made() {
        let repo = InMemory::default().viewable(8, viewed(true, 0, &["needs-triage"]));

        let (ended, calls) = concluded(repo, "Published the plan.");

        assert_eq!(
            ended.unwrap_err(),
            "the Architecture review ended without the final line its prompt asks for"
        );
        assert_eq!(calls, []);
    }

    #[test]
    fn no_final_message_fails_with_no_call_made() {
        let mut repo = InMemory::default();

        let ended = conclude(&mut repo, None, ORIGIN, started(), Outside::reserve);

        assert_eq!(
            ended.unwrap_err().to_string(),
            "the Architecture review ended without the final line its prompt asks for"
        );
        assert_eq!(repo.calls, []);
    }

    #[test]
    fn a_skipped_architect_run_records_its_reason_with_no_harness_check_start_pull_or_review() {
        for (repo, gates_read) in [
            (InMemory::default().issue(5, true, &["architect-plan"]), 1),
            (
                InMemory::default().issue(5, true, &["architect-idea", "needs-triage"]),
                2,
            ),
            (InMemory::default().ready(5, false), 3),
        ] {
            let mut repo = repo.reviewed(&message(prompt::PLAN_LINE));
            let widgets = widgets();
            let request = ArchitectRun {
                pull: true,
                ..request(&widgets)
            };
            let outcome = run_through(&mut repo, &request);
            let calls = repo.calls;

            let Outcome::Skipped(skipped) = outcome else {
                panic!("the Architect run was not skipped");
            };
            let mut expected: Vec<Call> = [PLANS, IDEAS, Call::ReadySearch]
                .into_iter()
                .take(gates_read)
                .collect();
            expected.push(Call::Skipped(skipped.to_string()));
            assert_eq!(calls, expected, "{skipped}");
        }
    }
}
