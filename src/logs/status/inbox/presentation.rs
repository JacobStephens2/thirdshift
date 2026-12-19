//! Prepare local observations and admitted Fleet rows for one Console presenter.

use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Local};

use super::super::generated::{self, Facts};
use super::super::rows::{ConsoleCommand, Generated, Source, identity, missed_ticks_summary};
use super::{Row, TicketProgress, Timing, bind_subject_link, command_release_link, elapsed};
use crate::logs::command_record::{Issue, TicketRecord, TicketState};
use crate::logs::dismiss::{Action, DismissalView};
use crate::logs::github::{Kept, PullRequestChecks};
use crate::logs::reading::{
    Command, CurrentStage, Group, Health, InboxItem, Observation, RowOrder, path_selector,
};
use crate::security::RecordedFinding;

/// The display fields shared by recorded Commands and checked wire rows.
struct CommandFacts<'a> {
    /// None for a Command that belongs to the machine.
    repository: Option<&'a str>,
    account: Option<&'a str>,
    kind: &'a str,
    name: &'a str,
    issue: Option<&'a Issue>,
    architecture_review_issue: Option<&'a Issue>,
    started_at: &'a str,
    ended_at: Option<&'a str>,
    recorded_finish: Option<&'a str>,
    state: &'a str,
    outcome: Option<&'a str>,
    pull_request: Option<&'a str>,
    release_url: Option<&'a str>,
    base_branch: Option<&'a str>,
    harness: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    stage: Option<&'a CurrentStage>,
    health: Option<&'a Health>,
    waiting_for: &'a [String],
    resume_command: Option<&'a str>,
    process: Option<&'a str>,
    tickets: &'a [TicketRecord],
    findings: &'a [RecordedFinding],
}

struct State<'a> {
    word: &'a str,
    order: RowOrder,
    count: usize,
    cause: Option<&'a str>,
    left: String,
    can_dismiss: bool,
}

impl<'a> State<'a> {
    fn evaluated(item: &'a InboxItem<'_>) -> Self {
        Self {
            word: item.state_word(),
            order: item.order(),
            count: item.count,
            cause: item.cause(),
            left: departure_line(item.dismissal.as_ref(), item.left_line()),
            can_dismiss: Action::for_row(item) == Some(Action::Dismiss),
        }
    }

    fn ungrouped(word: &'a str, occurred: &str, cause: Option<&'a str>) -> Self {
        Self {
            word,
            order: Group::History.row_order(None, Some(occurred)),
            count: 1,
            cause,
            left: String::new(),
            can_dismiss: false,
        }
    }
}

enum Subject<'a> {
    Recorded,
    Done,
    NeedsYou,
    Ready {
        title: Option<&'a str>,
        checks: &'a PullRequestChecks,
        prefer_release: bool,
    },
}

struct PreparedRow<'a> {
    command: CommandFacts<'a>,
    state: State<'a>,
    subject: Subject<'a>,
    stale_github: bool,
    remote_stop: bool,
    remote_undo: bool,
    generated: Option<GeneratedDisplay<'a>>,
    release_command: Option<&'a str>,
    id: String,
    selector: String,
    selector_label: String,
    log_growth: String,
    logs_url: String,
    sessions: Vec<PathBuf>,
    dispatched: Vec<PreparedRow<'a>>,
    children: Vec<PreparedRow<'a>>,
}

/// What a row no Command backs shows instead of a Command's facts, from
/// either the owning machine's typed row or a checked Fleet row.
#[derive(Clone, Copy)]
enum GeneratedDisplay<'a> {
    Reservation {
        reference: &'a str,
        blocking: &'a str,
        owner_description: &'a str,
    },
    Question {
        id: &'a str,
        text: &'a str,
        command: Option<&'a str>,
        answer_in: Option<&'a str>,
    },
    MissedTicks {
        schedule: &'a str,
        last_tick: Option<&'a str>,
    },
}

impl<'a> GeneratedDisplay<'a> {
    fn checked(generated: &'a Generated) -> Self {
        match generated {
            Generated::Reservation(reservation) => Self::Reservation {
                reference: &reservation.reference,
                blocking: &reservation.blocking,
                owner_description: &reservation.owner_description,
            },
            Generated::Question(question) => Self::Question {
                id: &question.id,
                text: &question.text,
                command: question.command.as_deref(),
                answer_in: question.answer_in.as_deref(),
            },
            Generated::MissedTicks(missed) => Self::MissedTicks {
                schedule: &missed.schedule,
                last_tick: missed.last_tick.as_deref(),
            },
        }
    }

    fn local(facts: &'a Facts) -> Self {
        match facts {
            Facts::Reservation(reservation, _) => Self::Reservation {
                reference: &reservation.observation.reference,
                blocking: &reservation.blocking,
                owner_description: &reservation.owner_description,
            },
            Facts::Question(question, _) => Self::Question {
                id: &question.id,
                text: &question.text,
                command: question.command.as_deref(),
                answer_in: question.answer_in.as_deref(),
            },
            Facts::MissedTicks(missed) => Self::MissedTicks {
                schedule: &missed.schedule,
                last_tick: missed.last_tick.as_deref(),
            },
        }
    }
}

impl<'a> PreparedRow<'a> {
    fn subject_issue(&self) -> Option<&'a Issue> {
        let facts = &self.command;
        if facts.kind != "Architect run" || !matches!(self.subject, Subject::Done) {
            return facts.issue;
        }
        // Older records have only the issue on the Architect run's direct dispatch.
        let dispatched_issues = self
            .dispatched
            .iter()
            .filter(|child| {
                matches!(child.command.kind, "Run" | "Spec run")
                    && child
                        .command
                        .repository
                        .zip(facts.repository)
                        .is_some_and(|(child, outer)| child.eq_ignore_ascii_case(outer))
            })
            .filter_map(|child| child.command.issue);
        facts
            .architecture_review_issue
            .into_iter()
            .chain(dispatched_issues)
            .find(|issue| {
                facts.repository.is_some_and(|repository| {
                    super::super::target::recorded_issue_url_matches(issue, repository)
                })
            })
    }
}

/// The owning machine's evaluated decisions and kept answer for one local row.
#[derive(Clone, Copy)]
pub(super) struct Evaluated<'a> {
    pub item: &'a InboxItem<'a>,
    pub kept: &'a Kept,
    pub stale_github: bool,
}

impl Evaluated<'_> {
    pub(super) fn present(self, now: DateTime<Local>, root: &Path) -> Result<Row> {
        present_local(self.item.command, Some(self), now, root)
    }
}

pub(super) fn archived(
    observation: Observation<'_>,
    now: DateTime<Local>,
    root: &Path,
) -> Result<Row> {
    present_local(observation, None, now, root)
}

fn present_local(
    observation: Observation<'_>,
    evaluated: Option<Evaluated<'_>>,
    now: DateTime<Local>,
    root: &Path,
) -> Result<Row> {
    match observation {
        Observation::Record(command) => Ok(present(prepare_local(command, evaluated, root)?, now)),
        Observation::History(command) => legacy(command, evaluated.map(|row| row.item), now, root),
    }
}

fn prepare_local<'a>(
    command: &'a Command,
    evaluated: Option<Evaluated<'a>>,
    root: &Path,
) -> Result<PreparedRow<'a>> {
    let record = &command.record;
    let observation = Observation::Record(command);
    let selector = observation.selector().unwrap_or_default();
    let (log_length, session_length) = command.activity_lengths();
    let (subject, stale_github) = match evaluated {
        Some(Evaluated {
            item,
            kept,
            stale_github,
        }) if item.group == Group::ReadyForReview
            && record
                .pull_request
                .as_deref()
                .is_some_and(|url| !url.is_empty()) =>
        {
            let title = super::super::target::preferred_pr_title(
                record
                    .pull_request
                    .as_deref()
                    .and_then(|url| kept.pull_request(&observation.github_selector()?, url))
                    .and_then(|pr| pr.title.as_deref()),
                record.pull_request_title.as_deref(),
            );
            (
                Subject::Ready {
                    title,
                    checks: &item.github.checks,
                    prefer_release: false,
                },
                stale_github,
            )
        }
        Some(Evaluated { item, .. }) if item.group == Group::NeedsYou => (Subject::NeedsYou, false),
        Some(Evaluated { item, .. }) if item.group == Group::Done => (Subject::Done, false),
        _ => (Subject::Recorded, false),
    };
    let state = evaluated.map_or_else(
        || {
            State::ungrouped(
                command.state,
                record.ended_at.as_deref().unwrap_or(&record.started_at),
                record.cause.as_deref(),
            )
        },
        |row| State::evaluated(row.item),
    );
    Ok(PreparedRow {
        command: CommandFacts {
            repository: record.repository.as_deref(),
            account: command.account.as_deref(),
            kind: &record.kind,
            name: &record.name,
            issue: record.issue.as_ref(),
            architecture_review_issue: record.architecture_review_issue.as_ref(),
            started_at: &record.started_at,
            ended_at: record.ended_at.as_deref(),
            recorded_finish: record
                .ended_at
                .as_deref()
                .filter(|_| !record.end_time_estimated),
            state: command.state,
            outcome: record.outcome.as_deref(),
            pull_request: record.pull_request.as_deref(),
            release_url: record.release_url.as_deref(),
            base_branch: record.base_branch.as_deref(),
            harness: Some(&record.harness),
            model: record.model.as_deref(),
            effort: record.effort.as_deref(),
            stage: command.stage.as_ref(),
            health: command.health.as_ref(),
            waiting_for: &record.waiting_for,
            resume_command: record.resume_command.as_deref(),
            process: record.process_label(),
            tickets: &record.tickets,
            findings: &record.security_findings,
        },
        state,
        subject,
        stale_github,
        remote_stop: command.account.is_none()
            && command.state == "live"
            && record.parent_record.is_none(),
        remote_undo: false,
        generated: None,
        release_command: None,
        // Dispatched Runs share their Pass's path, so include the immutable
        // Command facts that distinguish them.
        id: identity(&format!(
            "{}\0{}\0{}\0{}\0{}",
            path_selector(&command.record_path),
            record.kind,
            record.name,
            record.issue.as_ref().map_or("", |issue| issue.url.as_str()),
            record.started_at
        )),
        selector,
        selector_label: command.selector_label(),
        log_growth: format!("{log_length}:{session_length}"),
        logs_url: super::logs_url(&command.record_path, root, command.account.as_deref()),
        sessions: observation.sessions()?,
        dispatched: command
            .dispatched
            .iter()
            .map(|child| prepare_local(child, None, root))
            .collect::<Result<_>>()?,
        children: command
            .children
            .iter()
            .map(|child| prepare_local(child, None, root))
            .collect::<Result<_>>()?,
    })
}

fn legacy(
    command: &crate::logs::reading::HistoricalCommand,
    evaluated: Option<&InboxItem<'_>>,
    now: DateTime<Local>,
    root: &Path,
) -> Result<Row> {
    let state = evaluated.map_or_else(
        || {
            State::ungrouped(
                command.state,
                command.ended_at.as_deref().unwrap_or(&command.started_at),
                None,
            )
        },
        State::evaluated,
    );
    let (subject, title) = super::subject(
        Some(&command.repository),
        &command.kind,
        command.issue.as_ref(),
        None,
    );
    let mut row = Row {
        repository: Some(command.repository.clone()),
        order: state.order,
        machine: String::new(),
        console: String::new(),
        stale: false,
        account: command.account.clone(),
        id: identity(&match &command.account {
            Some(account) => format!(
                "history:{account}:{}:{}:{}",
                command.repository, command.kind, command.started_at
            ),
            None => format!(
                "history:{}:{}:{}",
                command.repository, command.kind, command.started_at
            ),
        }),
        started_ms: super::timestamp(&command.started_at),
        occurred_ms: super::timestamp(command.ended_at.as_deref().unwrap_or(&command.started_at)),
        live: false,
        logging: false,
        slow: false,
        log_growth: String::new(),
        selector: Observation::History(command).selector().unwrap_or_default(),
        selector_label: String::new(),
        can_dismiss: state.can_dismiss,
        remote_stop: false,
        remote_undo: false,
        logs_url: command
            .command_log
            .as_ref()
            .map(|path| super::logs_url(path, root, command.account.as_deref()))
            .unwrap_or_else(|| "/?page=logs".into()),
        subject,
        subject_url: super::issue_url(command.issue.as_ref()),
        target_pr: None,
        base_branch: None,
        release_link: None,
        title,
        command_kind: crate::logs::display_name(&command.kind).to_owned(),
        state: state.word.into(),
        now_line: command
            .outcome
            .clone()
            .unwrap_or_else(|| "unknown outcome".into()),
        timing: Timing::new(false, &command.started_at, command.ended_at.as_deref(), now),
        count: state.count,
        cause: state.cause.unwrap_or_default().into(),
        resume_command: None,
        fix_command: None,
        release_command: None,
        proposed_command: None,
        generated: false,
        left: state.left,
        harness: String::new(),
        pull_request: String::new(),
        pr_checks: None,
        stale_github: false,
        ticket_progress: None,
        tickets: Vec::new(),
        children: Vec::new(),
        findings: Vec::new(),
        sessions: Observation::History(command).sessions()?,
    };
    bind_subject_link(&mut row);
    Ok(row)
}

pub(super) fn checked(
    command: ConsoleCommand<'_>,
    stale_github: bool,
    now: DateTime<Local>,
) -> Row {
    present(prepare_checked(command, stale_github), now)
}

fn prepare_checked(command: ConsoleCommand<'_>, stale_github: bool) -> PreparedRow<'_> {
    let checked = command.facts;
    let fields = &checked.fields;
    let summary = &fields.summary;
    let waiting_for_dismissal = checked.waiting_for_dismissal();
    let subject = if checked.named_group == Some(Group::ReadyForReview) {
        Subject::Ready {
            title: command.ready_title(),
            checks: &fields.github_checks,
            prefer_release: true,
        }
    } else if checked.group == Some(Group::NeedsYou) {
        Subject::NeedsYou
    } else if checked.named_group == Some(Group::Done) {
        Subject::Done
    } else {
        Subject::Recorded
    };
    PreparedRow {
        command: CommandFacts {
            repository: summary.repository.as_deref(),
            account: summary.account.as_deref(),
            kind: &summary.kind,
            name: if command.source() == Source::Record {
                &fields.name
            } else {
                &summary.kind
            },
            issue: summary.issue.as_ref(),
            architecture_review_issue: fields.architecture_review_issue.as_ref(),
            started_at: &summary.started_at,
            ended_at: summary.ended_at.as_deref(),
            recorded_finish: checked.recorded_finish(),
            state: &fields.state,
            outcome: summary.outcome.as_deref(),
            pull_request: fields.pull_request.as_deref(),
            release_url: fields.release_url.as_deref(),
            base_branch: fields.base_branch.as_deref(),
            harness: fields.harness.as_deref(),
            model: fields.model.as_deref(),
            effort: fields.effort.as_deref(),
            stage: fields.stage.as_ref(),
            health: fields.health.as_ref(),
            waiting_for: &fields.waiting_for,
            resume_command: fields.resume_command.as_deref(),
            process: (summary.kind == "Process")
                .then(|| fields.process_name.as_deref().unwrap_or(&fields.name)),
            tickets: &fields.tickets,
            findings: &fields.security_findings,
        },
        state: State {
            word: checked.group.map_or(fields.state.as_str(), |group| {
                group.state_word(checked.needs_you_kind, checked.stopping, &fields.state)
            }),
            order: checked.order,
            count: checked.count,
            cause: fields.cause.as_deref(),
            left: departure_line(
                fields.dismissal.as_ref(),
                fields.departure.as_ref().map(|departure| departure.line()),
            ),
            can_dismiss: summary.account.is_none()
                && matches!(
                    command.source(),
                    Source::Record | Source::Reservation | Source::Question
                )
                && waiting_for_dismissal
                && command.collapsed_are_owned_records(),
        },
        subject,
        stale_github: stale_github && checked.named_group == Some(Group::ReadyForReview),
        remote_stop: summary.account.is_none()
            && fields.state == "live"
            && command.source() == Source::Record
            && !checked.has_parent
            && !checked.stopping,
        remote_undo: summary.account.is_none()
            && fields.dismissal.is_some()
            && !waiting_for_dismissal,
        generated: checked.generated.as_ref().map(GeneratedDisplay::checked),
        release_command: checked.release_command.as_deref(),
        id: checked.id.clone(),
        selector: command.selector().into(),
        selector_label: command.selector_label().into(),
        log_growth: String::new(),
        logs_url: String::new(),
        sessions: Vec::new(),
        dispatched: command
            .dispatched()
            .map(|child| prepare_checked(child, false))
            .collect(),
        children: command
            .children()
            .map(|child| prepare_checked(child, false))
            .collect(),
    }
}

/// Present the owning machine's row no Command backs, from its typed facts.
pub(super) fn generated(row: &generated::Row, now: DateTime<Local>) -> Row {
    present(prepare_generated(row), now)
}

fn prepare_generated(row: &generated::Row) -> PreparedRow<'_> {
    let group = row.group();
    let needs_you_kind = row.needs_you_kind();
    let waiting = group == Group::NeedsYou;
    let (kind, state, started_at) = (row.kind(), row.state(), row.started_at());
    let release_command = match row.facts() {
        Facts::Reservation(reservation, _) => Some(reservation.release_command.as_str()),
        Facts::Question(..) | Facts::MissedTicks(_) => None,
    };
    PreparedRow {
        command: CommandFacts {
            repository: row.repository(),
            account: None,
            kind,
            name: kind,
            issue: None,
            architecture_review_issue: None,
            started_at,
            ended_at: None,
            recorded_finish: None,
            state,
            outcome: None,
            pull_request: None,
            release_url: None,
            base_branch: None,
            harness: None,
            model: None,
            effort: None,
            stage: None,
            health: None,
            waiting_for: &[],
            resume_command: None,
            process: None,
            tickets: &[],
            findings: &[],
        },
        state: State {
            word: group.state_word(needs_you_kind, false, state),
            order: group.row_order(needs_you_kind, Some(started_at)),
            count: 1,
            cause: None,
            left: departure_line(row.dismissal(), None),
            can_dismiss: waiting && row.dismissible().is_some(),
        },
        subject: if waiting {
            Subject::NeedsYou
        } else {
            Subject::Recorded
        },
        stale_github: false,
        remote_stop: false,
        remote_undo: !waiting && row.dismissal().is_some(),
        generated: Some(GeneratedDisplay::local(row.facts())),
        release_command,
        id: identity(&format!("{}\0{kind}\0{started_at}", row.selector())),
        selector: row.selector().into(),
        selector_label: row.selector().into(),
        log_growth: String::new(),
        logs_url: String::new(),
        sessions: Vec::new(),
        dispatched: Vec::new(),
        children: Vec::new(),
    }
}

fn departure_line(dismissal: Option<&DismissalView>, departure: Option<String>) -> String {
    dismissal
        .into_iter()
        .map(DismissalView::line)
        .chain(departure)
        .collect::<Vec<_>>()
        .join("; ")
}

fn present(prepared: PreparedRow<'_>, now: DateTime<Local>) -> Row {
    let facts = &prepared.command;
    let live = facts.state == "live";
    let live_target = live && matches!(facts.kind, "Fix run" | "Review run");
    let name = if live_target { facts.kind } else { facts.name };
    let issue = prepared.subject_issue();
    let (subject, title) = super::subject(facts.repository, name, issue, facts.process);
    let mut children: Vec<_> = prepared
        .dispatched
        .into_iter()
        .map(|child| present(child, now))
        .collect();
    // A Pass carries its dispatched Spec's progress even when the dispatch
    // has its own row. Child Ticket runs do not supply that accounting.
    let ticket_progress = if facts.tickets.is_empty() {
        children
            .iter()
            .rev()
            .find_map(|child| child.ticket_progress)
    } else {
        Some(TicketProgress {
            complete: facts
                .tickets
                .iter()
                .filter(|ticket| matches!(ticket.state, TicketState::Merged))
                .count(),
            total: facts.tickets.len(),
        })
    };
    children.extend(
        prepared
            .children
            .into_iter()
            .map(|child| present(child, now)),
    );
    let mut row = Row {
        repository: facts.repository.map(str::to_owned),
        order: prepared.state.order,
        machine: String::new(),
        console: String::new(),
        stale: false,
        id: prepared.id,
        account: facts.account.map(str::to_owned),
        started_ms: super::timestamp(facts.started_at),
        occurred_ms: super::timestamp(facts.ended_at.unwrap_or(facts.started_at)),
        live,
        logging: live && !matches!(facts.health, Some(Health::Silent { .. })),
        slow: matches!(facts.health, Some(Health::Slow { .. })),
        log_growth: prepared.log_growth,
        selector_label: prepared.selector_label,
        selector: prepared.selector,
        can_dismiss: prepared.state.can_dismiss,
        remote_stop: prepared.remote_stop,
        remote_undo: prepared.remote_undo,
        logs_url: prepared.logs_url,
        subject,
        subject_url: super::issue_url(issue),
        target_pr: facts
            .pull_request
            .filter(|_| live_target)
            .and_then(|url| crate::review::PullRequestUrl::parse(url).ok())
            .filter(|pr| {
                facts
                    .repository
                    .is_some_and(|repository| pr.issue.repo_slug().eq_ignore_ascii_case(repository))
            }),
        base_branch: facts.base_branch.filter(|_| live_target).map(str::to_owned),
        release_link: command_release_link(facts.kind, facts.release_url, facts.repository),
        title,
        command_kind: facts.process.map_or_else(
            || crate::logs::display_name(facts.kind).to_owned(),
            |name| format!("Process {name}"),
        ),
        state: prepared.state.word.into(),
        now_line: super::super::stage_details(
            facts.outcome,
            facts.state,
            facts.stage,
            facts.health,
            facts.waiting_for,
        ),
        timing: Timing::new(live, facts.started_at, facts.recorded_finish, now),
        count: prepared.state.count,
        cause: prepared.state.cause.unwrap_or_default().into(),
        resume_command: facts
            .resume_command
            .filter(|_| facts.outcome == Some("paused"))
            .map(str::to_owned),
        fix_command: None,
        release_command: prepared.release_command.map(str::to_owned),
        proposed_command: None,
        generated: prepared.generated.is_some(),
        left: prepared.state.left,
        harness: format!(
            "{} · {} · {}",
            facts.harness.unwrap_or("unknown Harness"),
            facts.model.unwrap_or("default Model"),
            facts.effort.unwrap_or("default Effort"),
        ),
        pull_request: facts.pull_request.unwrap_or_default().into(),
        pr_checks: None,
        stale_github: prepared.stale_github,
        ticket_progress,
        tickets: facts
            .tickets
            .iter()
            .map(|ticket| super::super::ticket_text(ticket, facts.repository))
            .collect(),
        children,
        findings: facts.findings.to_vec(),
        sessions: prepared.sessions,
    };
    match prepared.generated {
        Some(GeneratedDisplay::Reservation {
            reference,
            blocking,
            owner_description,
        }) => {
            row.state = "Reservation".into();
            row.title = reference.into();
            row.subject = facts.repository.unwrap_or_default().into();
            row.subject_url = None;
            row.now_line = format!("{blocking} · {owner_description}");
            row.timing.age = format!("Held for {}", elapsed(facts.started_at, now));
            row.harness.clear();
        }
        Some(GeneratedDisplay::Question {
            id,
            text,
            command,
            answer_in,
        }) => {
            row.state = "Question".into();
            row.title = id.into();
            row.subject = "Steward question".into();
            row.subject_url = None;
            row.now_line = text.into();
            row.proposed_command = command.map(str::to_owned);
            row.cause = match answer_in {
                Some(path) => format!("Answer it under its heading in {path}, or dismiss it."),
                None => "Answer it under its heading in open.md, or dismiss it.".into(),
            };
            row.timing.age = format!("Open for {}", elapsed(facts.started_at, now));
            row.harness.clear();
        }
        Some(GeneratedDisplay::MissedTicks {
            schedule,
            last_tick,
        }) => {
            row.title.clear();
            row.subject = crate::logs::place(None).into();
            row.subject_url = None;
            row.now_line = missed_ticks_summary(schedule, last_tick);
            row.timing.age = match last_tick {
                Some(_) => format!("Last tick {} ago", elapsed(facts.started_at, now)),
                None => format!("Scheduled {} ago", elapsed(facts.started_at, now)),
            };
            row.harness.clear();
        }
        None => {}
    }
    // Compact Inbox rows hide nested runs. Carry their Slow markers before
    // the caller omits separately listed runs.
    for child in row.children.iter().filter(|child| child.slow) {
        row.now_line
            .push_str(&format!(" · {}: {}", child.subject, child.now_line));
        row.slow = true;
    }
    match prepared.subject {
        Subject::NeedsYou => row.present_needs_you_target(facts.kind, facts.repository),
        Subject::Ready { title, checks, .. } => row.present_ready(title, checks),
        Subject::Recorded | Subject::Done => {}
    }
    // Checked rows keep Release subject precedence. The owning Console uses
    // the evaluated Ready PR as its subject, with the Release link alongside it.
    if !matches!(
        prepared.subject,
        Subject::Ready {
            prefer_release: false,
            ..
        }
    ) {
        row.present_release_target(facts.kind, facts.repository);
    }
    bind_subject_link(&mut row);
    row
}
