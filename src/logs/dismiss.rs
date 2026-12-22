//! Dismiss an Inbox row from the CLI or Console, or take a dismissal back, keeping
//! each dismissal beside its Command record as a Stop request is kept.

use std::collections::{BTreeMap, btree_map::Entry};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::reading::{Group, InboxItem, NeedsYouKind, Observation, Snapshot};
use crate::config::UserConfig;
use crate::issue::IssueUrl;
use crate::labels::NEEDS_TRIAGE;

/// The stored kind of a dismissed Ready for review row.
pub(crate) const READY_KIND: &str = "Ready";
/// The source of a dismissal a Steward tick made.
const STEWARD_SOURCE: &str = "steward";

/// One Inbox row a dismissal covers, within its Command record. A dispatched
/// Spec run or Ticket run shares its outer Command's record, so the selector
/// says which of the record's rows this entry covers.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct DismissedRow {
    pub selector: String,
    /// Last kind dismissed; retained for single-kind files and readers.
    pub kind: String,
    #[serde(default)]
    pub kinds: Vec<String>,
    pub who: String,
    pub at: String,
    #[serde(default)]
    pub from_console: bool,
    /// A Steward tick made it, on its own machine.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_steward: bool,
}

impl DismissedRow {
    pub(crate) fn covers(&self, kind: &str) -> bool {
        self.kinds.iter().any(|covered| covered == kind)
    }

    fn source(&self) -> &'static str {
        if self.from_steward {
            STEWARD_SOURCE
        } else if self.from_console {
            "Console"
        } else {
            "CLI"
        }
    }

    pub(crate) fn view(&self, current_kind: Option<&str>) -> DismissalView {
        DismissalView {
            who: self.who.clone(),
            dismissed_at: self.at.clone(),
            source: self.source().to_owned(),
            kind: current_kind.unwrap_or(&self.kind).to_owned(),
            kinds: self.kinds.clone(),
        }
    }
}

/// A row's dismissal as `status --json` reports it: who, when, from where
/// and every kind it covers. `kind` is the current kind, or the last one
/// dismissed while a live row has no problem.
#[derive(Serialize, Deserialize)]
pub(crate) struct DismissalView {
    pub who: String,
    pub dismissed_at: String,
    pub source: String,
    pub kind: String,
    pub kinds: Vec<String>,
}

impl DismissalView {
    pub(crate) fn line(&self) -> String {
        if self.source == STEWARD_SOURCE {
            return format!("dismissed by {} at {}", self.who, self.dismissed_at);
        }
        format!(
            "dismissed by {} from the {} at {}",
            self.who, self.source, self.dismissed_at
        )
    }
}

/// Every dismissal kept beside one Command record.
#[derive(Default, Deserialize, Serialize)]
struct DismissalFile {
    #[serde(default)]
    rows: Vec<DismissedRow>,
}

fn dismissal_path(record: &Path) -> PathBuf {
    record.with_extension("dismiss.json")
}

fn read(record: &Path) -> DismissalFile {
    std::fs::read(dismissal_path(record))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Forget every Dismissal kept beside `record`, as when the row it stands
/// for is gone.
pub(crate) fn forget(record: &Path) -> Result<()> {
    write(record, &DismissalFile::default())
}

/// The dismissal covering this record's row, if one names its selector.
pub(crate) fn covering(record: &Path, selector: &str) -> Option<DismissedRow> {
    Captured::read(record).covering(selector).cloned()
}

/// One read of a Command record's dismissals, shared by all of its Inbox rows.
pub(super) struct Captured {
    rows: Vec<DismissedRow>,
}

impl Captured {
    pub(super) fn read(record: &Path) -> Self {
        let mut rows = read(record).rows;
        for row in &mut rows {
            // Dismissals written before kinds accumulated covered one kind.
            if !row.covers(&row.kind) {
                row.kinds.push(row.kind.clone());
            }
        }
        Self { rows }
    }

    pub(super) fn covering(&self, selector: &str) -> Option<&DismissedRow> {
        self.rows.iter().find(|row| row.selector == selector)
    }
}

fn write(record: &Path, file: &DismissalFile) -> Result<()> {
    let path = dismissal_path(record);
    if file.rows.is_empty() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| {
                format!("could not remove the dismissal beside {}", record.display())
            }),
        };
    }
    let parent = path.parent().context("Command record has no directory")?;
    // A row no Command record stands behind keeps its Dismissal in a folder
    // of its own, made on its first Dismissal.
    std::fs::create_dir_all(parent)
        .with_context(|| format!("could not create {}", parent.display()))?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(&serde_json::to_vec(&file)?)?;
    staged
        .persist(&path)
        .map(|_| ())
        .with_context(|| format!("could not keep the dismissal beside {}", record.display()))
}

/// One Inbox row holding the named Command: where to record and report the
/// dismissal, the kind a dismissal would cover, and every record-backed row
/// it stands for. A row read from history stands for no record.
struct DismissalTarget {
    /// None for a Command that belongs to the machine.
    repository: Option<String>,
    name: String,
    subject: String,
    group: Group,
    kind: String,
    members: Vec<(PathBuf, String)>,
    dismissed: bool,
}

fn row_for(
    snapshot: &Snapshot,
    github: &super::github::Kept,
    input: &str,
    days: i64,
    request: &Request,
) -> Result<DismissalTarget> {
    let selected = snapshot.resolve(input)?;
    selected.observation.require_writable("dismiss")?;
    let record = match selected.observation {
        Observation::Record(command) => &command.record,
        Observation::History(_) => {
            bail!("cannot dismiss {input}: row has no Command record");
        }
    };
    let name = record.name.clone();
    let mut target = DismissalTarget {
        repository: record.repository.clone(),
        subject: match &record.issue {
            Some(issue) => format!("{} #{}", record.kind, issue.number),
            None => name.clone(),
        },
        name,
        group: Group::History,
        kind: String::new(),
        members: Vec::new(),
        dismissed: false,
    };
    let selector = selected
        .observation
        .selector()
        .with_context(|| format!("cannot dismiss {input}: row has no Command record"))?;
    let found = snapshot.evaluate_inbox(days, github).into_target(&selector);
    let steward = request.actor.is_steward();
    if steward
        && !found
            .as_ref()
            .is_some_and(|row| row.group == Group::NeedsYou)
    {
        return Err(StewardBlock::NoLongerWaiting(input.to_owned()).into());
    }
    let found = found.with_context(|| {
        format!("cannot dismiss {input}: row is not in Needs you or Ready for review")
    })?;
    // A waiting Security finding is not resolved work. Dismissing the failure
    // it came with leaves this kind, and the Day shift is who dismisses it.
    if steward && found.needs_you_kind == Some(NeedsYouKind::Finding) {
        return Err(StewardBlock::Finding(input.to_owned()).into());
    }
    let current = steward.then(crate::github::GitHub::new);
    let mut checked = BTreeMap::new();
    for item in std::iter::once(&found).chain(found.collapsed.iter()) {
        let Observation::Record(command) = item.command else {
            bail!("cannot dismiss {input}: row has no Command record");
        };
        item.command.require_writable("dismiss")?;
        // A Dismissal covers every Command this row represents. Confirm
        // each linked issue before writing any part of a steward Dismissal.
        if let (Some(current), Some(issue)) = (&current, &command.record.issue) {
            let issue = IssueUrl::parse(&issue.url)?;
            if let Entry::Vacant(entry) = checked.entry(issue.identity()) {
                let read = current.issue(&issue)?;
                if !read.is_open {
                    return Err(StewardBlock::Closed(issue.identity().to_string()).into());
                }
                if read.labels.has(crate::claim::AGENT_FAILED) {
                    return Err(StewardBlock::Unresolved(issue.identity().to_string()).into());
                }
                entry.insert(read);
            }
        }
        target
            .members
            .push((command.record_path.clone(), command.dismissal_key()));
    }
    if let Some(current) = &current {
        for url in &found.triage_issues {
            let issue = IssueUrl::parse(url)?;
            let read = match checked.entry(issue.identity()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(current.issue(&issue)?),
            };
            if read.is_open && read.labels.has(NEEDS_TRIAGE) {
                return Err(StewardBlock::Triage(issue.identity().to_string()).into());
            }
        }
    }
    // Taking a dismissal back works wherever the row now is, so only a
    // dismissal names a kind.
    let kind = match found.group {
        Group::NeedsYou => Some(
            found
                .needs_you_kind
                .map(|kind| kind.title().to_owned())
                .with_context(|| format!("cannot dismiss {input}: row has no Needs you kind"))?,
        ),
        Group::ReadyForReview => Some(READY_KIND.to_owned()),
        Group::Landing | Group::Working | Group::Done | Group::Resolved | Group::History => None,
    };
    target.kind = match kind {
        Some(kind) => kind,
        None if request.undo => String::new(),
        None => {
            bail!(
                "cannot dismiss {input}: row is in {}, not Needs you or Ready for review",
                found.group.title()
            );
        }
    };
    target.group = found.group;
    target.dismissed = found.dismissal.is_some();
    Ok(target)
}

/// The target of a Dismissal of a row no Command backs, from its typed
/// facts: the file its Dismissal is kept beside and what the Activity log
/// calls it. The Day shift alone dismisses these rows.
fn generated_target(
    row: &super::status::generated::Row,
    input: &str,
    request: &Request,
) -> Result<DismissalTarget> {
    let dismissible = row
        .dismissible()
        .with_context(|| format!("cannot dismiss {input}: row has no Command record"))?;
    if request.actor.is_steward() {
        return Err(StewardBlock::Generated(input.to_owned()).into());
    }
    let group = row.group();
    if !request.undo && group != Group::NeedsYou {
        bail!(
            "cannot dismiss {input}: {} is already dismissed",
            row.dismissal_kind().to_lowercase()
        );
    }
    Ok(DismissalTarget {
        repository: row.repository().map(str::to_owned),
        name: input.into(),
        subject: row.dismissal_subject(),
        group,
        kind: row.dismissal_kind().into(),
        members: vec![(dismissible.record.clone(), row.selector().to_owned())],
        dismissed: dismissible.view.is_some(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Dismiss,
    Undo,
}

impl Action {
    /// Availability for an evaluated row, including every collapsed member.
    pub(super) fn for_row(row: &InboxItem<'_>) -> Option<Self> {
        if !std::iter::once(row).chain(&row.collapsed).all(|item| {
            matches!(item.command, Observation::Record(_))
                && item.command.account().is_none()
                && item.command.selector().is_some()
        }) {
            return None;
        }
        if matches!(row.group, Group::NeedsYou | Group::ReadyForReview) {
            Some(Self::Dismiss)
        } else if row.dismissal.is_some() {
            Some(Self::Undo)
        } else {
            None
        }
    }
}

/// Command details uses the same row and collapse selection as a request.
pub(super) fn action(
    snapshot: &Snapshot,
    github: &super::github::Kept,
    input: &str,
    days: i64,
) -> Option<Action> {
    let selected = snapshot.resolve(input).ok()?;
    if !matches!(selected.observation, Observation::Record(_)) {
        return None;
    }
    let selector = selected.observation.selector()?;
    let row = snapshot
        .evaluate_inbox(days, github)
        .into_target(&selector)?;
    Action::for_row(&row)
}

pub(crate) struct Request {
    pub actor: super::Actor,
    pub undo: bool,
}

/// Fresh state that prevented a steward Dismissal before any record changed.
#[derive(Debug)]
pub(crate) enum StewardBlock {
    NoLongerWaiting(String),
    Closed(String),
    Unresolved(String),
    Triage(String),
    Finding(String),
    Generated(String),
}

impl std::fmt::Display for StewardBlock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoLongerWaiting(selector) => {
                write!(formatter, "{selector} is no longer in Needs you")
            }
            Self::Closed(issue) => write!(formatter, "{issue} is closed"),
            Self::Unresolved(issue) => write!(formatter, "{issue} still has agent-failed"),
            Self::Triage(issue) => write!(formatter, "{issue} still has needs-triage"),
            Self::Finding(selector) => write!(
                formatter,
                "{selector} is a Security finding still waiting for the Day shift"
            ),
            Self::Generated(selector) => {
                write!(formatter, "{selector} needs a Day shift Dismissal")
            }
        }
    }
}

impl std::error::Error for StewardBlock {}

#[derive(Deserialize)]
pub(crate) struct Change {
    name: String,
    group: Option<Group>,
    dismissal: Option<DismissalView>,
}

impl Change {
    fn print(&self, json: bool) {
        if json {
            println!("{}", self.json());
        } else if self.dismissal.is_some() {
            println!(
                "dismissed {} from {}",
                self.name,
                self.group.map(Group::title).unwrap_or("Inbox")
            );
        } else {
            println!("took back the dismissal of {}", self.name);
        }
    }

    pub(crate) fn json(&self) -> serde_json::Value {
        match &self.dismissal {
            Some(dismissal) => serde_json::json!({
                "version": 1, "name": self.name, "group": self.group,
                "dismissal": dismissal,
            }),
            None => serde_json::json!({"version": 1, "name": self.name, "undone": true}),
        }
    }
}

fn activity_write(config: &UserConfig, repository: Option<&str>, line: &str) -> Result<()> {
    let path = super::home_under(&config.logs_dir, repository).join(super::activity::FILE);
    let mut file = super::activity::open(&path)?;
    writeln!(
        file,
        "{} {line}",
        chrono::Local::now().format(super::activity::TIME_FORMAT)
    )
    .with_context(|| format!("could not keep {}", path.display()))
}

pub fn dismiss(input: &str, undo: bool, json: bool) -> Result<()> {
    let change = request(
        input,
        Request {
            actor: super::Actor::cli("dismissal")?,
            undo,
        },
    )?;
    change.print(json);
    Ok(())
}

pub(crate) fn print_remote(value: serde_json::Value, json: bool) -> Result<()> {
    let change: Change = serde_json::from_value(value)?;
    change.print(json);
    Ok(())
}

/// Shared mutation: Console callers supply their authenticated account; the CLI
/// supplies its Unix user. Neither caller changes GitHub or the live Command.
pub(crate) fn request(input: &str, request: Request) -> Result<Change> {
    let actor = &request.actor;
    let undo = request.undo;
    let at = chrono::Local::now().to_rfc3339();
    let config = UserConfig::load()?;
    let snapshot = Snapshot::for_user(&config, chrono::Local::now())?;
    let github = super::github::load_for_snapshot(&config.logs_dir, &snapshot);
    // A reservation's or a Steward question's row is read afresh from its
    // owner's state, before any Command record.
    let generated = crate::reservation::inbox::dismissal_target(&config, input)
        .or_else(|| crate::steward::questions::dismissal_target(&config, input));
    let target = match generated {
        Some(row) => generated_target(&row, input, &request)?,
        None => row_for(&snapshot, &github, input, config.inbox_days, &request)?,
    };
    if target.members.is_empty() {
        bail!("cannot dismiss {input}: row has no Command record");
    }
    if undo {
        let mut taken_back = false;
        for (record, selector) in &target.members {
            let mut file = read(record);
            let kept = file.rows.len();
            file.rows.retain(|row| row.selector != *selector);
            if file.rows.len() != kept {
                taken_back = true;
                write(record, &file)?;
            }
        }
        if !taken_back {
            bail!("cannot take back the dismissal of {input}: row is not dismissed");
        }
        activity_write(
            &config,
            target.repository.as_deref(),
            &format!("{} dismissal taken back {actor}", target.subject),
        )?;
        return Ok(Change {
            name: target.name,
            group: Some(target.group),
            dismissal: None,
        });
    }
    let mut dismissal = None;
    for (record, selector) in &target.members {
        let mut file = read(record);
        let mut kinds = covering(record, selector)
            .map(|row| row.kinds)
            .unwrap_or_default();
        if !kinds.contains(&target.kind) {
            kinds.push(target.kind.clone());
        }
        file.rows.retain(|row| row.selector != *selector);
        let row = DismissedRow {
            selector: selector.clone(),
            kind: target.kind.clone(),
            kinds,
            who: actor.who().to_owned(),
            at: at.clone(),
            from_console: actor.is_console(),
            from_steward: actor.is_steward(),
        };
        dismissal.get_or_insert_with(|| row.view(None));
        file.rows.push(row);
        write(record, &file)?;
        crate::scratch::dismiss(record)?;
    }
    activity_write(
        &config,
        target.repository.as_deref(),
        &format!("{} dismissed {actor}", target.subject),
    )?;
    Ok(Change {
        name: target.name,
        group: Some(target.group),
        dismissal,
    })
}
