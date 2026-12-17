//! The Inbox's kept GitHub answer: what the last batched issue/pull request read
//! showed, in one file per machine. `status` reuses it while it is under
//! five minutes old and reads GitHub first when it is missing or older; the
//! Console refreshes the same file once a minute. A row that has reached
//! the History page keeps what GitHub last showed and is not read again.
//! The reads never write to GitHub.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, FixedOffset, Local, SecondsFormat, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use super::reading::{Snapshot, pull_request_key};
use crate::config::{SignOffHold, UserConfig};
use crate::github::{GitHub, InboxState, IssueState, PullRequestState, QuotaWait};

/// How long `status` reuses the kept answer before reading GitHub again.
pub const FRESH_FOR: Duration = Duration::from_secs(5 * 60);

/// One requested subject, with the Triage wait its label observation must follow.
pub(super) struct Subject {
    pub url: String,
    pub triage_since: Option<DateTime<FixedOffset>>,
}

pub(super) struct FindingSubject {
    pub row: String,
    pub repository: String,
    pub urls: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Findings {
    waits: BTreeMap<String, bool>,
    pub triaged_at: Option<String>,
}

impl Findings {
    pub fn waiting(&self) -> bool {
        self.waits.values().any(|waiting| *waiting)
    }
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(default, alias = "pull_requests")]
    subjects: BTreeMap<String, Option<InboxState>>,
    #[serde(default)]
    history: BTreeMap<String, Option<InboxState>>,
    #[serde(default)]
    findings: BTreeMap<String, Findings>,
    /// Observation times are separate from facts: an unchanged read must
    /// refresh these without waking every open Inbox.
    #[serde(default)]
    answered_at: BTreeMap<String, String>,
    #[serde(default)]
    failure: Option<String>,
    /// The warning at the last refresh, so crossing the age threshold
    /// wakes pages even when the facts and failure are unchanged.
    #[serde(default)]
    warning: Option<String>,
}

/// What the kept answer holds: every issue/pull request read so far, and how old
/// the answer is. `None` age means no answer is kept. A subject GitHub
/// can't resolve keeps `None`: what it last showed is nothing, and a row
/// that has reached History on that is not read again.
#[derive(Default)]
pub struct Kept {
    states: BTreeMap<String, Option<InboxState>>,
    history: BTreeMap<String, Option<InboxState>>,
    findings: BTreeMap<String, Findings>,
    legacy_rows: BTreeMap<String, String>,
    answered_at: BTreeMap<String, String>,
    pub age: Option<Duration>,
    last_answered: Option<DateTime<Utc>>,
    pub failure: Option<String>,
    waits: Vec<QuotaWait>,
}

/// The exact kept facts for a row, including dispatched work and private
/// finding waits, without exposing any private write-up.
#[derive(Serialize)]
pub(super) struct RowAnswer {
    subjects: BTreeMap<String, SubjectAnswer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    findings: Option<FindingAnswer>,
}

/// The cached GitHub fields shared by Inbox rows and `show --json`.
#[derive(Default, Serialize)]
pub(super) struct CommandAnswer {
    /// The row's own pull request, absent when none has been resolved.
    #[serde(rename = "github_state", skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(flatten)]
    pub checks: PullRequestChecks,
    /// Merge or close time, when the pull request stopped waiting.
    #[serde(rename = "github_at", skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// Row-specific facts and observation times, including frozen History.
    #[serde(rename = "github", skip_serializing_if = "Option::is_none")]
    observation: Option<RowAnswer>,
}

/// The pull request facts shown together on Ready for review rows.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct PullRequestChecks {
    #[serde(rename = "github_ci", skip_serializing_if = "Option::is_none")]
    ci: Option<crate::github::InboxCi>,
    #[serde(rename = "github_mergeable", skip_serializing_if = "Option::is_none")]
    mergeable: Option<crate::github::InboxMergeable>,
    #[serde(rename = "github_stale_ci", skip_serializing_if = "Option::is_none")]
    pub stale_ci: Option<String>,
    #[serde(
        rename = "github_sign_off_hold_label_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub sign_off_hold_label_present: Option<bool>,
}

impl PullRequestChecks {
    pub fn ci(&self) -> crate::github::InboxCi {
        self.ci.unwrap_or_default()
    }

    pub fn has_merge_conflict(&self) -> bool {
        self.mergeable == Some(crate::github::InboxMergeable::Conflicting)
    }

    pub fn needs_fix(&self) -> bool {
        self.ci() == crate::github::InboxCi::Red || self.has_merge_conflict()
    }
}

#[derive(Serialize)]
struct SubjectAnswer {
    facts: Option<InboxState>,
    answered_at: Option<String>,
}

#[derive(Serialize)]
struct FindingAnswer {
    #[serde(flatten)]
    facts: Findings,
    answered_at: Option<String>,
}

impl Kept {
    pub(super) fn command_answer(
        &self,
        row: &str,
        pull_request: Option<&str>,
        urls: Vec<&str>,
    ) -> CommandAnswer {
        let state = pull_request.and_then(|url| self.pull_request(row, url));
        CommandAnswer {
            state: state.map(|state| state.state.to_string()),
            checks: PullRequestChecks {
                ci: state.map(|state| state.ci),
                mergeable: state.map(|state| state.mergeable),
                stale_ci: state.and_then(PullRequestState::stale_ci),
                sign_off_hold_label_present: None,
            },
            at: state
                .and_then(PullRequestState::event_time)
                .map(str::to_owned),
            observation: self.row_answer(row, urls),
        }
    }

    pub(super) fn sign_off_hold_label(
        &self,
        row: &str,
        url: &str,
        cause: &str,
        now: DateTime<Local>,
    ) -> Option<(bool, DateTime<Local>)> {
        let hold = SignOffHold::from_cause(cause)?;
        let key = self.subject_key(row, url);
        let expires = label_fresh_until(self.answered_at.get(key)?)?.with_timezone(&Local);
        if expires <= now {
            return None;
        }
        let present = self.pull_request(row, url)?.label_presence(&hold.label)?;
        Some((present, expires))
    }

    pub(super) fn row_answer(&self, row: &str, urls: Vec<&str>) -> Option<RowAnswer> {
        let subjects: BTreeMap<_, _> = urls
            .into_iter()
            .filter_map(|url| {
                let key = self.subject_key(row, url);
                let facts = self.history.get(key).or_else(|| self.states.get(url))?;
                Some((
                    url.to_owned(),
                    SubjectAnswer {
                        facts: facts.clone(),
                        answered_at: self.answered_at.get(key).cloned(),
                    },
                ))
            })
            .collect();
        let findings = self.finding_entry(row).map(|(key, facts)| FindingAnswer {
            facts: facts.clone(),
            answered_at: self.answered_at.get(key).cloned(),
        });
        (!subjects.is_empty() || findings.is_some()).then_some(RowAnswer { subjects, findings })
    }

    fn subject_key<'a>(&'a self, row: &str, url: &'a str) -> &'a str {
        self.frozen_key(row, url).unwrap_or(url)
    }

    fn frozen_key(&self, row: &str, url: &str) -> Option<&str> {
        std::iter::once(row)
            .chain(self.legacy_rows.get(row).map(String::as_str))
            .find_map(|row| {
                self.history
                    .get_key_value(&format!("{row}::{url}"))
                    .or_else(|| self.history.get_key_value(row))
                    .map(|(key, _)| key.as_str())
            })
    }

    fn finding_entry(&self, row: &str) -> Option<(&String, &Findings)> {
        self.findings.get_key_value(row).or_else(|| {
            self.legacy_rows
                .get(row)
                .and_then(|legacy| self.findings.get_key_value(legacy))
        })
    }

    pub(super) fn findings(&self, row: &str) -> Option<&Findings> {
        self.finding_entry(row).map(|(_, facts)| facts)
    }

    pub fn last_answered_at(&self) -> Option<String> {
        self.last_answered
            .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true))
    }

    pub fn quota_wait(&self) -> Option<String> {
        QuotaWait::pass_reason(&self.waits)
    }

    pub fn warning(&self) -> Option<String> {
        let mut reasons = Vec::new();
        if let Some(reason) = QuotaWait::warning(&self.waits) {
            reasons.push(reason);
        }
        if self.age.is_none_or(|age| age > FRESH_FOR)
            && let Some(failure) = &self.failure
        {
            reasons.push(format!("latest read failed: {failure}"));
        }
        if reasons.is_empty() {
            return None;
        }
        let reason = reasons.join("; ");
        Some(match self.last_answered {
            Some(at) => format!(
                "GitHub last answered at {}; {reason}",
                crate::local_time::stamp(&at)
            ),
            None => format!("GitHub has not answered yet; {reason}"),
        })
    }

    /// An open Inbox must learn when an answer becomes stale or a Quota wait resets.
    pub fn next_warning_change(&self) -> Option<Duration> {
        let freshness = self
            .age
            .and_then(|age| (age <= FRESH_FOR).then(|| FRESH_FOR - age + Duration::from_millis(1)));
        let now = Utc::now();
        let reset = self
            .waits
            .iter()
            .filter_map(|wait| {
                (wait.reset_at() - now)
                    .to_std()
                    .ok()
                    .filter(|delay| !delay.is_zero())
            })
            .min();
        freshness.into_iter().chain(reset).min()
    }

    fn state(&self, row: &str, url: &str) -> Option<&InboxState> {
        self.history
            .get(self.subject_key(row, url))
            .or_else(|| self.states.get(url))
            .and_then(Option::as_ref)
    }

    pub fn pull_request(&self, row: &str, url: &str) -> Option<&PullRequestState> {
        match self.state(row, url)? {
            InboxState::PullRequest(state) => Some(state),
            InboxState::Issue(_) => None,
        }
    }

    pub fn issue(&self, row: &str, url: &str) -> Option<&IssueState> {
        match self.state(row, url)? {
            InboxState::Issue(state) => Some(state),
            InboxState::PullRequest(_) => None,
        }
    }

    pub fn has_answer(&self, url: &str) -> bool {
        self.states.contains_key(url)
    }

    pub fn is_frozen(&self, row: &str, url: &str) -> bool {
        self.frozen_key(row, url).is_some()
    }

    /// Preserve a History row's facts before another row refreshes the same
    /// issue or pull request. The selector distinguishes continuations and dispatches.
    pub fn freeze(&mut self, row: String, url: &str) {
        if let Some(state) = self.states.get(url) {
            let key = format!("{row}::{url}");
            if let Some(at) = self.answered_at.get(url).cloned() {
                self.answered_at.entry(key.clone()).or_insert(at);
            }
            self.history.entry(key).or_insert_with(|| state.clone());
        }
    }
}

/// The kept answer's file: one per machine, beside the logs rather than
/// among any Command's files, since it is a copy of GitHub, not something
/// a Command did.
pub fn path(logs_dir: &Path) -> PathBuf {
    logs_dir.join("github-inbox.json")
}

/// Only github-inbox.changed wakes pages. The answer itself also keeps
/// History bookkeeping, which can change without changing an Inbox row.
pub fn bookkeeping(path: &Path, logs_dir: &Path) -> bool {
    path.parent() == Some(logs_dir)
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                matches!(name, "github-inbox.json" | "github-inbox.refreshed")
                    || name.starts_with(".github-inbox-")
            })
}

/// The kept answer, whatever its age. A missing or unreadable file keeps
/// nothing, so the next read starts over.
pub fn load(logs_dir: &Path) -> Kept {
    let path = path(logs_dir);
    let file = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
        .filter(|file| matches!(file.version, 1 | 2));
    match file {
        Some(file) => {
            let modified = std::fs::metadata(path.with_extension("refreshed"))
                // Version 1 used the answer's file time before it had a
                // separate freshness marker. Version 2 may hold only a failure.
                .or_else(|error| {
                    if file.version == 1 {
                        std::fs::metadata(&path)
                    } else {
                        Err(error)
                    }
                })
                .and_then(|metadata| metadata.modified())
                .ok();
            Kept {
                states: file.subjects,
                history: file.history,
                findings: file.findings,
                legacy_rows: BTreeMap::new(),
                answered_at: file.answered_at,
                age: modified.and_then(|at| at.elapsed().ok()),
                last_answered: modified.map(DateTime::from),
                failure: file.failure,
                waits: GitHub::new().quota_waits().unwrap_or_default(),
            }
        }
        None => Kept {
            waits: GitHub::new().quota_waits().unwrap_or_default(),
            ..Kept::default()
        },
    }
}

pub(super) fn load_for_snapshot(logs_dir: &Path, snapshot: &Snapshot) -> Kept {
    let mut kept = load(logs_dir);
    if !kept.history.is_empty() || !kept.findings.is_empty() {
        kept.legacy_rows = snapshot.github_aliases();
    }
    kept
}

/// The kept pull-request facts by URL, keyed by [`pull_request_key`]. Unlike [`load`], this reads the file alone: no GitHub
/// read and no quota check. A History row's frozen answer stands in only
/// for a pull request with no current one.
pub(super) fn kept_pull_requests(logs_dir: &Path) -> BTreeMap<String, PullRequestState> {
    let Some(file) = std::fs::read(path(logs_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
        .filter(|file| matches!(file.version, 1 | 2))
    else {
        return BTreeMap::new();
    };
    let mut kept = BTreeMap::new();
    // Only `row::url` keys name their pull request; legacy row-only keys do not.
    let frozen = file.history.into_iter().filter_map(|(key, state)| {
        let (_, url) = key.rsplit_once("::")?;
        Some((pull_request_key(url), state?))
    });
    let current = file
        .subjects
        .into_iter()
        .filter_map(|(url, state)| Some((pull_request_key(&url), state?)));
    for (url, state) in frozen.chain(current) {
        if let InboxState::PullRequest(state) = state {
            kept.insert(url, state);
        }
    }
    kept
}

/// Refresh without an age gate, even when no page is open. All this work,
/// including the blocking GitHub adapter, belongs off the Console's async thread.
pub fn poll() -> Result<()> {
    let config = UserConfig::load()?;
    crate::reservation::inbox::refresh(&config);
    let snapshot = Snapshot::for_user(&config, chrono::Local::now())?;
    refresh(&snapshot, &config, Duration::ZERO)?;
    Ok(())
}

/// Read GitHub unless the kept answer is still fresh, and keep
/// the merged answer. A failed read keeps the last answer, however old.
/// Only reads; nothing here writes to GitHub.
pub(super) fn refresh(
    snapshot: &Snapshot,
    config: &UserConfig,
    fresh_for: Duration,
) -> Result<Kept> {
    let mut kept = load_for_snapshot(&config.logs_dir, snapshot);
    if !snapshot
        .evaluate_inbox(config.inbox_days, &kept)
        .refresh_work()
        .has_remote_reads()
    {
        return Ok(kept);
    }
    // Serialize readers across status and Console processes. A busy reader
    // already owns the refresh; status can show the kept answer immediately.
    std::fs::create_dir_all(&config.logs_dir)?;
    let Some(_lock) =
        crate::github::quota::try_lock_exclusive(&config.logs_dir.join(".github-inbox-lock"))?
    else {
        return Ok(kept);
    };
    kept = load_for_snapshot(&config.logs_dir, snapshot);
    // A pre-lock evaluation is advisory only. Plan from the answer reloaded
    // under the lock; freezes and subjects share these retained row decisions.
    let evaluation = snapshot.evaluate_inbox(config.inbox_days, &kept);
    let work = evaluation.refresh_work();
    // From History on, a row keeps what GitHub last showed and is not read
    // again: only rows with a kept answer are frozen, so the first read
    // still looks up a row that local rules alone would call History.
    for target in &work.freezes {
        kept.freeze(target.row.clone(), &target.url);
    }
    let subjects = &work.subjects;
    let findings = &work.findings;
    if QuotaWait::warning(&kept.waits).is_some() {
        // A factory call may have learned this wait outside the Inbox. Keep
        // the warning marker in sync so open pages learn about it too.
        save(&config.logs_dir, &kept, false)?;
        return Ok(kept);
    }
    if kept.age.is_some_and(|age| age < fresh_for) || !work.has_remote_reads() {
        return Ok(kept);
    }
    let github = GitHub::new();
    match github.inbox_quotas() {
        Ok(waits) => kept.waits = waits,
        Err(error) => {
            kept.waits = github.quota_waits().unwrap_or_default();
            kept.failure = Some(format!("{error:#}"));
            save(&config.logs_dir, &kept, false)?;
            return Ok(kept);
        }
    }
    let mut answered = false;
    let mut read_failed = false;
    for chunk in subjects.chunks(100) {
        if QuotaWait::warning(&kept.waits).is_some() {
            break;
        }
        let urls: Vec<_> = chunk.iter().map(|subject| subject.url.clone()).collect();
        match github.inbox_states(&urls) {
            Ok(states) => {
                let answered_at = Utc::now().to_rfc3339();
                let mut comparisons = Vec::new();
                for subject in chunk {
                    let url = &subject.url;
                    let mut state = states.get(url).cloned();
                    if let Some(InboxState::PullRequest(pull)) = &mut state
                        && let Some(comparison) =
                            pull.keep_inbox_base(kept.states.get(url).and_then(Option::as_ref))
                    {
                        comparisons.push((url, comparison));
                    }
                    if let Some(InboxState::Issue(issue)) = &mut state
                        && !issue.needs_triage
                    {
                        issue.triaged_at = match kept.states.get(url) {
                            Some(Some(InboxState::Issue(previous))) if !previous.needs_triage => {
                                previous.triaged_at.clone().filter(|at| {
                                    subject.triage_since.is_none_or(|since| {
                                        DateTime::parse_from_rfc3339(at).is_ok_and(|at| at >= since)
                                    })
                                })
                            }
                            _ => None,
                        }
                        .or_else(|| Some(Utc::now().to_rfc3339()));
                    }
                    kept.states.insert(url.clone(), state);
                    kept.answered_at.insert(url.clone(), answered_at.clone());
                }
                kept.waits = github.quota_waits()?;
                // Give open Inboxes the batched facts before optional REST
                // comparisons. Advance overall freshness at the end as usual.
                save(&config.logs_dir, &kept, false)?;
                for (url, comparison) in comparisons {
                    if let Some(Some(InboxState::PullRequest(pull))) = kept.states.get_mut(url)
                        && let Err(error) = github.refresh_inbox_base(url, pull, comparison)
                    {
                        kept.failure = Some(format!("{url}: {error:#}"));
                        read_failed = true;
                    }
                }
                kept.waits = github.quota_waits()?;
                answered = true;
            }
            Err(error) => {
                kept.waits = github.quota_waits().unwrap_or_default();
                kept.failure = Some(format!("{error:#}"));
                read_failed = true;
                break;
            }
        }
    }
    let mut repositories = BTreeMap::<_, Vec<_>>::new();
    for subject in findings {
        repositories
            .entry(subject.repository.clone())
            .or_default()
            .push(subject);
    }
    for (repository, subjects) in repositories {
        if QuotaWait::warning(&kept.waits).is_some() {
            break;
        }
        // One record must not choose the request path or fail every other read.
        if !crate::github::valid_repo_slug(&repository) {
            continue;
        }
        match github.inbox_findings(&repository) {
            Ok(waits) => {
                for subject in subjects {
                    // Older records did not retain finding URLs. They can only
                    // ask whether any private record in their repository waits.
                    let waits = if subject.urls.is_empty() {
                        waits.clone()
                    } else {
                        subject
                            .urls
                            .iter()
                            .cloned()
                            .map(|url| {
                                let waiting = waits.get(&url).copied().unwrap_or(false);
                                (url, waiting)
                            })
                            .collect()
                    };
                    let mut facts = Findings {
                        waits,
                        triaged_at: None,
                    };
                    if !facts.waiting() {
                        facts.triaged_at = kept
                            .findings(&subject.row)
                            .and_then(|previous| previous.triaged_at.clone())
                            .or_else(|| Some(Utc::now().to_rfc3339()));
                    }
                    kept.answered_at
                        .insert(subject.row.clone(), Utc::now().to_rfc3339());
                    kept.findings.insert(subject.row.clone(), facts);
                }
                answered = true;
            }
            Err(error) => {
                kept.failure = Some(format!("{error:#}"));
                read_failed = true;
                if let Ok(waits) = github.inbox_quotas() {
                    kept.waits = waits;
                }
                break;
            }
        }
        // Includes every paginated request and private-storage discovery, so
        // another repository cannot start a list on an exhausted reserve.
        match github.inbox_quotas() {
            Ok(waits) => kept.waits = waits,
            Err(error) => {
                kept.waits = github.quota_waits().unwrap_or_default();
                kept.failure = Some(format!("{error:#}"));
                read_failed = true;
                break;
            }
        }
    }
    // A successful endpoint cannot erase another endpoint's failure or
    // make its stale facts look freshly read.
    let refreshed = answered && !read_failed;
    if refreshed {
        kept.age = Some(Duration::ZERO);
        kept.last_answered = Some(Utc::now());
        kept.failure = None;
    }
    save(&config.logs_dir, &kept, refreshed)?;
    Ok(kept)
}

fn label_fresh_until(answered_at: &str) -> Option<DateTime<Utc>> {
    answered_at
        .parse::<DateTime<Utc>>()
        .ok()?
        .checked_add_signed(TimeDelta::from_std(FRESH_FOR).ok()?)
}

impl File {
    fn renewed_labels(&self, previous: &Self, now: DateTime<Utc>) -> bool {
        let fresh = |file: &Self, url: &str| {
            file.answered_at
                .get(url)
                .and_then(|at| label_fresh_until(at))
                .is_some_and(|expiry| expiry > now)
        };
        self.subjects.iter().any(|(url, state)| {
            matches!(state, Some(InboxState::PullRequest(pr)) if pr.has_label_observation())
                && fresh(self, url)
                && !fresh(previous, url)
        })
    }
}

fn save(logs_dir: &Path, kept: &Kept, answered: bool) -> Result<()> {
    let path = path(logs_dir);
    let file = File {
        version: 2,
        subjects: kept.states.clone(),
        history: kept.history.clone(),
        findings: kept.findings.clone(),
        answered_at: kept.answered_at.clone(),
        failure: kept.failure.clone(),
        warning: kept.warning(),
    };
    let bytes = serde_json::to_vec(&file)?;
    let previous = std::fs::read(&path).ok();
    let facts_changed = previous
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<File>(bytes).ok())
        .is_none_or(|previous| {
            previous.version != file.version
                || previous.subjects != file.subjects
                || previous.findings != file.findings
                || previous.warning != file.warning
                || file.renewed_labels(&previous, Utc::now())
        });
    // Keep History freezes too, without waking pages for bookkeeping.
    if previous.as_deref() != Some(bytes.as_slice()) {
        let mut tmp = tempfile::Builder::new()
            .prefix(".github-inbox-")
            .tempfile_in(logs_dir)?;
        tmp.write_all(&bytes)?;
        tmp.persist(&path)?;
    }
    let freshness_path = path.with_extension("refreshed");
    if (answered || !freshness_path.exists())
        && let Some(at) = kept.last_answered
    {
        // Also migrate a version-1 answer that used its JSON file time.
        // A failed read must preserve that time, rather than erase it or
        // make the old facts look freshly read.
        let freshness = std::fs::File::create(freshness_path)?;
        freshness.set_modified(at.into())?;
    }
    if facts_changed {
        std::fs::write(path.with_extension("changed"), [])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::SystemTime;

    use crate::harness::{Choice, ChosenBy, Harness};
    use crate::issue::IssueUrl;
    use crate::logs::Work;
    use crate::logs::command_record::{CommandRecord, CommandTree};

    fn refresh_fixture(logs_dir: &Path) -> (Snapshot, UserConfig) {
        let record_path = logs_dir.join("acme/widgets/commands/issue/7.command.json");
        fs::create_dir_all(record_path.parent().unwrap()).unwrap();
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let started_at = DateTime::parse_from_rfc3339("2026-10-19T11:00:00-04:00").unwrap();
        let mut command = CommandRecord::new(
            Work::Run(&issue),
            "stamp",
            &Choice {
                harness: Harness::Claude,
                model: None,
                effort: None,
                chosen_by: ChosenBy::Default,
            },
            started_at,
        );
        command.ended_at = Some("2026-10-19T11:30:00-04:00".into());
        command.outcome = Some("failed".into());
        let tree = CommandTree {
            command,
            dispatched: Vec::new(),
        };
        fs::write(&record_path, serde_json::to_vec(&tree).unwrap()).unwrap();
        fs::write(logs_dir.join("github-inbox.json"), br#"{"version":2}"#).unwrap();
        let refreshed = fs::File::create(logs_dir.join("github-inbox.refreshed")).unwrap();
        refreshed
            .set_modified(SystemTime::now() - Duration::from_secs(1))
            .unwrap();
        let now = DateTime::parse_from_rfc3339("2026-10-19T12:00:00-04:00")
            .unwrap()
            .with_timezone(&chrono::Local);
        let snapshot = Snapshot::load(logs_dir, now).unwrap();
        let root = logs_dir.parent().unwrap();
        let mut config = UserConfig::parse("", &root.join("config.toml"), root).unwrap();
        config.logs_dir = logs_dir.to_path_buf();
        (snapshot, config)
    }

    #[test]
    fn refresh_creates_inbox_lock_with_owner_only_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let logs_dir = dir.path().join("logs");
        let (snapshot, config) = refresh_fixture(&logs_dir);
        let lock_path = logs_dir.join(".github-inbox-lock");
        assert!(!lock_path.exists());

        refresh(&snapshot, &config, FRESH_FOR).unwrap();

        let mode = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "unexpected .github-inbox-lock mode {mode:o}");
    }

    #[test]
    fn refresh_tightens_existing_inbox_lock_to_owner_only_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let logs_dir = dir.path().join("logs");
        let (snapshot, config) = refresh_fixture(&logs_dir);
        let lock_path = logs_dir.join(".github-inbox-lock");
        fs::write(&lock_path, []).unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();

        refresh(&snapshot, &config, FRESH_FOR).unwrap();

        let mode = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "unexpected .github-inbox-lock mode {mode:o}");
    }

    #[test]
    fn refresh_returns_kept_and_tightens_lock_when_already_held() {
        let dir = tempfile::tempdir().unwrap();
        let logs_dir = dir.path().join("logs");
        let (snapshot, config) = refresh_fixture(&logs_dir);
        let lock_path = logs_dir.join(".github-inbox-lock");
        let holder = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();
        holder.lock().unwrap();

        let kept = refresh(&snapshot, &config, Duration::ZERO).unwrap();

        assert!(kept.failure.is_none());
        let mode = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "unexpected .github-inbox-lock mode {mode:o}");
    }
}
