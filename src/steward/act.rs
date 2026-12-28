//! Carrying out what a steward tick's session asked for, on this machine.
//!
//! thirdshift, not the session, does each action on the allowed list, and
//! only after checks that don't depend on the session: its target is a row
//! or failure in this tick's fleet check, `ready-for-agent` goes back only
//! where a Claim took it off an issue that still passes the Trusted account
//! rules, and one failure is retried only so often. Each action reads its
//! state again just before it runs, and is skipped when it no longer
//! applies. An action that fails stops none of the others.
//!
//! A tick never publishes text on its own: an issue to file or a comment to
//! post is always held as a Steward question, with the exact `gh` command for
//! the Day shift, flagged where it would go outside the fleet. Anything refused stays a
//! proposal too, with the exact command where one is safe to run.
//! [`result::finish`] is what the Day shift is shown for each action: the
//! note, that command, and a retry question. No proposal's command carries
//! private Security text: one that would is shown without it.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};

use super::check::{Check, Section};
use super::output::{Action, Allowed, Output, Question};
use super::questions::{Current, Left};
use crate::config::UserConfig;
use crate::console::Started;
use crate::github::GitHub;
use crate::issue::{IssueUrl, Repo};
use crate::labels::{Label, READY_FOR_AGENT};
use crate::logs::Actor;
use crate::logs::start_notice::EarlyOutcome;
use crate::logs::status::StewardRow;

mod held;
mod private;
mod result;
pub(crate) mod retries;

use retries::Retries;

/// The factory label a tick may put on: `ready-for-agent`, back where a
/// Claim took it off.
const MAY_ADD: [Label; 1] = [READY_FOR_AGENT];
/// The factory label a tick may take off: `agent-failed`.
const MAY_REMOVE: [Label; 1] = [crate::claim::AGENT_FAILED];
const OWNER_WITHHELD_COMMAND: &str =
    "the owning machine withheld a command containing private Security text";

/// What carrying out one action came to.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(tag = "outcome", content = "detail", rename_all = "snake_case")]
pub(crate) enum Outcome {
    /// It was done; what it did.
    Done(String),
    /// It no longer applied when its state was read again; why.
    Skipped(String),
    /// It was tried and failed; the error.
    Failed(String),
    /// It was not done. `command` is the exact command for the Day shift,
    /// when one is safe to run; `refused` says why thirdshift didn't run an
    /// action on the allowed list.
    Proposed {
        command: Option<String>,
        refused: Option<String>,
    },
    /// The failure was retried too often, so it became this question.
    Asked(Question),
}

/// What a tick's actions may reach: this tick's facts, and the repositories
/// the fleet covers.
pub(crate) struct Reach {
    /// The Needs you rows, or none when the check couldn't read them.
    needs_you: Option<Vec<StewardRow>>,
    /// The open `agent-failed` issues.
    failed: Vec<IssueUrl>,
    /// The repositories the facts name, as lowercase `owner/repo`.
    repositories: BTreeSet<String>,
}

impl Reach {
    pub fn of(check: &Check) -> Self {
        Self::from_sections(&check.machine.needs_you, &check.agent_failed)
    }

    fn from_sections(
        needs_you: &Section<crate::logs::status::NeedsYou>,
        failed: &Section<Vec<crate::github::steward::FailedIssue>>,
    ) -> Self {
        let needs_you = match needs_you {
            Section::Read { facts } => Some(facts.rows.clone()),
            Section::Unread { .. } => None,
        };
        let failed: Vec<IssueUrl> = match failed {
            Section::Read { facts } => facts
                .iter()
                .filter_map(|issue| {
                    super::output::issue_reference(&format!(
                        "{}#{}",
                        issue.repository, issue.number
                    ))
                    .ok()
                })
                .collect(),
            Section::Unread { .. } => Vec::new(),
        };
        let mut repositories: BTreeSet<String> = failed
            .iter()
            .map(|issue| issue.repo_slug().to_lowercase())
            .collect();
        for row in needs_you.iter().flatten() {
            if let Some(repository) = &row.facts.repository {
                repositories.insert(repository.to_lowercase());
            }
        }
        Self {
            needs_you,
            failed,
            repositories,
        }
    }

    /// The Needs you row `selector` names.
    fn row(&self, selector: &str) -> Result<&StewardRow, String> {
        let rows = self
            .needs_you
            .as_ref()
            .ok_or("this tick couldn't read Needs you")?;
        rows.iter()
            .find(|row| row.selector == selector)
            .ok_or_else(|| format!("{selector} is not a Needs you row in this tick's fleet check"))
    }

    /// Whether `issue` is an `agent-failed` issue or a Needs you row's
    /// issue in this tick's facts.
    pub(super) fn names_issue(&self, issue: &IssueUrl) -> bool {
        self.failed.iter().any(|failed| same_issue(failed, issue))
            || self.needs_you.iter().flatten().any(|row| {
                row.facts
                    .issue
                    .as_deref()
                    .and_then(|url| IssueUrl::parse(url).ok())
                    .is_some_and(|row_issue| same_issue(&row_issue, issue))
            })
    }
}

/// The owning Console runs the same eligibility checks as a local tick.
pub(super) fn on_owner(config: &UserConfig, allowed: &Allowed, actor: Actor) -> Result<Outcome> {
    let (_, needs_you, _) = super::check::inbox(config);
    let github = GitHub::new();
    let failed = if matches!(allowed, Allowed::Label { .. }) {
        Section::of(super::check::agent_failed(&github, &config.steward))
    } else {
        Section::Read { facts: Vec::new() }
    };
    let mut steward = Steward {
        config,
        reach: Reach::from_sections(&needs_you, &failed),
        actor,
        fleet: super::fleet_directory(&crate::config::home()?),
        peers: &[],
        github,
        now: Local::now(),
    };
    let mut outcome = steward.allowed(allowed);
    if let Outcome::Proposed { command, .. } | Outcome::Asked(Question { command, .. }) =
        &mut outcome
        && command
            .as_deref()
            .is_some_and(|command| private::exposes(&config.logs_dir, command).is_some())
    {
        outcome = refused(None, OWNER_WITHHELD_COMMAND);
    }
    steward.record(&what(allowed, &outcome), &outcome);
    Ok(outcome)
}

fn same_issue(a: &IssueUrl, b: &IssueUrl) -> bool {
    a.identity() == b.identity()
}

/// The Command counts every action, even when two failures have the same
/// name or a proposal has no command the Day shift can run.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Summary {
    pub done: usize,
    pub skipped: usize,
    pub failed: usize,
    pub proposed: usize,
    pub questions: usize,
}

/// What this tick did and what it leaves for the next one.
pub(super) struct TickResult {
    pub output: Output,
    pub lines: Vec<String>,
    pub summary: Summary,
    proposals: Vec<String>,
    failures: Vec<String>,
}

impl TickResult {
    pub fn history(&self) -> Current<'_> {
        Current {
            questions: &self.output.questions,
            proposals: &self.proposals,
            failures: &self.failures,
        }
    }
}

/// The steward, carrying out one tick's actions.
pub(crate) struct Steward<'a> {
    config: &'a UserConfig,
    reach: Reach,
    actor: Actor,
    fleet: std::path::PathBuf,
    peers: &'a [super::fleet::Peer],
    github: GitHub,
    now: DateTime<Local>,
}

impl<'a> Steward<'a> {
    pub fn new(config: &'a UserConfig, check: &'a Check, fleet: std::path::PathBuf) -> Self {
        Self {
            config,
            reach: Reach::of(check),
            actor: Actor::steward(&crate::logs::steward_tick_name(&crate::logs::stamp())),
            fleet,
            peers: &check.machines,
            github: GitHub::new(),
            now: Local::now(),
        }
    }

    fn actor(&self) -> Actor {
        self.actor.clone()
    }

    /// Finish and record each action before deciding the next. Retry questions
    /// take their identity from the last completed tick.
    pub(super) fn carry_out(&mut self, mut output: Output, left: &Left) -> TickResult {
        let open: Vec<retries::OpenRetry<'_>> = left
            .open_questions()
            .map(|(id, text)| retries::OpenRetry { id, text })
            .collect();
        let logs_dir = &self.config.logs_dir;
        let mut summary = Summary::default();
        let mut lines = Vec::with_capacity(output.actions.len());
        let mut proposals = Vec::new();
        let mut failures = BTreeSet::new();
        for action in &output.actions {
            let one = self.carry_one(action, &open);
            lines.push(one.line());
            match &one.outcome {
                Outcome::Done(_) => summary.done += 1,
                Outcome::Skipped(_) => summary.skipped += 1,
                Outcome::Failed(_) => {
                    summary.failed += 1;
                    failures.insert(one.failure_name(logs_dir));
                }
                Outcome::Proposed { .. } => {
                    summary.proposed += 1;
                    if let Some(held) = one.held() {
                        // The held write owns its id and exact command, even
                        // if the session asked a question under the same id.
                        match output
                            .questions
                            .iter_mut()
                            .find(|asked| asked.id == held.id)
                        {
                            Some(asked) => *asked = held.clone(),
                            None => output.questions.push(held.clone()),
                        }
                    } else if let Some(command) = one.proposal() {
                        proposals.push(command.to_owned());
                    }
                }
                Outcome::Asked(retry) => {
                    if !output.questions.iter().any(|asked| asked.id == retry.id) {
                        output.questions.push(retry.clone());
                    }
                }
            }
        }
        for question in &mut output.questions {
            if let Some(why) = private::exposes(logs_dir, &question.question) {
                question.question = format!("Question text withheld because {why}");
            }
            if question
                .command
                .as_deref()
                .is_some_and(|command| private::exposes(logs_dir, command).is_some())
            {
                question.command = None;
            }
        }
        summary.questions = output.questions.len();
        TickResult {
            output,
            lines,
            summary,
            proposals,
            failures: failures.into_iter().collect(),
        }
    }

    fn carry_one(&mut self, action: &Action, open: &[retries::OpenRetry<'_>]) -> result::Carried {
        let config = self.config;
        let decide = || match action {
            Action::Proposal(proposal) => Outcome::Proposed {
                command: Some(proposal.command.clone()),
                refused: None,
            },
            Action::Unrecognised(unrecognised) => Outcome::Proposed {
                command: None,
                refused: Some(unrecognised.why.clone()),
            },
            Action::Allowed(allowed) => self.allowed(allowed),
            Action::Remote { machine, allowed } => {
                super::fleet::act(config, self.peers, &self.reach, machine, allowed)
            }
        };
        let one = result::finish(action, decide, &config.logs_dir, open);
        if matches!(action, Action::Allowed(_)) {
            self.record(&one.what, &one.outcome);
        }
        one
    }

    /// Name the steward, in this tick, as the one who asked, in this
    /// machine's Console log, for each action it tried.
    fn record(&self, what: &str, outcome: &Outcome) {
        let result = match outcome {
            Outcome::Done(done) => format!("done: {done}"),
            Outcome::Failed(error) => format!("failed: {error}"),
            Outcome::Skipped(_) | Outcome::Proposed { .. } | Outcome::Asked(_) => return,
        };
        if let Err(error) =
            crate::console::record_steward_action(&self.actor(), &format!("{what}: {result}"))
        {
            crate::progress::step(format_args!(
                "warning: could not add the steward's action to the Console log: {error:#}"
            ));
        }
    }

    fn allowed(&mut self, allowed: &Allowed) -> Outcome {
        let result = match allowed {
            Allowed::Retry { row, .. } => self.start(row, None),
            Allowed::Rerun { row, harness, .. } => self.start(row, Some(harness)),
            Allowed::Dismiss { row, .. } => self.dismiss(row),
            Allowed::Label {
                issue, add, remove, ..
            } => self.label(issue, add, remove),
            Allowed::File {
                repository,
                title,
                body,
                ..
            } => self.propose_file(repository, title, body),
            Allowed::Comment { issue, body, .. } => self.propose_comment(issue, body),
        };
        result.unwrap_or_else(|error| Outcome::Failed(one_line(&format!("{error:#}"))))
    }

    /// Start the failed Command `selector`'s Recovery again, or, with a
    /// `harness`, its issue on that Harness.
    fn start(&mut self, selector: &str, harness: Option<&str>) -> Result<Outcome> {
        if let Err(why) = self.reach.row(selector) {
            return Ok(refused(None, why));
        }
        let mut retries = Retries::locked(&self.fleet)?;
        let now = crate::logs::status::steward_rows(self.config)?;
        let row = match current_row(selector, &now.needs_you.rows) {
            Ok(row) => row,
            Err(skipped) => return Ok(skipped),
        };
        let Restart {
            repository,
            issue,
            args,
            command,
        } = match restart(row, harness)? {
            Ok(restart) => restart,
            Err(refused) => return Ok(refused),
        };
        if now.running.iter().any(|running| {
            running.selector == selector
                || issue.as_ref().is_some_and(|issue| {
                    running
                        .facts
                        .issue
                        .as_deref()
                        .and_then(|url| IssueUrl::parse(url).ok())
                        .is_some_and(|running| same_issue(issue, &running))
                })
        }) {
            return Ok(Outcome::Skipped(
                "a Command is already working on it".into(),
            ));
        }
        if let Some(issue) = &issue
            && !self.github.issue_is_open(issue)?
        {
            return Ok(Outcome::Skipped(format!("{} is closed", reference(issue))));
        }
        let failure = issue
            .as_ref()
            .map(|issue| issue.identity().to_string())
            .unwrap_or_else(|| selector.to_owned());
        if retries.exhausted(&failure, self.now) {
            return Ok(Outcome::Asked(
                retries.question(&failure, &command, self.now),
            ));
        }
        let Some(directory) = launch_directory(repository)? else {
            return Ok(refused(
                Some(command),
                format!("this machine knows no Launch directory for {repository}"),
            ));
        };
        let record_repo = match &issue {
            Some(issue) if args.first() == Some(&issue.url) => issue.repo(),
            _ => super::output::repository_reference(repository)?,
        };
        let started =
            crate::console::start_detached(&directory, &record_repo, &args, &self.actor(), None)?;
        retries.record(&failure, self.now)?;
        Ok(match started {
            Started::Command { name, .. } => {
                Outcome::Done(format!("started {name} with {command}"))
            }
            Started::Early { outcome, .. } => match outcome {
                EarlyOutcome::Started { process_id } => {
                    Outcome::Done(format!("started process {process_id} with {command}"))
                }
                EarlyOutcome::Skipped { reason } => {
                    Outcome::Skipped(format!("{command} was skipped: {reason}"))
                }
            },
        })
    }

    fn dismiss(&mut self, selector: &str) -> Result<Outcome> {
        use crate::logs::dismiss::{self, StewardBlock};

        if let Err(why) = self.reach.row(selector) {
            return Ok(refused(Some(dismiss_command(selector)), why));
        }
        let now = crate::logs::status::steward_rows(self.config)?;
        if let Err(skipped) = current_row(selector, &now.needs_you.rows) {
            return Ok(skipped);
        }
        match dismiss::request(
            selector,
            dismiss::Request {
                actor: self.actor(),
                undo: false,
            },
        ) {
            Ok(_) => Ok(Outcome::Done("dismissed".into())),
            Err(error) => match error.downcast::<StewardBlock>() {
                Ok(
                    block @ (StewardBlock::Unresolved(_)
                    | StewardBlock::Triage(_)
                    | StewardBlock::Finding(_)
                    | StewardBlock::Generated(_)),
                ) => Ok(refused(Some(dismiss_command(selector)), block.to_string())),
                Ok(block) => Ok(Outcome::Skipped(block.to_string())),
                Err(error) => Err(error),
            },
        }
    }

    fn label(&mut self, issue: &str, add: &[String], remove: &[String]) -> Result<Outcome> {
        let issue = super::output::issue_reference(issue)?;
        let factory = |names: &[String], allowed: &[Label], verb: &str| {
            names
                .iter()
                .map(|name| {
                    allowed
                        .iter()
                        .copied()
                        .find(|label| label.is_named(name))
                        .ok_or_else(|| format!("a tick doesn't {verb} {name}"))
                })
                .collect::<Result<Vec<Label>, String>>()
        };
        let line = label_command(&issue, add, remove);
        let command = Some(line.clone());
        let (on, off) = match (
            factory(add, &MAY_ADD, "put on"),
            factory(remove, &MAY_REMOVE, "take off"),
        ) {
            (Ok(on), Ok(off)) => (on, off),
            (Err(why), _) | (_, Err(why)) => return Ok(refused(command, why)),
        };
        if !self.reach.names_issue(&issue) {
            return Ok(refused(
                command,
                format!(
                    "{} is not an issue in this tick's fleet check",
                    reference(&issue)
                ),
            ));
        }
        let mut retries = Retries::locked(&self.fleet)?;
        let read = self.github.issue(&issue)?;
        if !read.is_open {
            return Ok(Outcome::Skipped(format!("{} is closed", reference(&issue))));
        }
        let edit = crate::labels::Edit::of(&issue, read.labels.clone(), &off, &on);
        let puts_on: Vec<Label> = on
            .iter()
            .copied()
            .filter(|label| edit.puts_on(*label))
            .collect();
        let takes_off: Vec<Label> = off
            .iter()
            .copied()
            .filter(|label| edit.takes_off(*label))
            .collect();
        if puts_on.is_empty() && takes_off.is_empty() {
            return Ok(Outcome::Skipped("its labels are already so".into()));
        }
        let failure = issue.identity().to_string();
        let readies = puts_on.contains(&READY_FOR_AGENT);
        if readies {
            if let Some(why) = self.ready_refusal(&issue, &read.labels)? {
                return Ok(refused(command, why));
            }
            if retries.exhausted(&failure, self.now) {
                return Ok(Outcome::Asked(retries.question(&failure, &line, self.now)));
            }
        }
        edit.apply(&self.github)?;
        if readies {
            retries.record(&failure, self.now)?;
        }
        let change = change(
            puts_on.iter().map(|label| label.name()),
            takes_off.iter().map(|label| label.name()),
        );
        crate::logs::activity_for(
            &issue.repo(),
            format_args!("#{} labels {change} {}", issue.number, self.actor()),
        );
        Ok(Outcome::Done(format!("labelled {change}")))
    }

    /// Why `ready-for-agent` must not go back on `issue`, with `labels`, if
    /// it must not: only where its last Claim took it off, on an issue that
    /// still passes the Trusted account rules and is no Security finding or
    /// fix.
    fn ready_refusal(
        &self,
        issue: &IssueUrl,
        labels: &crate::labels::Labels,
    ) -> Result<Option<String>> {
        if is_security(labels) {
            return Ok(Some(
                "it is a Security finding or fix, which waits for the Day shift".into(),
            ));
        }
        if labels.has(crate::claim::IN_PROGRESS) {
            return Ok(Some("a Claim is on it".into()));
        }
        if !self.github.claim_took_ready_label(issue)? {
            return Ok(Some("no Claim took ready-for-agent off it".into()));
        }
        let Some(author) = crate::trust::IssueAuthor::authorize(&self.github, issue, &[])? else {
            return Ok(Some("its author is not a Trusted account".into()));
        };
        Ok(author
            .ready_trust(&self.github, false)?
            .map(|untrusted| format!("it fails the Trusted account rules: {untrusted}")))
    }

    /// The issue the session wants filed, held for the Day shift: never
    /// filed by a tick. Its command files it at `needs-triage`, and is
    /// flagged where the fleet doesn't cover its repository. One whose title
    /// an open issue has is skipped, flagged or not, so a held write leaves
    /// once the Day shift runs it; a flagged one whose repository can't be
    /// read stays flagged.
    fn propose_file(&mut self, repository: &str, title: &str, body: &str) -> Result<Outcome> {
        let repo = super::output::repository_reference(repository)?;
        let command = file_command(&repo, title, body);
        let flagged = self.uncovered(&repo)?;
        match self.github.open_issue_titled(&repo.slug(), title) {
            Ok(Some(url)) => return Ok(Outcome::Skipped(format!("{url} is open with this title"))),
            Ok(None) => {}
            Err(error) if flagged.is_none() => return Err(error),
            Err(_) => {}
        }
        Ok(hold(command, flagged))
    }

    /// The comment the session wants posted, held for the Day shift: never
    /// posted by a tick. Its command is flagged where the issue is outside
    /// this tick's facts or the fleet. A Security finding or fix gets no
    /// comment command, and one on a closed issue, or that the issue already
    /// has, is skipped, flagged or not, so a held write leaves once the Day
    /// shift runs it; a flagged one whose issue can't be read stays flagged.
    fn propose_comment(&mut self, issue: &str, body: &str) -> Result<Outcome> {
        let issue = super::output::issue_reference(issue)?;
        let command = comment_command(&issue, body);
        let flagged = if self.reach.names_issue(&issue) {
            self.uncovered(&issue.repo())?
        } else {
            Some(format!(
                "{} is not an issue in this tick's fleet check",
                reference(&issue)
            ))
        };
        let read = match self.github.issue(&issue) {
            Ok(read) => read,
            Err(error) if flagged.is_none() => return Err(error),
            Err(_) => return Ok(hold(command, flagged)),
        };
        if is_security(&read.labels) {
            return Ok(refused(
                None,
                "it is a Security finding or fix, whose text stays private",
            ));
        }
        if !read.is_open {
            return Ok(Outcome::Skipped(format!("{} is closed", reference(&issue))));
        }
        match self.github.has_comment(&issue, &generated(body)) {
            Ok(true) => {
                return Ok(Outcome::Skipped(format!(
                    "{} already has this comment",
                    reference(&issue)
                )));
            }
            Ok(false) => {}
            Err(error) if flagged.is_none() => return Err(error),
            Err(_) => {}
        }
        Ok(hold(command, flagged))
    }

    /// Why the fleet doesn't cover `repo`, if it doesn't: its owner must be
    /// one `steward.owners` names, and this machine must run it or this
    /// tick's facts name it.
    fn uncovered(&self, repo: &Repo) -> Result<Option<String>> {
        let slug = repo.slug();
        if !self
            .config
            .steward
            .owners
            .iter()
            .any(|owner| owner.eq_ignore_ascii_case(&repo.owner))
        {
            return Ok(Some(format!(
                "{} is not an owner steward.owners names",
                repo.owner
            )));
        }
        if self.reach.repositories.contains(&slug.to_lowercase())
            || launch_directory(&slug)?.is_some()
        {
            return Ok(None);
        }
        Ok(Some(format!("the fleet doesn't cover {slug}")))
    }
}

/// The Recovery command of a failed Command, as words after `thirdshift`.
struct RecoveryArgs {
    words: Vec<String>,
    /// The issue of an Issue URL run, if it is one.
    issue: Option<IssueUrl>,
    flags: crate::asks::Flags,
}

/// `command` as a Recovery a tick may start: a Ticket run, Spec run, Review
/// run, Fix run, Security run or Custom process, never any other command.
#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a tick may start only the Runs listed; any other command, including one added later, is refused"
)]
fn recovery_args(command: &str) -> Result<RecoveryArgs> {
    let words = shlex::split(command).context("its Recovery command can't be read")?;
    let Some(("thirdshift", words)) = words
        .split_first()
        .map(|(first, rest)| (first.as_str(), rest))
    else {
        bail!("its Recovery command is not a thirdshift command");
    };
    let words = words.to_vec();
    let parsed = crate::args::parse(&words).context("its Recovery command can't be read")?;
    use crate::args::Command;
    let (issue, flags) = match parsed {
        Command::Run(run) => {
            let crate::issue::IssueInput::Url(issue) = run.issue else {
                bail!("its Recovery command names no Issue URL");
            };
            if run.given.is_some() {
                bail!("its Recovery command is a child Run's");
            }
            (Some(issue), run.flags)
        }
        Command::Review(_) | Command::Fix(_) | Command::Secure(_) => {
            (None, crate::asks::Flags::default())
        }
        Command::Process(crate::args::ProcessAction::Run(_)) => {
            (None, crate::asks::Flags::default())
        }
        _ => bail!("its Recovery command starts no Run a tick may start"),
    };
    Ok(RecoveryArgs {
        words,
        issue,
        flags,
    })
}

/// The words that start `issue` again with `flags`, on `harness` with its
/// own Model and Effort.
fn on_harness(issue: &IssueUrl, flags: crate::asks::Flags, harness: &str) -> Vec<String> {
    let flags = crate::asks::Flags {
        harness: crate::harness::Asked {
            harness: crate::harness::Harness::named(harness),
            model_and_effort: crate::harness::ModelAndEffort::default(),
        },
        ..flags
    };
    let mut words = vec![issue.url.clone()];
    crate::args::public_flag_words(&flags, &mut words);
    words
}

/// The command line that runs thirdshift with `words`.
fn thirdshift(words: &[String]) -> String {
    format!(
        "thirdshift {}",
        shlex::try_join(words.iter().map(String::as_str)).unwrap_or_default()
    )
}

/// A write's `command` held for the Day shift, `flagged` with why where it
/// would go outside the fleet.
fn hold(command: String, flagged: Option<String>) -> Outcome {
    Outcome::Proposed {
        command: Some(command),
        refused: flagged,
    }
}

pub(super) fn refused(command: Option<String>, why: impl Into<String>) -> Outcome {
    Outcome::Proposed {
        command,
        refused: Some(why.into()),
    }
}

/// An action in a few words, for its line. A proposed issue refused with no
/// command, as one quoting private text is, shows no title.
fn what(allowed: &Allowed, outcome: &Outcome) -> String {
    match allowed {
        Allowed::Retry { row, .. } => format!("retry {row}"),
        Allowed::Rerun { row, harness, .. } => format!("rerun {row} on {harness}"),
        Allowed::Dismiss { row, .. } => format!("dismiss {row}"),
        Allowed::Label {
            issue, add, remove, ..
        } => format!(
            "label {issue} {}",
            change(
                add.iter().map(String::as_str),
                remove.iter().map(String::as_str)
            )
        ),
        Allowed::File { repository, .. }
            if matches!(outcome, Outcome::Proposed { command: None, .. }) =>
        {
            format!("file {repository}")
        }
        Allowed::File {
            repository, title, ..
        } => format!("file {repository}: {title}"),
        Allowed::Comment { issue, .. } => format!("comment on {issue}"),
    }
}

/// A label change as `+added -removed`.
fn change<'a>(add: impl Iterator<Item = &'a str>, remove: impl Iterator<Item = &'a str>) -> String {
    add.map(|label| format!("+{label}"))
        .chain(remove.map(|label| format!("-{label}")))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The row as it appears just before the action, or why the action was skipped.
fn current_row<'a>(selector: &str, rows: &'a [StewardRow]) -> Result<&'a StewardRow, Outcome> {
    rows.iter()
        .find(|row| row.selector == selector)
        .ok_or_else(|| Outcome::Skipped(format!("{selector} is no longer in Needs you")))
}

/// What starting a failed Needs you row again runs: its Recovery command,
/// or with a `harness`, its issue on that Harness.
struct Restart<'a> {
    repository: &'a str,
    issue: Option<IssueUrl>,
    args: Vec<String>,
    /// `args` as one `thirdshift` command line.
    command: String,
}

/// What starting `row` again runs, or why it is refused, from the row's
/// own facts alone: a failed Command of this account's own record, in a
/// repository, whose Recovery or issue gives the command to run.
fn restart<'a>(row: &'a StewardRow, harness: Option<&str>) -> Result<Result<Restart<'a>, Outcome>> {
    let facts = &row.facts;
    if !facts.own_record {
        return Ok(Err(refused(
            None,
            "it has no Command record of this account",
        )));
    }
    let Some(repository) = facts.repository.as_deref() else {
        return Ok(Err(refused(None, "it belongs to no repository")));
    };
    let issue = facts.issue.as_deref().map(IssueUrl::parse).transpose()?;
    let recovery = facts.recovery.as_deref().map(recovery_args);
    let args = match (harness, &recovery, &issue) {
        (None, Some(Ok(args)), _) => args.words.clone(),
        (None, Some(Err(why)), _) => {
            return Ok(Err(refused(facts.recovery.clone(), format!("{why:#}"))));
        }
        (None, None, _) => return Ok(Err(refused(None, "it has no Recovery command"))),
        (Some(_), _, None) => return Ok(Err(refused(None, "it worked on no issue"))),
        (Some(harness), recovery, Some(issue)) => {
            let flags = match recovery {
                Some(Ok(RecoveryArgs {
                    issue: Some(recovered),
                    flags,
                    ..
                })) if same_issue(recovered, issue) => flags.clone(),
                _ => crate::asks::Flags::default(),
            };
            let words = on_harness(issue, flags, harness);
            if facts.harness.as_deref() == Some(harness) {
                return Ok(Err(refused(
                    Some(thirdshift(&words)),
                    format!("it ran on {harness} already; retry it instead"),
                )));
            }
            words
        }
    };
    let command = thirdshift(&args);
    if let (
        Some(Ok(RecoveryArgs {
            issue: Some(recovered),
            ..
        })),
        Some(issue),
    ) = (&recovery, &issue)
        && !same_issue(recovered, issue)
    {
        return Ok(Err(refused(
            Some(command),
            "its Recovery command names another issue",
        )));
    }
    if !row.failed {
        return Ok(Err(refused(Some(command), "it is not a failed Command")));
    }
    Ok(Ok(Restart {
        repository,
        issue,
        args,
        command,
    }))
}

/// This machine's Launch directory for `repository`, an `owner/repo`.
fn launch_directory(repository: &str) -> Result<Option<crate::launch_directories::Directory>> {
    Ok(crate::launch_directories::load()?
        .directories
        .into_iter()
        .find(|directory| directory.repository.eq_ignore_ascii_case(repository)))
}

/// Whether `labels` mark a Security finding or fix, whose text stays private
/// and which waits for the Day shift.
fn is_security(labels: &crate::labels::Labels) -> bool {
    labels.names().any(crate::github::is_security_finding_label)
        || labels.has(crate::security::fixing::SECURITY_FIX)
}

fn reference(issue: &IssueUrl) -> String {
    format!("{}#{}", issue.repo_slug(), issue.number)
}

fn dismiss_command(selector: &str) -> String {
    format!("thirdshift dismiss {}", quote(selector))
}

fn label_command(issue: &IssueUrl, add: &[String], remove: &[String]) -> String {
    let mut words = vec![
        "gh".to_owned(),
        "issue".into(),
        "edit".into(),
        issue.number.to_string(),
        "--repo".into(),
        quote(&issue.repo_slug()),
    ];
    for label in add {
        words.extend(["--add-label".into(), quote(label)]);
    }
    for label in remove {
        words.extend(["--remove-label".into(), quote(label)]);
    }
    words.join(" ")
}

fn file_command(repo: &Repo, title: &str, body: &str) -> String {
    format!(
        "gh issue create --repo {} --label needs-triage --title {} --body {}",
        quote(&repo.slug()),
        quote(title),
        quote_text(&generated(body))
    )
}

fn comment_command(issue: &IssueUrl, body: &str) -> String {
    format!(
        "gh issue comment {} --repo {} --body {}",
        issue.number,
        quote(&issue.repo_slug()),
        quote_text(&generated(body))
    )
}

/// `body`, marked as written by AI in a steward tick. The mark names no
/// tick, so a proposal's command stays the same while it still applies.
fn generated(body: &str) -> String {
    format!("> *This was generated by AI during a thirdshift steward tick.*\n\n{body}")
}

/// `text` as one shell word on one line, so a proposal's command can be
/// copied from its line and run as it is: quoted as [`quote`] does, or, when
/// it holds a line break or other control character, as a Bash `$'…'`
/// string with each escaped.
fn quote_text(text: &str) -> String {
    let breaks =
        |character: char| character.is_control() || matches!(character, '\u{2028}' | '\u{2029}');
    if !text.chars().any(breaks) {
        return quote(text);
    }
    let mut quoted = String::from("$'");
    for character in text.chars() {
        match character {
            '\\' => quoted.push_str("\\\\"),
            '\'' => quoted.push_str("\\'"),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            '\0' => {}
            character if breaks(character) => {
                quoted.push_str(&format!("\\u{:04x}", u32::from(character)));
            }
            character => quoted.push(character),
        }
    }
    quoted.push('\'');
    quoted
}

fn quote(word: &str) -> String {
    shlex::try_quote(word)
        .map(|quoted| quoted.into_owned())
        .unwrap_or_else(|_| format!("'{}'", word.replace('\0', "").replace('\'', r"'\''")))
}

/// `text` on one line, for a Command log or note line.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_run_command_may_be_started_as_a_recovery() {
        let run = recovery_args(
            "thirdshift https://github.com/acme/widgets/issues/12 merge harness codex",
        )
        .unwrap();
        assert_eq!(
            run.issue.unwrap().url,
            "https://github.com/acme/widgets/issues/12"
        );
        assert_eq!(run.words[0], "https://github.com/acme/widgets/issues/12");
        for command in [
            "thirdshift console token create x",
            "thirdshift dismiss pickup-20261215T100000-0500",
            "rm -rf ~ && thirdshift https://github.com/acme/widgets/issues/12",
            "thirdshift config steward.owners '[]'",
            "thirdshift 'unterminated",
        ] {
            assert!(recovery_args(command).is_err(), "{command}");
        }
    }

    fn failed_row(own_record: bool) -> StewardRow {
        StewardRow {
            selector: "/logs/acme/widgets/commands/issue/12-fixture.command.json::run-12".into(),
            line: "Ticket run acme/widgets#12 Issue 12 · Failed".into(),
            facts: crate::logs::status::RowFacts {
                own_record,
                repository: Some("acme/widgets".into()),
                issue: Some("https://github.com/acme/widgets/issues/12".into()),
                harness: Some("codex".into()),
                recovery: Some("thirdshift https://github.com/acme/widgets/issues/12".into()),
            },
            failed: true,
        }
    }

    #[test]
    fn only_a_failure_of_this_accounts_own_record_may_start_its_recovery() {
        let own = failed_row(true);
        let Ok(retry) = restart(&own, None).unwrap() else {
            panic!("this account's failure has a Recovery");
        };
        assert_eq!(retry.repository, "acme/widgets");
        assert_eq!(
            retry.command,
            "thirdshift https://github.com/acme/widgets/issues/12"
        );
        let Ok(rerun) = restart(&own, Some("claude")).unwrap() else {
            panic!("this account's failure can run on another Harness");
        };
        assert!(
            rerun.command.contains("harness claude"),
            "{}",
            rerun.command
        );

        let other = failed_row(false);
        for harness in [None, Some("claude")] {
            let Err(Outcome::Proposed { command, refused }) = restart(&other, harness).unwrap()
            else {
                panic!("an Other-account failure is refused");
            };
            assert_eq!(command, None);
            assert_eq!(
                refused.as_deref(),
                Some("it has no Command record of this account")
            );
        }
    }

    #[test]
    fn a_rerun_keeps_the_recovery_flags_but_names_its_own_harness() {
        let recovery = recovery_args(
            "thirdshift https://github.com/acme/widgets/issues/12 no-merge harness codex model gpt-5",
        )
        .unwrap();
        let issue = recovery.issue.clone().unwrap();
        let words = on_harness(&issue, recovery.flags, "claude");
        let line = words.join(" ");
        assert!(line.contains("harness claude"), "{line}");
        assert!(!line.contains("codex") && !line.contains("gpt-5"), "{line}");
        assert!(line.contains("no-merge"), "{line}");
    }
}
