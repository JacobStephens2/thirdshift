//! Request-owned Console reads and actions for paired Fleet machines.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use chrono::{Local, NaiveDateTime, TimeDelta, Timelike};
use serde::{Deserialize, Serialize};

use super::act::{Outcome, Reach, refused};
use super::check::{self, Section, TIME_FORMAT};
use super::output::{Allowed, issue_reference};
use crate::config::{UserConfig, console::fleet::Entry};
use crate::console::fleet::read::{Failure, Refusal, Remote};
use crate::logs::{
    ActivityLine,
    status::{NeedsYou, StewardRow},
};

const VERSION: u32 = 1;
const CURSORS: &str = "machine-activity.json";

#[derive(Debug, Serialize)]
pub(crate) struct Peer {
    pub name: String,
    #[serde(skip)]
    address: String,
    #[serde(flatten)]
    pub answer: Section<Facts>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Facts {
    version: u32,
    hostname: String,
    since: NaiveDateTime,
    through: NaiveDateTime,
    activity: Section<Vec<ActivityLine>>,
    running: Section<Vec<StewardRow>>,
    pub needs_you: Section<NeedsYou>,
    issues: Vec<String>,
    resources: Section<crate::resources::Measurements>,
}

impl Facts {
    /// Read only this Console's machine. Use its wall clock because this
    /// machine also stamps the Activity log.
    pub fn local(config: &UserConfig, since: Option<NaiveDateTime>) -> Self {
        let now = Local::now().naive_local();
        // Exclude the still-open second so lines appended after the read
        // with that timestamp remain visible to the next tick.
        let through = (now - TimeDelta::seconds(1))
            .with_nanosecond(0)
            .expect("whole second");
        let since = since.unwrap_or(through - TimeDelta::hours(1)).min(through);
        let end = through.format(TIME_FORMAT).to_string();
        let activity = Section::of(
            crate::logs::activity_lines_since(&config.logs_dir, since).map(|mut lines| {
                lines.retain(|line| line.at <= end && check::keeps_activity(&config.steward, line));
                lines
            }),
        );
        let (running, needs_you, _) = check::inbox(config);
        let issues = match &needs_you {
            Section::Read { facts } => facts
                .rows
                .iter()
                .filter_map(|row| row.facts.issue.clone())
                .collect(),
            Section::Unread { .. } => Vec::new(),
        };
        Self {
            version: VERSION,
            hostname: crate::host::name().unwrap_or_else(|| "unknown".into()),
            since,
            through,
            activity,
            running,
            needs_you,
            issues,
            resources: check::resources(config),
        }
    }
}

impl Peer {
    pub fn unread(&self) -> Vec<String> {
        match &self.answer {
            Section::Unread { .. } => vec![self.name.clone()],
            Section::Read { facts } => check::machine_sections(
                &facts.activity,
                &facts.running,
                &facts.needs_you,
                &facts.resources,
            )
            .into_iter()
            .filter(|(_, read)| !read)
            .map(|(section, _)| format!("{} {section}", self.name))
            .collect(),
        }
    }

    pub fn write_text(&self, text: &mut String) {
        let _ = writeln!(text, "\n# Machine: {}", self.name);
        match &self.answer {
            Section::Unread { reason } => {
                let _ = writeln!(text, "unread: {reason}");
            }
            Section::Read { facts } => {
                let _ = writeln!(
                    text,
                    "Activity on {} since {}",
                    facts.hostname,
                    facts.since.format(TIME_FORMAT)
                );
                check::machine_text(
                    text,
                    &facts.activity,
                    &facts.running,
                    &facts.needs_you,
                    &facts.resources,
                );
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    address: String,
    through: NaiveDateTime,
}

fn cursors(fleet: &Path) -> Result<BTreeMap<String, Cursor>> {
    match std::fs::read(fleet.join(CURSORS)) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("invalid Fleet Activity cursors"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error).context("could not read Fleet Activity cursors"),
    }
}

pub(super) fn read(config: &UserConfig) -> Result<Vec<Peer>> {
    if config.console.fleet.is_empty() {
        return Ok(Vec::new());
    }
    let credentials = crate::resend_key::Credentials::read()?;
    let fleet = super::fleet_directory(&crate::config::home()?);
    let previous = cursors(&fleet)?;
    Ok(std::thread::scope(|scope| {
        let previous = &previous;
        let reads: Vec<_> = config
            .console
            .fleet
            .iter()
            .filter(|entry| credentials.has_fleet_token(&entry.name))
            .map(|entry| {
                (
                    entry,
                    scope.spawn(move || read_peer(config, entry, previous)),
                )
            })
            .collect();
        reads
            .into_iter()
            .map(|(entry, read)| Peer {
                name: entry.name.clone(),
                address: entry.address.clone(),
                answer: match read.join() {
                    Ok(answer) => answer,
                    Err(_) => Section::Unread {
                        reason: "Console read did not finish".into(),
                    },
                },
            })
            .collect()
    }))
}

fn read_peer(
    config: &UserConfig,
    entry: &Entry,
    previous: &BTreeMap<String, Cursor>,
) -> Section<Facts> {
    let mut route = "/steward/check?machine=true".to_owned();
    if let Some(cursor) = previous
        .get(&entry.name)
        .filter(|cursor| cursor.address == entry.address)
    {
        let _ = write!(
            route,
            "&since={}",
            cursor.through.format("%Y-%m-%dT%H:%M:%S")
        );
    }
    let result = (|| -> Result<Facts> {
        let remote = Remote::select(config, &entry.name, None)?.context("missing Fleet pairing")?;
        let facts: Facts = serde_json::from_value(remote.without_token(remote.get(&route)?))
            .context("incompatible Fleet check")?;
        ensure!(
            facts.version == VERSION && facts.since <= facts.through,
            "incompatible Fleet check"
        );
        Ok(facts)
    })();
    match result {
        Ok(facts) => Section::Read { facts },
        Err(error) => Section::Unread {
            reason: match Failure::of(&error) {
                Failure::Unavailable => "Console is unreachable or the read failed",
                Failure::Refused => "Console refused the token or its read scope",
                Failure::Incompatible => "Console API needs an update for Fleet checks",
            }
            .into(),
        },
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActionRequest {
    pub action: Allowed,
    tick: String,
    origin: String,
}

impl ActionRequest {
    pub fn execute(self, config: &UserConfig, holder: &str) -> Result<Outcome> {
        self.action.check()?;
        ensure!(
            self.tick.starts_with("steward-")
                && self.tick.len() <= 100
                && self
                    .tick
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-+_".contains(&byte)),
            "invalid Steward tick name"
        );
        ensure!(
            !self.origin.is_empty()
                && self.origin.len() <= 255
                && self
                    .origin
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte)),
            "invalid steward machine name"
        );
        let actor = crate::logs::Actor::fleet_steward(
            &self.tick,
            format!("{} (token {holder})", self.origin),
        );
        super::act::on_owner(config, &self.action, actor)
    }
}

pub(super) fn act(
    config: &UserConfig,
    peers: &[Peer],
    reach: &Reach,
    name: &str,
    action: &Allowed,
) -> Outcome {
    let Some(peer) = peers.iter().find(|peer| peer.name == name) else {
        return refused(None, "machine is not paired in this tick's Fleet check");
    };
    let Section::Read { facts } = &peer.answer else {
        return refused(None, "machine was unread in this tick's Fleet check");
    };
    let eligible = match action {
        Allowed::Retry { row, .. } | Allowed::Rerun { row, .. } | Allowed::Dismiss { row, .. } => {
            matches!(&facts.needs_you, Section::Read { facts } if facts.rows.iter().any(|listed| listed.selector == *row))
        }
        Allowed::Label { issue, .. } => issue_reference(issue).is_ok_and(|issue| {
            reach.names_issue(&issue)
                || facts
                    .issues
                    .iter()
                    .filter_map(|url| crate::issue::IssueUrl::parse(url).ok())
                    .any(|listed| listed.identity() == issue.identity())
        }),
        _ => false,
    };
    if !eligible {
        return refused(
            None,
            "target is outside this machine's Needs you and the Fleet check's agent-failed issues",
        );
    }
    let response = (|| -> Result<Outcome> {
        let remote = Remote::select(config, name, None)?.context("missing Fleet pairing")?;
        ensure!(
            remote.entry.address == peer.address,
            "Fleet pairing changed"
        );
        let mut action = serde_json::to_value(action)?;
        action["reason"] = "Requested by a Steward tick.".into();
        let request = serde_json::json!({
            "action": action,
            "tick": crate::logs::steward_tick_name(&crate::logs::stamp()),
            "origin": crate::host::name().unwrap_or_else(|| "unknown".into()),
        });
        Ok(serde_json::from_value(remote.without_token(
            remote.post_json("/steward/action", &request)?,
        ))?)
    })();
    match response {
        Ok(outcome) => outcome,
        Err(error) => {
            let scope = action
                .scope()
                .expect("eligible remote action has a scope")
                .name();
            let missing = format!("Missing scope: {scope}");
            if error.downcast_ref::<Refusal>().is_some_and(|refusal| {
                refusal.status == reqwest::StatusCode::FORBIDDEN
                    && refusal.message.contains(&missing)
            }) {
                refused(None, missing)
            } else {
                match Failure::of(&error) {
                    Failure::Refused => refused(None, "owning Console refused the token or its scope"),
                    Failure::Incompatible => refused(None, "owning Console API needs an update"),
                    Failure::Unavailable => Outcome::Failed("owning Console did not confirm the action; check its Inbox before retrying".into()),
                }
            }
        }
    }
}

/// Advance a peer only once its Activity was included in a completed tick.
pub(super) fn remember(fleet: &Path, peers: &[Peer]) -> Result<()> {
    if peers.is_empty() {
        return Ok(());
    }
    let mut saved = cursors(fleet)?;
    for peer in peers {
        if let Section::Read { facts } = &peer.answer
            && facts.activity.is_read()
        {
            saved.insert(
                peer.name.clone(),
                Cursor {
                    address: peer.address.clone(),
                    through: facts.through,
                },
            );
        }
    }
    super::memory::replace(&fleet.join(CURSORS), &serde_json::to_string_pretty(&saved)?)
}
