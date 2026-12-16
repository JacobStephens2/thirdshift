//! How often the steward has retried each failure: `retries.json` in the
//! fleet directory. A failure is named by its issue, else its Command, so a
//! retry that fails again counts against the same failure.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::{DateTime, Local, TimeDelta};

/// The file, in the fleet directory.
pub(crate) const FILE: &str = "retries.json";
/// How many times the steward retries one failure before it asks.
pub(crate) const LIMIT: usize = 2;
/// How far back a retry counts: the days of notes a tick reads.
const WINDOW_DAYS: i64 = 7;

/// Each failure's retries, as the times they were started.
pub(crate) struct Retries {
    path: PathBuf,
    retried: BTreeMap<String, Vec<DateTime<Local>>>,
}

impl Retries {
    /// Serialize retry checks and writes across this machine's tick and
    /// requests from other stewards.
    pub fn locked(fleet: &std::path::Path) -> Result<(std::fs::File, Self)> {
        std::fs::create_dir_all(fleet)?;
        let file = std::fs::File::create(fleet.join("retries.lock"))?;
        file.lock()?;
        Ok((file, Self::read(fleet.to_owned())?))
    }

    /// Read `retries.json` in `fleet`. A missing file has no retries; one
    /// that can't be read is an error, so no limit is lost to it.
    pub fn read(fleet: PathBuf) -> Result<Self> {
        let path = fleet.join(FILE);
        let retried = match std::fs::read(&path) {
            Ok(bytes) => {
                let stored: BTreeMap<String, Vec<DateTime<Local>>> = serde_json::from_slice(&bytes)
                    .with_context(|| format!("{} is not the steward's retries", path.display()))?;
                let mut canonical: BTreeMap<String, Vec<DateTime<Local>>> = BTreeMap::new();
                for (key, times) in stored {
                    let failure = crate::steward::output::issue_reference(&key)
                        .map_or(key, |issue| issue.identity().to_string());
                    canonical.entry(failure).or_default().extend(times);
                }
                for times in canonical.values_mut() {
                    times.sort_unstable();
                }
                canonical
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", path.display()));
            }
        };
        Ok(Self { path, retried })
    }

    /// The retries of `failure` within the window before `now`, oldest first.
    pub fn of(&self, failure: &str, now: DateTime<Local>) -> Vec<DateTime<Local>> {
        let since = now - TimeDelta::days(WINDOW_DAYS);
        self.retried
            .get(failure)
            .into_iter()
            .flatten()
            .copied()
            .filter(|at| *at > since)
            .collect()
    }

    /// Whether `failure` has had its [`LIMIT`] of retries.
    pub fn exhausted(&self, failure: &str, now: DateTime<Local>) -> bool {
        self.of(failure, now).len() >= LIMIT
    }

    /// Count a retry of `failure` at `now`, forgetting those past the
    /// window, and keep the file at once.
    pub fn record(&mut self, failure: &str, now: DateTime<Local>) -> Result<()> {
        let since = now - TimeDelta::days(WINDOW_DAYS);
        for times in self.retried.values_mut() {
            times.retain(|at| *at > since);
        }
        self.retried.retain(|_, times| !times.is_empty());
        self.retried
            .entry(failure.to_owned())
            .or_default()
            .push(now);
        let directory = self
            .path
            .parent()
            .context("retries.json has no directory")?;
        std::fs::create_dir_all(directory)?;
        super::super::memory::replace(&self.path, &serde_json::to_string_pretty(&self.retried)?)
    }
}

/// The id of the question a failure past its limit asks: lowercase letters,
/// digits and hyphens, at most 64 long, the same for the same failure.
pub(crate) fn question_id(failure: &str) -> String {
    let mut id = String::from("retried-");
    let mut hyphen = true;
    for character in failure.chars() {
        if character.is_ascii_alphanumeric() {
            id.push(character.to_ascii_lowercase());
            hyphen = false;
        } else if !hyphen {
            id.push('-');
            hyphen = true;
        }
    }
    let mut id: String = id.trim_end_matches('-').chars().take(64).collect();
    while id.ends_with('-') {
        id.pop();
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn a_failure_is_retried_up_to_the_limit_within_the_window() {
        let fleet = tempfile::tempdir().unwrap();
        let now = Local.with_ymd_and_hms(2026, 12, 15, 10, 0, 0).unwrap();
        let failure = "acme/widgets#12";
        let mut retries = Retries::read(fleet.path().to_owned()).unwrap();
        retries.record(failure, now - TimeDelta::days(8)).unwrap();
        retries.record(failure, now - TimeDelta::hours(2)).unwrap();
        assert!(!retries.exhausted(failure, now), "an old retry has lapsed");
        retries.record(failure, now).unwrap();
        let read = Retries::read(fleet.path().to_owned()).unwrap();
        assert!(read.exhausted(failure, now));
        assert!(!read.exhausted("acme/widgets#13", now));
    }

    #[test]
    fn a_question_id_is_a_valid_steward_question_id() {
        assert_eq!(
            question_id("Acme/my_widgets#12"),
            "retried-acme-my-widgets-12"
        );
        let long = question_id(&format!("{}-/x#1", "a".repeat(55)));
        assert!(long.len() <= 64 && !long.ends_with('-'), "{long}");
    }
}
