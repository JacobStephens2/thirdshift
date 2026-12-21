//! Each Pass kind's current skip at the Failure limit on a repository: the
//! open-failure count and limit its last skip observed, and when. A later
//! Pass of that kind that counts below the limit clears it.
//!
//! The Activity log coalesces repeated skips into one line, so a reader of
//! a window after that line sees nothing while the Pass keeps stopping.
//! This record stays until a Pass of the same kind gets through the gate.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, FixedOffset, Local};
use serde::{Deserialize, Serialize};

use super::Pass;

/// The repository's open failures a Pass's Failure limit gate counted, and
/// the limit it held them against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FailureCount {
    /// Open `agent-failed` issues counted.
    pub count: usize,
    /// The `pickup.failure_limit` they were held against.
    pub limit: NonZeroUsize,
}

impl FailureCount {
    /// Whether the Pass stops here.
    pub fn at_limit(self) -> bool {
        self.count >= self.limit.get()
    }
}

/// What a skip at the Failure limit counted, and when: one file's contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Seen {
    #[serde(flatten)]
    pub counted: FailureCount,
    pub last_seen_at: DateTime<FixedOffset>,
}

/// A Pass kind still skipped at the Failure limit on a repository, as its
/// last skip saw it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct FailureLimitSkip {
    /// `owner/repo`.
    pub repository: String,
    pub kind: Pass,
    #[serde(flatten)]
    pub seen: Seen,
}

impl FailureLimitSkip {
    pub fn line(&self) -> String {
        let Seen {
            counted: FailureCount { count, limit },
            last_seen_at,
        } = self.seen;
        format!(
            "{}: {} skipped at the Failure limit, {count} open agent-failed issue{}, \
             pickup.failure_limit is {limit}, last seen {}",
            self.repository,
            self.kind,
            if count == 1 { "" } else { "s" },
            last_seen_at
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S")
        )
    }
}

/// Every repository's current Failure limit skips under `logs`, the
/// machine's logs directory, by repository and kind.
pub(crate) fn load(logs: &Path) -> Result<Vec<FailureLimitSkip>> {
    super::reading::failure_limit_skips(logs)
}

/// Where `pass`'s current skip on the repository whose logs are at `root`
/// is kept.
pub(super) fn path(root: &Path, pass: Pass) -> PathBuf {
    root.join(format!("{}.failure-limit", pass.file_stem()))
}

/// What to keep for `counted`, seen `now`: the skip's record, or nothing,
/// which clears an earlier one.
pub(super) fn record(counted: FailureCount, now: DateTime<FixedOffset>) -> Option<Vec<u8>> {
    counted.at_limit().then(|| {
        serde_json::to_vec(&Seen {
            counted,
            last_seen_at: now,
        })
        .expect("a Failure limit skip serializes")
    })
}

/// The current skips kept at `root`, the logs of `repository`. A damaged
/// record is no evidence of a skip.
pub(super) fn read(root: &Path, repository: &str) -> Result<Vec<FailureLimitSkip>> {
    Ok(super::reading::each_kind(root, path)?
        .into_iter()
        .filter_map(|(kind, bytes)| {
            let seen = serde_json::from_slice(&bytes).ok()?;
            Some(FailureLimitSkip {
                repository: repository.into(),
                kind,
                seen,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counted(count: usize, limit: usize) -> FailureCount {
        FailureCount {
            count,
            limit: NonZeroUsize::new(limit).unwrap(),
        }
    }

    fn at(text: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(text).unwrap()
    }

    #[test]
    fn a_count_at_or_over_the_limit_keeps_a_skip_and_one_below_clears_it() {
        let root = tempfile::tempdir().unwrap();
        let now = at("2026-12-21T17:17:00.250-05:00");
        for (count, kept) in [(3, true), (4, true), (2, false), (0, false)] {
            assert_eq!(record(counted(count, 3), now).is_some(), kept, "{count}");
        }
        std::fs::write(
            path(root.path(), Pass::Triage),
            record(counted(4, 3), now).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read(root.path(), "acme/widgets").unwrap(),
            [FailureLimitSkip {
                repository: "acme/widgets".into(),
                kind: Pass::Triage,
                seen: Seen {
                    counted: counted(4, 3),
                    last_seen_at: now,
                },
            }]
        );
    }

    #[test]
    fn a_damaged_record_is_no_skip() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(path(root.path(), Pass::Pickup), "not json").unwrap();
        assert!(read(root.path(), "acme/widgets").unwrap().is_empty());
    }

    #[test]
    fn its_line_names_the_repository_kind_count_limit_and_time() {
        let skip = FailureLimitSkip {
            repository: "acme/widgets".into(),
            kind: Pass::Pickup,
            seen: Seen {
                counted: counted(1, 1),
                last_seen_at: Local::now().fixed_offset(),
            },
        };
        let line = skip.line();
        assert!(
            line.starts_with(
                "acme/widgets: Pickup run skipped at the Failure limit, \
                 1 open agent-failed issue, pickup.failure_limit is 1, last seen "
            ),
            "{line}"
        );
    }
}
