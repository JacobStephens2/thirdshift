//! Every repository's Activity log lines since a time, and which of them are
//! routine: idle skips, waits and Triage chatter that never need a steward.

use std::fmt::{self, Display};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result};
use chrono::NaiveDateTime;
use serde::Serialize;

const FILE: &str = "activity.log";
const TIME_LENGTH: usize = "2026-12-15 10:41:01".len();

/// One Activity log line.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct Line {
    /// `owner/repo`.
    pub repository: String,
    /// Local time, as `YYYY-mm-dd HH:MM:SS`.
    pub at: String,
    pub text: String,
}

impl Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: {} {}", self.repository, self.at, self.text)
    }
}

/// Every line written after `since` to an Activity log under `logs`, in
/// time order. A log directory that can't be read fails the whole read, so
/// a tick never takes a partial read for a quiet hour.
pub(super) fn read(logs: &Path, since: NaiveDateTime) -> Result<Vec<Line>> {
    let mut lines = Vec::new();
    let owners = match fs::read_dir(logs) {
        Ok(owners) => owners,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(lines),
        Err(error) => {
            return Err(error).with_context(|| format!("can't read {}", logs.display()));
        }
    };
    for owner in owners {
        let owner = owner.with_context(|| format!("can't read {}", logs.display()))?;
        if !owner.file_type()?.is_dir() {
            continue;
        }
        let owner_path = owner.path();
        let repositories = fs::read_dir(&owner_path)
            .with_context(|| format!("can't read {}", owner_path.display()))?;
        for repository in repositories {
            let repository =
                repository.with_context(|| format!("can't read {}", owner_path.display()))?;
            if !repository.file_type()?.is_dir() {
                continue;
            }
            let log = repository.path().join(FILE);
            let file = match fs::File::open(&log) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("can't read {}", log.display()));
                }
            };
            let name = format!(
                "{}/{}",
                owner.file_name().to_string_lossy(),
                repository.file_name().to_string_lossy()
            );
            for line in BufReader::new(file).lines() {
                let line = line.with_context(|| format!("can't read {}", log.display()))?;
                if let Some(line) = after(&name, &line, since) {
                    lines.push(line);
                }
            }
        }
    }
    lines.sort_by(|a, b| (&a.at, &a.repository).cmp(&(&b.at, &b.repository)));
    Ok(lines)
}

fn after(repository: &str, line: &str, since: NaiveDateTime) -> Option<Line> {
    let at = line.get(..TIME_LENGTH)?;
    let time = NaiveDateTime::parse_from_str(at, super::TIME_FORMAT).ok()?;
    (time > since).then(|| Line {
        repository: repository.to_owned(),
        at: at.to_owned(),
        text: line[TIME_LENGTH..].trim_start().to_owned(),
    })
}

/// Whether an Activity log line's text is routine: an idle skip, a wait,
/// or Triage chatter. A steward reads every other line.
pub(super) fn is_routine(text: &str) -> bool {
    const ROUTINE: &[&str] = &[
        "skipped: no Ready",
        "skipped: no eligible",
        "skipped: no waiting",
        "skipped: at the Command limit",
        "Quota wait",
        "User config warning",
        "Triage run filing complete",
        "Base branch CI step skipped",
        "still open for the Day shift",
        "waiting for triage",
        "goes first",
        "is still open: pick",
    ];
    ROUTINE.iter().any(|routine| text.contains(routine)) || is_triage_start(text)
}

/// `Triage run #<n> started`.
fn is_triage_start(text: &str) -> bool {
    text.match_indices("Triage run #").any(|(index, prefix)| {
        let rest = &text[index + prefix.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && rest[digits..].starts_with(" started")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, super::super::TIME_FORMAT).unwrap()
    }

    #[test]
    fn lines_after_the_time_are_read_in_order_across_repositories() {
        let logs = tempfile::tempdir().unwrap();
        let write = |repository: &str, text: &str| {
            let directory = logs.path().join(repository);
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join(FILE), text).unwrap();
        };
        write(
            "acme/widgets",
            "2026-12-15 08:59:59 Ticket run #1 merged\n2026-12-15 09:30:00 Ticket run #2 failed: boom\n",
        );
        write(
            "acme/gadgets",
            "2026-12-15 09:10:00 Pickup run #3 started\nnot a line\n",
        );
        fs::write(logs.path().join("acme/stray.txt"), "").unwrap();
        let lines = read(logs.path(), time("2026-12-15 09:00:00")).unwrap();
        let printed: Vec<_> = lines.iter().map(ToString::to_string).collect();
        assert_eq!(
            printed,
            [
                "acme/gadgets: 2026-12-15 09:10:00 Pickup run #3 started",
                "acme/widgets: 2026-12-15 09:30:00 Ticket run #2 failed: boom",
            ]
        );
    }

    #[test]
    fn a_missing_log_directory_is_a_quiet_machine() {
        let logs = tempfile::tempdir().unwrap();
        let lines = read(&logs.path().join("absent"), time("2026-12-15 09:00:00")).unwrap();
        assert!(lines.is_empty());
    }

    #[test]
    fn idle_skips_and_triage_chatter_are_routine() {
        for text in [
            "Pickup run skipped: no Ready issue",
            "Triage run #12 started: Triage Pass",
            "Fix run skipped: no eligible pull request",
            "Pickup run skipped: at the Command limit (1 live)",
        ] {
            assert!(is_routine(text), "{text}");
        }
        for text in [
            "Ticket run #12 failed: tests failed",
            "Triage run #12 failed: refused",
            "Triage run # started",
        ] {
            assert!(!is_routine(text), "{text}");
        }
    }
}
