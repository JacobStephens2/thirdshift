//! Format the CLI view of the checked Inbox.
use crate::logs::command_record::CommandRecord;
use crate::logs::reading::{Group, Observation};

use super::{
    generated::{self, Payload},
    ready,
    rows::{Cli, CliCommand, Row},
};

fn print_command(command: CliCommand<'_>, state: &str, indent: &str, machine: Option<&str>) {
    println!("{}", head_line(command, state, indent, machine));
    match command.facts {
        Cli::Reservation(row) => {
            let held = chrono::DateTime::parse_from_rfc3339(&row.started_at)
                .map(|time| (chrono::Utc::now() - time.with_timezone(&chrono::Utc)).num_seconds())
                .unwrap_or_default();
            println!(
                "{indent}  {} · Held for {}",
                row.owner_description,
                super::age(held)
            );
            println!(
                "{indent}  {}\n{indent}  {}",
                row.blocking, row.release_command
            );
        }
        Cli::Question(row) => {
            // The session wrote this text: show its control characters
            // rather than let them move the terminal or start a row.
            for line in row.question.text.lines() {
                println!("{indent}  {}", crate::cronjobs::report_line(line));
            }
            if let Some(command) = &row.question.command {
                println!(
                    "{indent}  Proposed: {}",
                    crate::cronjobs::report_line(command)
                );
            }
            println!(
                "{indent}  Answer under its heading in {}, or: thirdshift dismiss {}",
                row.answer_in.as_deref().unwrap_or("open.md"),
                command.selector()
            );
        }
        Cli::Record(record) => {
            super::print_tickets(&record.facts, &format!("{indent}  "));
            super::print_pause(&record.facts, indent);
            for child in command.children() {
                print_command(child, child.facts.state(), &format!("{indent}  "), machine);
            }
        }
        Cli::History(_) | Cli::MissedTicks(_) => {}
    }
}

/// The first line `status` prints for `command`.
fn head_line(command: CliCommand<'_>, state: &str, indent: &str, machine: Option<&str>) -> String {
    Headline::checked(command.facts).line(state, indent, machine)
}

/// What a row's first `status` line shows, from a checked status row or
/// from this machine's own capture: `status` and the Fleet check word each
/// kind of row the same way.
pub(super) enum Headline<'a> {
    Record {
        facts: &'a CommandRecord,
        /// The Command's stage words, as [`super::stage_details`] gives them.
        stage: String,
        account: Option<&'a str>,
    },
    History {
        account: Option<&'a str>,
        repository: Option<&'a str>,
        issue: Option<u64>,
        kind: &'a str,
        started_at: &'a str,
        ended_at: Option<&'a str>,
        outcome: Option<&'a str>,
    },
    Reservation {
        repository: &'a str,
        reference: &'a str,
    },
    Question {
        id: &'a str,
    },
    MissedTicks {
        summary: String,
    },
}

impl<'a> Headline<'a> {
    /// A row the status document admitted.
    fn checked(facts: &'a Cli) -> Self {
        match facts {
            Cli::Record(record) => Self::Record {
                facts: &record.facts,
                stage: super::stage_details(
                    record.facts.outcome.as_deref(),
                    &record.view.state,
                    record.view.stage.as_ref(),
                    record.view.health.as_ref(),
                    &record.facts.waiting_for,
                ),
                account: record.view.account.as_deref(),
            },
            Cli::History(history) => Self::History {
                account: history.account.as_deref(),
                repository: history.repository.as_deref(),
                issue: history.issue.as_ref().map(|issue| issue.number),
                kind: &history.kind,
                started_at: &history.started_at,
                ended_at: history.ended_at.as_deref(),
                outcome: history.outcome.as_deref(),
            },
            Cli::Reservation(row) => Self::Reservation {
                repository: &row.repository,
                reference: &row.reference,
            },
            Cli::Question(row) => Self::Question {
                id: &row.question.id,
            },
            Cli::MissedTicks(row) => Self::MissedTicks {
                summary: row.summary(),
            },
        }
    }

    /// A Command this machine captured.
    pub(super) fn local(command: Observation<'a>) -> Self {
        match command {
            Observation::Record(command) => Self::Record {
                facts: &command.record,
                stage: super::stage_text(command),
                account: command.account.as_deref(),
            },
            Observation::History(history) => Self::History {
                account: history.account.as_deref(),
                repository: Some(&history.repository),
                issue: history.issue.as_ref().map(|issue| issue.number),
                kind: &history.kind,
                started_at: &history.started_at,
                ended_at: history.ended_at.as_deref(),
                outcome: history.outcome.as_deref(),
            },
        }
    }

    /// A row no Command backs, as its producer observed it.
    pub(super) fn generated(row: &'a generated::Row) -> Self {
        match row.payload() {
            Payload::Reservation(reservation, _) => Self::Reservation {
                repository: &reservation.repository,
                reference: &reservation.observation.reference,
            },
            Payload::Question(question, _) => Self::Question { id: &question.id },
            Payload::MissedTicks(missed) => Self::MissedTicks {
                summary: missed.summary(),
            },
        }
    }

    /// The line, after `indent` and any `machine` tag, with `state` as the
    /// row's state word.
    pub(super) fn line(&self, state: &str, indent: &str, machine: Option<&str>) -> String {
        let tag = machine
            .map(|machine| format!("[{machine}] "))
            .unwrap_or_default();
        match self {
            Self::Reservation {
                repository,
                reference,
            } => format!("{indent}{tag}{repository} · {state} · {reference}"),
            Self::Question { id } => format!("{indent}{tag}Steward question · {state} · {id}"),
            Self::MissedTicks { summary } => format!(
                "{indent}{tag}{} · {state} · {summary}",
                crate::logs::place(None)
            ),
            Self::Record {
                facts,
                stage,
                account,
            } => super::command_line(facts, stage, *account, state, indent, machine),
            Self::History {
                account,
                repository,
                issue,
                kind,
                started_at,
                ended_at,
                outcome,
            } => {
                let account = account
                    .map(|account| format!("[{account}] "))
                    .unwrap_or_default();
                let issue = issue.map(|number| format!("#{number}")).unwrap_or_default();
                format!(
                    "{indent}{tag}{account}{}{issue} {} · {started_at} → {} · {}",
                    crate::logs::place(*repository),
                    crate::logs::display_name(kind),
                    ended_at.unwrap_or("unknown end"),
                    outcome.unwrap_or("unknown outcome")
                )
            }
        }
    }
}

impl Row {
    pub fn print(&self, tags: bool) {
        self.print_indented(tags, "");
    }

    /// The row's first `status` line, untagged, which the Fleet check's
    /// typed read must match.
    #[cfg(test)]
    pub fn line(&self) -> String {
        head_line(self.command(), self.state_word(), "", None)
    }

    fn state_word(&self) -> &str {
        let meta = &self.metadata;
        meta.group.state_word(
            meta.needs_you_kind,
            meta.stopping,
            self.command().facts.state(),
        )
    }

    fn print_indented(&self, tags: bool, indent: &str) {
        let meta = &self.metadata;
        let state = self.state_word();
        print_command(
            self.command(),
            state,
            indent,
            tags.then_some(meta.machine.as_str()),
        );
        if meta.group == Group::ReadyForReview {
            println!("{indent}  {}", meta.github_checks.ci().label());
            if let Cli::Record(record) = self.command().facts
                && let Some(cause) = &record.facts.cause
            {
                let cause = ready::cause(cause, &meta.github_checks);
                println!("{indent}  {}", crate::cronjobs::report_line(&cause));
            }
            if meta.github_checks.has_merge_conflict() {
                println!("{indent}  Merge conflict");
            }
            if let Some(note) = &meta.github_checks.stale_ci {
                println!("{indent}  {note}");
            }
            if self.stale_github {
                println!("{indent}  Stale GitHub facts");
            }
        }
        if let Some(departure) = &meta.departure {
            println!("{indent}  {}", departure.line());
        }
        if let Some(dismissal) = &meta.dismissal {
            println!("{indent}  {}", dismissal.line());
        }
        if meta.count > 1
            && let Cli::Record(record) = self.command().facts
        {
            println!(
                "{indent}  {} Commands with this cause: {}",
                meta.count,
                record.facts.cause.as_deref().unwrap_or_default()
            );
        }
    }

    pub fn print_reference(&self, tags: bool) {
        if let Cli::Record(record) = self.command().facts {
            let name = record
                .facts
                .issue
                .as_ref()
                .map(|issue| record.facts.issue_reference(issue.number))
                .unwrap_or_else(|| record.facts.name.clone());
            let account = record
                .view
                .account
                .as_ref()
                .map(|account| format!("[{account}] "))
                .unwrap_or_default();
            println!(
                "{}{account}{name} · {} · see Needs you",
                if tags {
                    format!("[{}] ", self.metadata.machine)
                } else {
                    String::new()
                },
                self.metadata
                    .needs_you_kind
                    .map(|kind| kind.title())
                    .unwrap_or("Needs you")
            );
        }
    }
}

pub(super) fn print_ready(rows: Vec<&Row>, tags: bool) {
    for group in ready::group(rows, |row| row.ready_member()) {
        let Some(pr) = group.pull_request else {
            group.members[0].print(tags);
            continue;
        };
        let newest = group.members[0];
        // The title follows the validated URL on this line. Document text can
        // carry a carriage return or escape, which a terminal would use to
        // erase that URL, so render it as visible text first.
        let title = newest.ready_title().unwrap_or("(title unavailable)");
        println!(
            "{} · {} · {} · {} Command{}",
            pr.label,
            pr.url,
            crate::cronjobs::report_line(title),
            group.members.len(),
            if group.members.len() == 1 { "" } else { "s" },
        );
        for member in group.members {
            member.print_indented(true, "  ");
            if let Cli::Record(record) = member.command().facts {
                println!(
                    "    Command: {}",
                    crate::cronjobs::report_line(member.command().selector())
                );
                println!(
                    "    Started {} · Ended {}",
                    crate::cronjobs::report_line(&record.facts.started_at),
                    crate::cronjobs::report_line(
                        record.facts.ended_at.as_deref().unwrap_or("unknown")
                    )
                );
            }
        }
    }
}
