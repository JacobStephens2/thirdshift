//! Retained PR ownership and selection over an already captured Command tree.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset};

use super::{Command, Entry, Snapshot};

/// Lexical storage identity: dispatched Commands can share a record path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::logs) struct CommandIdentity {
    pub record_path: PathBuf,
    pub name: String,
}

impl CommandIdentity {
    pub(in crate::logs) fn matches(&self, command: &Command) -> bool {
        self.record_path == command.record_path && self.name == command.record.name
    }

    pub(in crate::logs) fn of(command: &Command) -> Self {
        Self {
            record_path: command.record_path.clone(),
            name: command.record.name.clone(),
        }
    }
}

struct Candidate {
    identity: CommandIdentity,
    started_at: Option<DateTime<FixedOffset>>,
    self_merge_check_hold: Option<String>,
}

/// Self-merge check reasons from the latest retained Command for each PR.
pub(crate) struct SelfMergeCheckHolds(BTreeMap<String, String>);

impl SelfMergeCheckHolds {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn reason(&self, url: &str) -> Option<&str> {
        self.0.get(&identity(url)).map(String::as_str)
    }
}

/// One matching and ordering rule for Scoring, Bug origins and Run metrics.
pub(crate) struct PullRequestAttribution {
    candidates: BTreeMap<String, Vec<Candidate>>,
}

impl PullRequestAttribution {
    pub(in crate::logs) fn new(snapshot: &Snapshot) -> Self {
        let mut attribution = Self {
            candidates: BTreeMap::new(),
        };
        for entry in snapshot.entries() {
            if let Entry::Record(command) = entry {
                attribution.collect(command);
            }
        }
        attribution
    }

    /// Invalid starts precede valid instants; lexical path/name break ties.
    pub(in crate::logs) fn latest(&self, url: &str) -> Option<&CommandIdentity> {
        self.latest_candidate(url)
            .map(|candidate| &candidate.identity)
    }

    fn latest_candidate(&self, url: &str) -> Option<&Candidate> {
        self.candidates
            .get(&identity(url))?
            .iter()
            .max_by_key(|candidate| (candidate.started_at, &candidate.identity))
    }

    pub(in crate::logs) fn self_merge_check_holds(&self) -> SelfMergeCheckHolds {
        SelfMergeCheckHolds(
            self.candidates
                .keys()
                .filter_map(|url| {
                    let reason = self.latest_candidate(url)?.self_merge_check_hold.as_ref()?;
                    Some((url.clone(), reason.clone()))
                })
                .collect(),
        )
    }

    /// A saved local identity is authoritative, including its PR membership.
    pub(in crate::logs) fn exact(
        &self,
        url: &str,
        record_path: &Path,
        name: &str,
    ) -> Option<&CommandIdentity> {
        self.candidates
            .get(&identity(url))?
            .iter()
            .find(|candidate| {
                candidate.identity.record_path == record_path && candidate.identity.name == name
            })
            .map(|candidate| &candidate.identity)
    }

    fn collect(&mut self, command: &Command) {
        if let Some(url) = &command.record.pull_request {
            self.candidates
                .entry(identity(url))
                .or_default()
                .push(Candidate {
                    identity: CommandIdentity::of(command),
                    started_at: DateTime::parse_from_rfc3339(&command.record.started_at).ok(),
                    self_merge_check_hold: command
                        .record
                        .cause
                        .as_ref()
                        .filter(|cause| {
                            command.record.outcome.as_deref() == Some("ready for review")
                                && cause.starts_with(crate::self_merge_check::HOLD_PREFIX)
                        })
                        .cloned(),
                });
        }
        // Snapshot has already excluded orphaned and unmatched child records.
        for child in command.children.iter().chain(&command.dispatched) {
            self.collect(child);
        }
    }
}

/// A pull request URL compared without ASCII case or a trailing slash.
pub(in crate::logs) fn identity(url: &str) -> String {
    url.trim_end_matches('/').to_ascii_lowercase()
}
