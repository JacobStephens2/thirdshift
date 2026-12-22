//! The Fleet check's read of this machine's Inbox: its running Commands and
//! Needs you rows, with the kept GitHub answer they were grouped from.
//!
//! The rows come from one capture's Inbox decisions and its rows without a
//! Command, as typed facts: the read builds no status document, so it skips
//! JSON admission, Fleet tagging and the Plan usage banner, and a path that
//! document could not encode still lists. Each row keeps the selector and
//! first line `status` gives it. A steward tick's initial and fresh action
//! checks read the same way, so their selectors and action facts agree.

use anyhow::Result;
use serde::Serialize;

use super::generated::{self, Payload};
use super::text::Headline;
use super::{Read, stale_github_answer};
use crate::config::UserConfig;
use crate::logs::reading::{Group, NeedsYouKind, Observation};

/// One Inbox row as `thirdshift steward --check` lists it.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub(crate) struct StewardRow {
    /// What `show`, `stop` and `dismiss` take for this row.
    pub selector: String,
    /// The row's first `status` line.
    pub line: String,
    /// What a steward action reads about the row's Command; not in the
    /// check's output.
    #[serde(skip)]
    pub facts: RowFacts,
    /// Whether Needs you is reporting a failed or dead Command.
    #[serde(skip)]
    pub failed: bool,
}

/// A steward row's Command, as its record has it.
#[derive(Debug, Clone, Default)]
pub(crate) struct RowFacts {
    /// Whether a Command record of this OS account backs the row.
    pub own_record: bool,
    /// `owner/repo`, or none for a Command that belongs to the machine.
    pub repository: Option<String>,
    /// The Issue URL it worked on, if it had one.
    pub issue: Option<String>,
    pub harness: Option<String>,
    /// The command that continues or retries it, as its Recovery gives it.
    pub recovery: Option<String>,
}

impl RowFacts {
    /// A record gives every fact, its account whether it is this account's
    /// own; a legacy History row only where it worked.
    fn of(command: Observation<'_>) -> Self {
        match command {
            Observation::Record(command) => {
                let record = &command.record;
                Self {
                    own_record: command.account.is_none(),
                    repository: record.repository.clone(),
                    issue: record.issue.as_ref().map(|issue| issue.url.clone()),
                    harness: Some(record.harness.clone()),
                    recovery: record.resume_command.clone(),
                }
            }
            Observation::History(history) => Self {
                own_record: false,
                repository: Some(history.repository.clone()),
                issue: history.issue.as_ref().map(|issue| issue.url.clone()),
                harness: None,
                recovery: None,
            },
        }
    }
}

/// The Inbox's kept GitHub answer that Needs you rows were grouped from,
/// as `status --json` reports it.
#[derive(Debug, Serialize, serde::Deserialize)]
pub(crate) struct KeptAnswer {
    /// How old the answer is, in seconds. `None` where no answer is kept.
    pub age_seconds: Option<u64>,
    pub last_answered_at: Option<String>,
    /// Why the last GitHub read failed, when it did.
    pub failure: Option<String>,
    /// Whether rows that rely on it show stale GitHub facts.
    pub stale: bool,
}

impl KeptAnswer {
    fn of(kept: &crate::logs::github::Kept) -> Self {
        let age_seconds = kept.age.map(|age| age.as_secs());
        Self {
            age_seconds,
            last_answered_at: kept.last_answered_at(),
            failure: kept.failure.clone(),
            stale: stale_github_answer(age_seconds, kept.failure.is_some()),
        }
    }

    /// How old the answer is and whether it can be trusted, when there is
    /// anything to say.
    pub fn line(&self) -> Option<String> {
        let kept = match self.age_seconds {
            Some(age) => format!(
                "From the GitHub answer kept {} ago{}",
                super::age(age as i64),
                if self.stale { ", which is stale" } else { "" }
            ),
            None if self.failure.is_some() => "No GitHub answer kept".to_owned(),
            None => return None,
        };
        Some(match &self.failure {
            Some(failure) => format!("{kept}. The last GitHub read failed: {failure}"),
            None => format!("{kept}."),
        })
    }
}

/// This machine's Needs you rows, with the answer they came from.
#[derive(Debug, Serialize, serde::Deserialize)]
pub(crate) struct NeedsYou {
    pub github_answer: KeptAnswer,
    pub rows: Vec<StewardRow>,
}

/// This machine's Needs you rows and running Commands.
pub(crate) struct StewardRows {
    pub needs_you: NeedsYou,
    pub running: Vec<StewardRow>,
}

/// This machine's rows, with the GitHub answer the Inbox last kept: unlike
/// `status`, the check makes no GitHub call here and writes nothing.
pub(crate) fn steward_rows(config: &UserConfig) -> Result<StewardRows> {
    Ok(Read::capture_unchanged(config)?.steward_rows(config.inbox_days))
}

/// A top-level Inbox row, decided.
struct Listed {
    row: StewardRow,
    needs_you: bool,
    live: bool,
}

impl Read {
    /// The read's top-level rows `status` lists by default, in its order:
    /// the Inbox's Commands, then the rows without a Command in the order
    /// their producers gave them.
    fn steward_rows(&self, days: i64) -> StewardRows {
        let mut rows = StewardRows {
            needs_you: NeedsYou {
                github_answer: KeptAnswer::of(&self.kept),
                rows: Vec::new(),
            },
            running: Vec::new(),
        };
        let commands = self
            .snapshot
            .evaluate_inbox(days, &self.kept)
            .into_rows(false);
        let listed = commands
            .iter()
            .map(|item| {
                let command = item.command;
                // A legacy History row has no liveness of its own.
                let state = match command {
                    Observation::Record(record) => record.state,
                    Observation::History(_) => "unknown",
                };
                let word = item
                    .group
                    .state_word(item.needs_you_kind, item.stopping, state);
                Listed {
                    row: StewardRow {
                        selector: command.listed_selector(),
                        line: Headline::local(command).line(word, "", None),
                        facts: RowFacts::of(command),
                        failed: matches!(
                            item.needs_you_kind,
                            Some(NeedsYouKind::Failed | NeedsYouKind::Died)
                        ),
                    },
                    needs_you: item.group == Group::NeedsYou,
                    live: state == "live",
                }
            })
            .chain(self.generated.iter().filter_map(generated_row));
        for listed in listed {
            if listed.needs_you {
                rows.needs_you.rows.push(listed.row.clone());
            }
            if listed.live {
                rows.running.push(listed.row);
            }
        }
        rows
    }
}

/// A Reservation's or Steward question's row. The steward's own missed
/// ticks are no Command, and the tick that reads this is the one that would
/// end them.
fn generated_row(row: &generated::Row) -> Option<Listed> {
    if matches!(row.payload(), Payload::MissedTicks(_)) {
        return None;
    }
    let word = row
        .group()
        .state_word(row.needs_you_kind(), false, row.state());
    Some(Listed {
        row: StewardRow {
            selector: row.selector().to_owned(),
            line: Headline::generated(row).line(word, "", None),
            facts: RowFacts::default(),
            failed: false,
        },
        needs_you: row.group() == Group::NeedsYou,
        live: false,
    })
}

#[cfg(test)]
mod tests;
