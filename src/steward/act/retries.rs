//! How often the steward has retried each failure: `retries.json` in the
//! fleet directory. A failure is named by its issue, else its Command, so a
//! retry that fails again counts against the same failure. The question a
//! failure past the limit asks takes its id here, on this machine and on a
//! paired one, and keeps an id that is already open.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, Local, NaiveDateTime, TimeDelta};

use super::Outcome;
use crate::console::Started;
use crate::issue::{IssueIdentity, IssueUrl};
use crate::labels::{Edit, READY_FOR_AGENT};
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

/// A detached start can report a skip and still spend a retry. A decision
/// made before the operation (a refusal or a question) spends none.
pub(super) enum Attempted<T> {
    Performed(T),
    Decided(Outcome),
}

use Attempted::{Decided, Performed};

type History = BTreeMap<String, Vec<DateTime<Local>>>;

/// Hold the owning machine's lock from the fresh eligibility checks through
/// the effect, its accounting and the caller's Activity log entry.
pub(super) fn with_attempt(
    fleet: &Path,
    now: DateTime<Local>,
    action: impl FnOnce(Attempt<'_>) -> Result<Outcome>,
) -> Result<Outcome> {
    std::fs::create_dir_all(fleet)?;
    let lock = std::fs::File::create(fleet.join("retries.lock"))?;
    lock.lock()?;
    let path = fleet.join(FILE);
    let retried = read_window(&path, now)?;
    action(Attempt {
        path: &path,
        now,
        retried,
    })
}

/// Combine older spellings of an issue before ordering its current retries.
fn read_window(path: &Path, now: DateTime<Local>) -> Result<History> {
    let stored: History = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("{} is not the steward's retries", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(History::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
    };
    let since = now - TimeDelta::days(WINDOW_DAYS);
    let mut retried = History::new();
    for (key, mut times) in stored {
        times.retain(|at| *at > since);
        if !times.is_empty() {
            let failure = issue_reference(&key).map_or(key, |issue| issue.identity().to_string());
            retried.entry(failure).or_default().extend(times);
        }
    }
    for times in retried.values_mut() {
        times.sort_unstable();
    }
    Ok(retried)
}

/// One action against the history read under the lock.
pub(super) struct Attempt<'a> {
    path: &'a Path,
    now: DateTime<Local>,
    retried: History,
}

impl Attempt<'_> {
    pub(super) fn restart(
        self,
        issue: Option<&IssueUrl>,
        selector: &str,
        command: &str,
        start: impl FnOnce() -> Result<Attempted<Started>>,
    ) -> Result<Attempted<Started>> {
        let failure =
            issue.map_or_else(|| selector.to_owned(), |issue| issue.identity().to_string());
        self.run(Some(failure), command, start)
    }

    pub(super) fn label(
        self,
        edit: &Edit<'_>,
        command: &str,
        apply: impl FnOnce() -> Result<()>,
    ) -> Result<Attempted<()>> {
        let failure = edit
            .puts_on(READY_FOR_AGENT)
            .then(|| edit.issue().identity().to_string());
        self.run(failure, command, || apply().map(Performed))
    }

    fn run<T>(
        mut self,
        failure: Option<String>,
        command: &str,
        operation: impl FnOnce() -> Result<Attempted<T>>,
    ) -> Result<Attempted<T>> {
        let Some(failure) = failure else {
            return operation();
        };
        let times = self.retried.entry(failure.clone()).or_default();
        if times.len() >= LIMIT {
            return Ok(Decided(Outcome::Asked(question(
                &failure, command, times[0],
            ))));
        }
        let result = operation()?;
        if matches!(result, Performed(_)) {
            times.push(self.now);
            let directory = self
                .path
                .parent()
                .context("retries.json has no directory")?;
            std::fs::create_dir_all(directory)?;
            super::super::memory::replace(
                self.path,
                &serde_json::to_string_pretty(&self.retried)?,
            )?;
        }
        Ok(result)
    }
}

fn question(failure: &str, command: &str, oldest: DateTime<Local>) -> Question {
    let since = oldest.format(RETRY_TIME_FORMAT);
    Question {
        id: question_id(failure),
        question: format!(
            "{RETRY_QUESTION_START}{failure} {LIMIT}{TIMES_SINCE}{since}{RETRY_QUESTION_CONTINUATION} \
                 Run `{command}` again, or what should happen to it?"
        ),
        command: Some(command.to_owned()),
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
pub(super) mod tests;
