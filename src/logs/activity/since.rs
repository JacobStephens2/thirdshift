//! Every repository's Activity log lines in a window, for a reader that
//! changes nothing, such as `thirdshift steward --check`.

use std::fmt::{self, Display};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result};
use chrono::NaiveDateTime;
use serde::Serialize;

use super::{FILE, TIME_FORMAT, TIME_FORMAT_LENGTH};

/// One Activity log line.
#[derive(Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct ActivityLine {
    /// `owner/repo`.
    pub repository: String,
    /// Local time, as `YYYY-mm-dd HH:MM:SS`.
    pub at: String,
    pub text: String,
}

impl Display for ActivityLine {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: {} {}", self.repository, self.at, self.text)
    }
}

/// Every line stamped after `since` and through `through` in the Activity
/// logs under `logs`, in time order. An unreadable log fails the whole read, so
/// a caller never takes a partial read for a quiet hour. A missing `logs`
/// is a machine with no Activity yet.
pub(crate) fn lines_between(
    logs: &Path,
    since: NaiveDateTime,
    through: NaiveDateTime,
) -> Result<Vec<ActivityLine>> {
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
                if let Some(line) = line_in_window(&name, &line, since, through) {
                    lines.push(line);
                }
            }
        }
    }
    lines.sort_by(|a, b| (&a.at, &a.repository).cmp(&(&b.at, &b.repository)));
    Ok(lines)
}

fn line_in_window(
    repository: &str,
    line: &str,
    since: NaiveDateTime,
    through: NaiveDateTime,
) -> Option<ActivityLine> {
    let at = line.get(..TIME_FORMAT_LENGTH)?;
    let time = NaiveDateTime::parse_from_str(at, TIME_FORMAT).ok()?;
    (time > since && time <= through).then(|| ActivityLine {
        repository: repository.to_owned(),
        at: at.to_owned(),
        text: line[TIME_FORMAT_LENGTH..].trim_start().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, TIME_FORMAT).unwrap()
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
        let lines = lines_between(
            logs.path(),
            time("2026-12-15 09:00:00"),
            time("2026-12-15 10:00:00"),
        )
        .unwrap();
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
        let lines = lines_between(
            &logs.path().join("absent"),
            time("2026-12-15 09:00:00"),
            time("2026-12-15 10:00:00"),
        )
        .unwrap();
        assert!(lines.is_empty());
    }
}
