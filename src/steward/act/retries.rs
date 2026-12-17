//! How often the steward has retried each failure: `retries.json` in the
//! fleet directory. A failure is named by its issue, else its Command, so a
//! retry that fails again counts against the same failure. The question a
//! failure past the limit asks takes its id here, on this machine and on a
//! paired one, and keeps an id that is already open.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local, NaiveDateTime, TimeDelta};

use crate::issue::IssueIdentity;
use crate::steward::output::{Question, issue_reference};

/// The file, in the fleet directory.
pub(crate) const FILE: &str = "retries.json";
/// How many times the steward retries one failure before it asks.
pub(crate) const LIMIT: usize = 2;
/// How far back a retry counts: the days of notes a tick reads.
const WINDOW_DAYS: i64 = 7;
// Stored questions use this delimiter to match an open question's target.
const TIMES_SINCE: &str = " times since ";
const RETRY_QUESTION_START: &str = "The steward has retried ";
const RETRY_TIME_FORMAT: &str = "%Y-%m-%d %H:%M";
const RETRY_QUESTION_CONTINUATION: &str = ", and it needs retrying again.";

/// Each failure's retries, as the times they were started.
pub(crate) struct Retries {
    path: PathBuf,
    retried: BTreeMap<String, Vec<DateTime<Local>>>,
    _lock: std::fs::File,
}

impl Retries {
    /// Serialize retry checks and writes across this machine's tick and
    /// requests from other stewards.
    pub fn locked(fleet: &Path) -> Result<Self> {
        std::fs::create_dir_all(fleet)?;
        let lock = std::fs::File::create(fleet.join("retries.lock"))?;
        lock.lock()?;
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
        Ok(Self {
            path,
            retried,
            _lock: lock,
        })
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

    /// The question a failure asks when it has used its retries.
    pub(super) fn question(&self, failure: &str, command: &str, now: DateTime<Local>) -> Question {
        let since = self
            .of(failure, now)
            .first()
            .map(|at| at.format(RETRY_TIME_FORMAT).to_string())
            .unwrap_or_default();
        Question {
            id: question_id(failure),
            question: format!(
                "{RETRY_QUESTION_START}{failure} {LIMIT}{TIMES_SINCE}{since}{RETRY_QUESTION_CONTINUATION} \
                 Run `{command}` again, or what should happen to it?"
            ),
            command: Some(command.to_owned()),
        }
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

/// An open question's id and text, as the open-question set stores them.
pub(super) struct OpenRetry<'a> {
    pub id: &'a str,
    pub text: &'a str,
}

/// Give `question` its id. On a paired machine the id is `peer-retry-` plus
/// the first 32 hex digits of the SHA-256 of the machine name, a NUL byte,
/// and the local id, the command is omitted, and the text names that machine.
/// When an open retry question names the same failure, its id is kept. The
/// match checks the exact owning-machine prefix before reading the failure
/// target. The id is not read back out of the sentence.
pub(super) fn identify(question: &mut Question, machine: Option<&str>, open: &[OpenRetry<'_>]) {
    let owner = if let Some(machine) = machine {
        question.id = peer_retry_id(machine, &question.id);
        let prefix = format!("The owning machine is {machine}. ");
        question.question = format!("{prefix}{}", question.question);
        question.command = None;
        prefix
    } else {
        String::new()
    };
    let Some(target) = failure_target(&question.question, &owner) else {
        return;
    };
    let issue = issue_target(target);
    let Some(before) = open.iter().find(|open| {
        (open.id.starts_with("retried-") || open.id.starts_with("peer-retry-"))
            && failure_target(open.text, &owner).is_some_and(|before| {
                before == target || issue.is_some() && issue_target(before) == issue
            })
    }) else {
        return;
    };
    question.id = before.id.to_owned();
}

/// The id of a failure's question on `machine`: `peer-retry-` and the first
/// 32 hex digits of the SHA-256 of the machine name, a NUL, and `local_id`.
fn peer_retry_id(machine: &str, local_id: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = format!("{:x}", Sha256::digest(format!("{machine}\0{local_id}")));
    format!("peer-retry-{}", &digest[..32])
}

/// A retry sentence's target and count, after its exact machine prefix.
fn failure_target<'a>(text: &'a str, owner: &str) -> Option<&'a str> {
    let retry = text
        .strip_prefix(owner)?
        .strip_prefix(RETRY_QUESTION_START)?;
    let (target, rest) = retry.split_once(TIMES_SINCE)?;
    let (since, _) = rest.split_once(RETRY_QUESTION_CONTINUATION)?;
    // A longer machine alias can start with the expected prefix and the
    // beginning of a retry question. Check for a generated retry time.
    if !since.is_empty() {
        NaiveDateTime::parse_from_str(since, RETRY_TIME_FORMAT).ok()?;
    }
    Some(target)
}

/// Older questions preserved the way the repository name was spelled.
fn issue_target(target: &str) -> Option<(IssueIdentity, &str)> {
    let (failure, count) = target.rsplit_once(' ')?;
    Some((issue_reference(failure).ok()?.identity(), count))
}

/// The id of the question a failure past its limit asks: lowercase letters,
/// digits and hyphens, at most 64 long, the same for the same failure.
pub(crate) fn question_id(failure: &str) -> String {
    use sha2::{Digest, Sha256};

    // Keep existing IDs where each separator has only one interpretation.
    let plain =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric());
    if let Some((repository, number)) = failure.split_once('#')
        && let Some((owner, repo)) = repository.split_once('/')
        && plain(owner)
        && plain(repo)
        && !number.is_empty()
        && number.bytes().all(|byte| byte.is_ascii_digit())
    {
        let id = format!("retried-{owner}-{repo}-{number}").to_ascii_lowercase();
        if id.len() <= 64 {
            return id;
        }
    }
    let digest = format!("{:x}", Sha256::digest(failure.as_bytes()));
    format!("retried-key-{}", &digest[..48])
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn distinct_fleet_aliases_do_not_share_retry_questions() {
        let fleet = tempfile::tempdir().unwrap();
        let mut retries = Retries::locked(fleet.path()).unwrap();
        let now = Local.with_ymd_and_hms(2026, 12, 15, 10, 0, 0).unwrap();
        for failure in ["acme/widgets#7", "acme/widgets#8"] {
            retries.record(failure, now - TimeDelta::hours(2)).unwrap();
            retries.record(failure, now - TimeDelta::hours(1)).unwrap();
        }
        for (open_machine, machine) in [
            ("east times since backup", "east times since lab"),
            (
                "east. The steward has retried acme/widgets#8 2 times since migration",
                "east",
            ),
        ] {
            let mut backup = retries.question("acme/widgets#7", "thirdshift retry-7", now);
            identify(&mut backup, Some(open_machine), &[]);

            let mut lab = retries.question("acme/widgets#8", "thirdshift retry-8", now);
            let expected = peer_retry_id(machine, &lab.id);
            identify(
                &mut lab,
                Some(machine),
                &[OpenRetry {
                    id: &backup.id,
                    text: &backup.question,
                }],
            );
            assert_eq!(lab.id, expected, "{open_machine} and {machine}");
        }
    }

    #[test]
    fn a_failure_is_retried_up_to_the_limit_within_the_window() {
        let fleet = tempfile::tempdir().unwrap();
        let now = Local.with_ymd_and_hms(2026, 12, 15, 10, 0, 0).unwrap();
        let failure = "acme/widgets#12";
        let mut retries = Retries::locked(fleet.path()).unwrap();
        retries.record(failure, now - TimeDelta::days(8)).unwrap();
        retries.record(failure, now - TimeDelta::hours(2)).unwrap();
        assert!(!retries.exhausted(failure, now), "an old retry has lapsed");
        retries.record(failure, now).unwrap();
        drop(retries);
        let read = Retries::locked(fleet.path()).unwrap();
        assert!(read.exhausted(failure, now));
        assert!(!read.exhausted("acme/widgets#13", now));
    }

    #[test]
    fn different_failures_have_different_question_ids() {
        assert_ne!(question_id("acme/foo_bar#1"), question_id("acme/foo-bar#1"));
    }

    #[test]
    fn different_issues_keep_distinct_retry_question_ids() {
        assert_ne!(
            question_id("acme/widgets-core#7"),
            question_id("acme/widgets_core#7")
        );
    }

    #[test]
    fn a_question_id_is_a_valid_steward_question_id() {
        assert_eq!(question_id("Acme/widgets#12"), "retried-acme-widgets-12");
        let long = question_id(&format!("{}-/x#1", "a".repeat(55)));
        assert!(long.len() <= 64 && !long.ends_with('-'), "{long}");
    }
}
