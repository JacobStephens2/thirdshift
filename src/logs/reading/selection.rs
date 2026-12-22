//! Shared naming, Session membership and captured selection ownership.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::{Command, Entry};
use crate::issue::IssueUrl;
use crate::logs::owner;

const COMMAND_PREFIXES: &[(&str, &str)] = &[
    ("Architect run", "architect"),
    ("Pickup run", "pickup"),
    ("Security run", "secure"),
    ("Triage run", "triage"),
    ("Review run", "review"),
    ("Fix run", "fix"),
    ("Release run", "release"),
    ("Scoring run", "scoring"),
    ("Experiment", "experiment"),
    ("Process", "process"),
    ("Steward tick", "steward"),
];

const ENCODED_PATH_PREFIX: &str = "path-bytes:";

pub(in crate::logs) fn path_selector(path: &Path) -> Cow<'_, str> {
    match path.to_str() {
        Some(path) => Cow::Borrowed(path),
        // Resolution compares encoded selectors with paths in the capture.
        None => Cow::Owned(encoded_path(path)),
    }
}

/// The state `status` lists for a legacy History row.
pub(in crate::logs) const LISTED_HISTORY_STATE: &str = "unknown";

fn encoded_path(path: &Path) -> String {
    format!("{ENCODED_PATH_PREFIX}{}", super::catalog::id(path))
}

fn recorded_selector(path: Cow<'_, str>, name: &str) -> String {
    if name.is_empty() {
        path.into_owned()
    } else {
        format!("{path}::{name}")
    }
}

enum Name {
    Path(PathBuf),
    EncodedPath(String),
    Issue { repository: String, number: u64 },
    KindStamp(String),
}

impl Name {
    fn parse(name: &str) -> Result<Self> {
        if Path::new(name).is_absolute() {
            return Ok(Self::Path(name.into()));
        }
        if name.starts_with(ENCODED_PATH_PREFIX) {
            return Ok(Self::EncodedPath(name.into()));
        }
        if name.starts_with("https://") {
            let issue = IssueUrl::parse(name)?;
            return Ok(Self::Issue {
                repository: issue.repo_slug(),
                number: issue.number,
            });
        }
        if let Some((repository, number)) = name.split_once('#') {
            let number = number
                .parse::<std::num::NonZeroU64>()
                .with_context(|| format!("invalid Command name: {name}"))?
                .get();
            if !repository.is_empty() {
                return Ok(Self::Issue {
                    repository: repository.into(),
                    number,
                });
            }
        }
        if let Some((prefix, _)) = name.split_once('-')
            && COMMAND_PREFIXES.iter().any(|(_, known)| *known == prefix)
        {
            return Ok(Self::KindStamp(name.into()));
        }
        bail!("invalid Command name: {name}; use repo#number, an Issue URL or kind-stamp")
    }

    /// A Command that belongs to the machine has no repository to name it by.
    fn matches_repo(&self, repo: Option<&str>) -> bool {
        match self {
            Self::Issue { .. } if repo.is_none() => false,
            Self::Issue { repository, .. } => {
                let repo = repo.unwrap_or_default();
                repo.eq_ignore_ascii_case(repository)
                    || (!repository.contains('/')
                        && repo
                            .rsplit('/')
                            .next()
                            .is_some_and(|name| name.eq_ignore_ascii_case(repository)))
            }
            Self::KindStamp(_) | Self::Path(_) | Self::EncodedPath(_) => true,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(untagged)]
pub(in crate::logs) enum Observation<'a> {
    Record(&'a Command),
    History(&'a super::history::Command),
}

impl<'a> Observation<'a> {
    pub(in crate::logs) fn account(self) -> Option<&'a str> {
        match self {
            Self::Record(command) => command.account.as_deref(),
            Self::History(command) => command.account.as_deref(),
        }
    }

    /// Its record names no repository.
    pub(in crate::logs) fn belongs_to_machine(self) -> bool {
        self.repository().is_none()
    }

    /// The canonical log directory discovery accepted for another account.
    pub(in crate::logs) fn accepted_log_directory(self) -> Option<&'a Path> {
        match self {
            Self::Record(command) => command.inventory.accepted_directory(),
            Self::History(command) => command.inventory.accepted_directory(),
        }
    }

    pub(in crate::logs) fn require_writable(self, action: &str) -> Result<()> {
        if let Some(account) = self.account() {
            bail!("cannot {action}: Command belongs to account {account} and is read-only");
        }
        Ok(())
    }

    fn repository(self) -> Option<&'a str> {
        match self {
            Self::Record(command) => command.record.repository.as_deref(),
            Self::History(command) => Some(&command.repository),
        }
    }

    fn matches(self, name: &Name) -> bool {
        if !name.matches_repo(self.repository()) {
            return false;
        }
        match name {
            Name::EncodedPath(selector) => {
                self.selector().as_ref() == Some(selector)
                    || self.matches_path(|path| path_selector(path) == selector.as_str())
            }
            Name::Path(path) => {
                self.selector().as_deref() == path.to_str()
                    || self.matches_path(|candidate| candidate == path)
            }
            Name::Issue { number, .. } => {
                let issue = match self {
                    Self::Record(command) => command.record.issue.as_ref(),
                    Self::History(command) => command.issue.as_ref(),
                };
                issue.is_some_and(|issue| issue.number == *number)
            }
            Name::KindStamp(name) => match self {
                Self::Record(command) => command.record.name == *name,
                Self::History(command) => command.command_log.as_ref().is_some_and(|path| {
                    let Some(kind) = kind_prefix(&command.kind) else {
                        return false;
                    };
                    super::command_stamp(path)
                        .is_some_and(|(stamp, _)| *name == format!("{kind}-{stamp}"))
                }),
            },
        }
    }

    fn matches_path(self, matches: impl Fn(&Path) -> bool) -> bool {
        match self {
            Self::Record(command) => matches(&command.record_path) || matches(&command.command_log),
            Self::History(command) => command
                .command_log
                .iter()
                .chain(&command.session_logs)
                .any(|path| matches(path)),
        }
    }

    fn ordering(
        self,
    ) -> (
        bool,
        std::cmp::Reverse<Option<chrono::DateTime<chrono::FixedOffset>>>,
    ) {
        let (state, started) = match self {
            Self::Record(command) => (command.state, command.record.started_at.as_str()),
            Self::History(command) => (command.state, command.started_at.as_str()),
        };
        (
            state != "live",
            std::cmp::Reverse(chrono::DateTime::parse_from_rfc3339(started).ok()),
        )
    }

    pub(in crate::logs) fn command_log(self) -> Option<&'a Path> {
        match self {
            Self::Record(command) => Some(&command.command_log),
            Self::History(command) => command.command_log.as_deref(),
        }
    }

    /// A durable selection, including dispatched Runs sharing an outer record.
    pub(in crate::logs) fn selector(self) -> Option<String> {
        let (path, name) = self.selector_parts()?;
        Some(recorded_selector(path_selector(path), name))
    }

    /// What `status` lists for this row as its selector: a record's durable
    /// selector, or a legacy History row's Command log, empty without one.
    pub(in crate::logs) fn listed_selector(self) -> String {
        match self {
            Self::Record(_) => self.selector().unwrap_or_default(),
            Self::History(_) => self
                .command_log()
                .map(|log| path_selector(log).into_owned())
                .unwrap_or_default(),
        }
    }

    /// The state `status` lists for this row: a record's own, while a legacy
    /// History row has no liveness of its own.
    pub(in crate::logs) fn listed_state(self) -> &'a str {
        match self {
            Self::Record(command) => command.state,
            Self::History(_) => LISTED_HISTORY_STATE,
        }
    }

    /// GitHub facts share a machine-wide file. Encode even an actual U+FFFD
    /// in a path so its key cannot be a lossy spelling of another Command.
    pub(in crate::logs) fn github_selector(self) -> Option<String> {
        let (path, name) = self.selector_parts()?;
        let spelling = path.to_string_lossy();
        let key = if spelling.contains(char::REPLACEMENT_CHARACTER) {
            Cow::Owned(encoded_path(path))
        } else {
            spelling
        };
        Some(recorded_selector(key, name))
    }

    fn selector_parts(self) -> Option<(&'a Path, &'a str)> {
        match self {
            Self::Record(command) => Some((&command.record_path, &command.record.name)),
            Self::History(command) => command
                .command_log
                .as_ref()
                .or_else(|| command.session_logs.first())
                .map(|path| (path.as_path(), "")),
        }
    }

    pub(in crate::logs) fn sessions(self) -> Result<Vec<PathBuf>> {
        let (mut paths, issue, kind, inventory) = match self {
            Self::Record(command) => {
                let mut paths = Vec::new();
                for path in command.record.session_references() {
                    let path = crate::logs::session::path(path);
                    if !paths.contains(&path) {
                        paths.push(path);
                    }
                }
                (
                    paths,
                    command.record.issue.as_ref(),
                    command.record.kind.as_str(),
                    &command.inventory,
                )
            }
            Self::History(command) => (
                command.session_logs.clone(),
                command.issue.as_ref(),
                command.kind.as_str(),
                &command.inventory,
            ),
        };
        // A stage can cover several sessions (for example Architecture review
        // and its Resume), so stage references alone are not a log inventory.
        if let Some(log) = self.command_log()
            && owner::decode(log).is_some()
        {
            let prefix = issue
                .map(|issue| issue.number.to_string())
                .or_else(|| kind_prefix(kind).map(String::from))
                .context("cannot name Session traces for this Command kind")?;
            for path in inventory.sessions_of(log, &prefix)? {
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        if let Self::Record(command) = self
            && command.account.is_some()
        {
            let root = command.record_path.parent();
            paths.retain(|path| root.is_some_and(|root| super::contained_session(root, path)));
        }
        Ok(inventory.ordered(paths))
    }

    pub(in crate::logs) fn session(self, kind: &str) -> Result<PathBuf> {
        self.sessions()?
            .into_iter()
            .rev()
            .find(|path| {
                if Path::new(kind).is_absolute() {
                    return *path == Path::new(kind);
                }
                if kind.starts_with(ENCODED_PATH_PREFIX) {
                    return path_selector(path) == kind;
                }
                let Some(session) = owner::decode(path).and_then(|decoded| decoded.session_kind)
                else {
                    return false;
                };
                crate::session::kind::selects(kind, session)
            })
            .with_context(|| format!("no {kind} Session trace for this Command"))
    }
}

/// Old GitHub answers can be used only when their spelling identifies one
/// captured Command. Two different exact keys make the old spelling ambiguous.
pub(super) fn github_aliases(entries: &[Entry]) -> BTreeMap<String, String> {
    fn index(observation: Observation<'_>, owners: &mut BTreeMap<String, Option<String>>) {
        if let Some((path, name)) = observation.selector_parts() {
            let spelling = path.to_string_lossy();
            if spelling.contains(char::REPLACEMENT_CHARACTER) {
                let legacy = recorded_selector(spelling, name);
                let exact = recorded_selector(Cow::Owned(encoded_path(path)), name);
                owners
                    .entry(legacy)
                    .and_modify(|owner| {
                        if owner.as_ref() != Some(&exact) {
                            *owner = None;
                        }
                    })
                    .or_insert(Some(exact));
            }
        }
        if let Observation::Record(command) = observation {
            for child in command.dispatched.iter().chain(&command.children) {
                index(Observation::Record(child), owners);
            }
        }
    }

    let mut owners = BTreeMap::new();
    for entry in entries {
        let observation = match entry {
            Entry::Record(command) => Observation::Record(command),
            Entry::History(command) => Observation::History(command),
        };
        index(observation, &mut owners);
    }
    owners
        .into_iter()
        .filter_map(|(legacy, exact)| exact.map(|exact| (exact, legacy)))
        .collect()
}

fn kind_prefix(kind: &str) -> Option<&'static str> {
    COMMAND_PREFIXES
        .iter()
        .find_map(|&(stored, prefix)| (stored == kind).then_some(prefix))
}

/// A selected Run and its captured outer process/record. Child refusal is an
/// observation of the enclosing Run/Spec, independent of signal authority.
#[derive(Clone, Copy)]
pub(in crate::logs) struct Selection<'a> {
    pub(in crate::logs) observation: Observation<'a>,
    pub(in crate::logs) owner: Option<&'a Command>,
    pub(in crate::logs) child_owner: Option<&'a Command>,
}

impl Selection<'_> {
    pub(in crate::logs) fn security_details(self) -> bool {
        self.owner
            .is_some_and(|owner| owner.record.kind == "Security run")
            || match self.observation {
                Observation::Record(command) => command.record.kind == "Security run",
                Observation::History(command) => command.kind == "Security run",
            }
    }

    pub(in crate::logs) fn stop_target(self, input: &str) -> Result<PathBuf> {
        self.observation.require_writable("stop")?;
        if let Some(owner) = self.child_owner {
            bail!(
                "cannot stop {input}: child Ticket run; stop {} {} instead",
                crate::logs::display_name(&owner.record.kind),
                owner.record.name
            );
        }
        match self.observation {
            Observation::Record(command) if command.state == "live" => Ok(self
                .owner
                .context("Command has no owner")?
                .record_path
                .clone()),
            Observation::Record(command) => bail!(
                "cannot stop {input}: Command {}{}",
                command.state,
                command
                    .record
                    .outcome
                    .as_ref()
                    .map(|outcome| format!(": {outcome}"))
                    .unwrap_or_default()
            ),
            Observation::History(command) => {
                bail!("cannot stop {input}: Command {}", command.state)
            }
        }
    }

    /// Outcomes precede final output. Recheck the captured process, not state.
    pub(in crate::logs) fn process_exited(self) -> bool {
        self.owner
            .is_none_or(|command| !super::Writer::capture(&command.record).live())
    }

    pub(in crate::logs) fn reader(self, path: PathBuf) -> super::Reader {
        let reader = super::Reader::captured(path, self.owner, false);
        match self.observation.accepted_log_directory() {
            Some(root) => reader.under_accepted(root),
            None => reader,
        }
    }
}

fn records<'a>(
    command: &'a Command,
    outer: &'a Command,
    enclosing: &'a Command,
    found: &mut Vec<Selection<'a>>,
) {
    found.push(Selection {
        observation: Observation::Record(command),
        owner: Some(outer),
        child_owner: command.record.parent_record.as_ref().map(|_| enclosing),
    });
    for dispatch in &command.dispatched {
        records(dispatch, outer, dispatch, found);
    }
    for child in &command.children {
        records(child, outer, enclosing, found);
    }
}

pub(super) fn resolve<'a>(entries: &'a [Entry], input: &str) -> Result<Selection<'a>> {
    resolve_iter(entries, input)
}

pub(super) fn resolve_iter<'a, I>(entries: I, input: &str) -> Result<Selection<'a>>
where
    I: IntoIterator<Item = &'a Entry>,
{
    let name = Name::parse(input)?;
    let mut candidates = Vec::new();
    for entry in entries {
        match entry {
            Entry::Record(command) => records(command, command, command, &mut candidates),
            Entry::History(command) => candidates.push(Selection {
                observation: Observation::History(command),
                owner: None,
                child_owner: None,
            }),
        }
    }
    let repositories: BTreeSet<_> = candidates
        .iter()
        .filter(|command| name.matches_repo(command.observation.repository()))
        .filter_map(|command| command.observation.repository())
        .map(str::to_ascii_lowercase)
        .collect();
    if matches!(&name, Name::Issue { repository, .. } if !repository.contains('/'))
        && repositories.len() > 1
    {
        bail!(
            "ambiguous Command name {input}; matching repositories: {}",
            repositories.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    candidates.retain(|command| command.observation.matches(&name));
    if matches!(name, Name::KindStamp(_)) {
        let repositories: BTreeSet<_> = candidates
            .iter()
            .map(|command| crate::logs::place(command.observation.repository()))
            .collect();
        if repositories.len() > 1 {
            bail!(
                "ambiguous Command name {input}; matching repositories: {}",
                repositories.into_iter().collect::<Vec<_>>().join(", ")
            );
        }
    }
    // A bare record/log path names its outer Command before any dispatched Run.
    // Named selectors still prefer live/latest; suffixed paths are already exact.
    if !matches!(name, Name::Path(_) | Name::EncodedPath(_)) {
        candidates.sort_by_key(|command| {
            (
                command.observation.account().is_some(),
                command.observation.ordering(),
            )
        });
    }
    candidates
        .into_iter()
        .next()
        .with_context(|| format!("no Command matches {input}"))
}

fn latest_event(command: &Command) -> Option<String> {
    if command.state != "live" {
        return None;
    }
    let events = crate::logs::session::tail_events(command.record.session_log.as_ref()?).ok()?;
    let harness = crate::harness::Harness::named(&command.record.harness)?;
    latest_session_event(&events, harness)
}

pub(in crate::logs) fn latest_session_event(
    events: &[String],
    harness: crate::harness::Harness,
) -> Option<String> {
    let mut stream = harness.adapter().interpretation(Path::new(""), "");
    let event = events
        .iter()
        .flat_map(|line| stream.condense(line))
        .last()?;
    let event = event
        .strip_prefix("$ ")
        .map_or_else(|| event.clone(), |command| format!("Bash: {command}"));
    Some(event.lines().collect::<Vec<_>>().join(" "))
}

#[derive(Serialize)]
#[serde(untagged)]
pub(in crate::logs) enum Detailed<'a> {
    Record(Box<Details<'a>>),
    History(Box<super::history::Command<DetailPath<'static>>>),
}

/// A path or exact selector as carried by the version-1 details response.
#[derive(Serialize)]
#[serde(transparent)]
pub(in crate::logs) struct DetailPath<'a>(Cow<'a, str>);

impl DetailPath<'static> {
    fn from_owned(path: PathBuf) -> Self {
        let text = match path.into_os_string().into_string() {
            Ok(path) => path,
            Err(path) => encoded_path(Path::new(&path)),
        };
        Self(Cow::Owned(text))
    }
}

/// The detailed view adds each Run's complete Session list and a live event,
/// retaining the status reader's version 1 field names.
#[derive(Serialize)]
pub(in crate::logs) struct Details<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<&'a str>,
    #[serde(flatten)]
    record: &'a crate::logs::command_record::CommandRecord,
    state: &'static str,
    health: &'a Option<super::Health>,
    usual_ranges: &'a std::collections::BTreeMap<String, super::UsualRange>,
    stage: &'a Option<super::CurrentStage>,
    source: &'static str,
    command_log: DetailPath<'a>,
    session_logs: Vec<DetailPath<'static>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_event: Option<String>,
    children: Vec<Details<'a>>,
    dispatched: Vec<Details<'a>>,
}

impl<'a> Details<'a> {
    fn new(command: &'a Command) -> Result<Self> {
        Ok(Self {
            account: command.account.as_deref(),
            record: &command.record,
            state: command.state,
            health: &command.health,
            usual_ranges: &command.usual_ranges,
            stage: &command.stage,
            source: command.source,
            command_log: DetailPath(path_selector(&command.command_log)),
            session_logs: Observation::Record(command)
                .sessions()?
                .into_iter()
                .map(DetailPath::from_owned)
                .collect(),
            latest_event: latest_event(command),
            children: command
                .children
                .iter()
                .map(Self::new)
                .collect::<Result<_>>()?,
            dispatched: command
                .dispatched
                .iter()
                .map(Self::new)
                .collect::<Result<_>>()?,
        })
    }
}

impl<'a> Observation<'a> {
    pub(in crate::logs) fn details(self) -> Result<Detailed<'a>> {
        Ok(match self {
            Self::Record(command) => Detailed::Record(Box::new(Details::new(command)?)),
            Self::History(command) => {
                let mut details = command.clone();
                details.session_logs = self.sessions()?;
                Detailed::History(Box::new(details.map_log_paths(DetailPath::from_owned)))
            }
        })
    }
}

impl Command {
    /// The key persisted in this Command record's own Dismissal sidecar.
    pub(in crate::logs) fn dismissal_key(&self) -> String {
        recorded_selector(self.record_path.to_string_lossy(), &self.record.name)
    }

    pub(in crate::logs) fn selector_label(&self) -> String {
        let file = self
            .record_path
            .file_name()
            .unwrap_or(self.record_path.as_os_str());
        recorded_selector(file.to_string_lossy(), &self.record.name)
    }

    pub(in crate::logs) fn sessions(&self) -> Result<Vec<PathBuf>> {
        Observation::Record(self).sessions()
    }
    pub(in crate::logs) fn latest_event(&self) -> Option<String> {
        latest_event(self)
    }
}
