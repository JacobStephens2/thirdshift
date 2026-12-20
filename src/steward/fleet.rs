//! Request-owned Console reads and actions for paired Fleet machines.

use std::fmt::Write as _;

use anyhow::{Context, Result, ensure};
use chrono::{Local, NaiveDateTime};
use serde::{Deserialize, Serialize};

use super::act::{Outcome, Reach, refused};
use super::activity::{self, TIME_FORMAT};
use super::check::{MachineSections, Section};
use super::memory::{Completion, PeerCutoffs, PeerRead};
use super::output::{Allowed, issue_reference};
use crate::config::{UserConfig, console::fleet::Entry};
use crate::console::fleet::read::{Failure, Refusal, Remote};

const VERSION: u32 = 1;

#[derive(Debug, Serialize)]
pub(crate) struct Peer {
    pub name: String,
    #[serde(skip)]
    address: String,
    #[serde(flatten)]
    pub answer: Section<Facts>,
    /// Where an admitted answer's Activity was read through.
    #[serde(skip)]
    through: Option<NaiveDateTime>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Facts {
    version: u32,
    hostname: String,
    since: NaiveDateTime,
    through: NaiveDateTime,
    issues: Vec<String>,
    #[serde(flatten)]
    machine: MachineSections,
}

impl Facts {
    /// Read only this Console's machine. Use its wall clock because this
    /// machine also stamps the Activity log.
    pub fn local(config: &UserConfig, since: Option<NaiveDateTime>) -> Self {
        let activity = activity::Read::at(config, Ok(since), Local::now().naive_local());
        let (machine, _) = MachineSections::read(config, activity.section);
        let issues = match &machine.needs_you {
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
            since: activity.since,
            through: activity.through,
            issues,
            machine,
        }
    }
}

impl Peer {
    /// This machine's Activity read, if it read through its window.
    pub(super) fn activity_read(&self) -> Option<PeerRead<'_>> {
        Some(PeerRead {
            name: &self.name,
            address: &self.address,
            through: self.through?,
        })
    }

    pub fn unread(&self) -> Vec<String> {
        match &self.answer {
            Section::Unread { .. } => vec![self.name.clone()],
            Section::Read { facts } => facts
                .machine
                .unread()
                .map(|section| format!("{} {section}", self.name))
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
                facts.machine.write_text(text);
            }
        }
    }
}

/// Read each configured machine from its Fleet memory cutoff, with the
/// cutoffs a tick's completion advances. No Fleet entries, no cutoffs.
pub(super) fn read(
    config: &UserConfig,
    completion: &Completion,
) -> Result<(Vec<Peer>, Option<PeerCutoffs>)> {
    if config.console.fleet.is_empty() {
        return Ok((Vec::new(), None));
    }
    let credentials = crate::resend_key::Credentials::read()?;
    let cutoffs = completion.peer_cutoffs()?;
    let peers = std::thread::scope(|scope| {
        let reads: Vec<_> = config
            .console
            .fleet
            .iter()
            .map(|entry| {
                let since = cutoffs.since(&entry.name, &entry.address);
                let read = credentials
                    .has_fleet_token(&entry.name)
                    .then(|| scope.spawn(move || read_peer(config, entry, since)));
                (entry, read)
            })
            .collect();
        reads
            .into_iter()
            .map(|(entry, read)| {
                let answer = match read.map(|read| read.join()) {
                    Some(Ok(answer)) => answer,
                    Some(Err(_)) => Section::Unread {
                        reason: "Console read did not finish".into(),
                    },
                    None => Section::Unread {
                        reason: "Console is link-only because it has no Fleet token".into(),
                    },
                };
                let through = match &answer {
                    Section::Read { facts } => {
                        activity::read_through(facts.through, &facts.machine.activity)
                    }
                    Section::Unread { .. } => None,
                };
                Peer {
                    name: entry.name.clone(),
                    address: entry.address.clone(),
                    answer,
                    through,
                }
            })
            .collect()
    });
    Ok((peers, Some(cutoffs)))
}

fn read_peer(config: &UserConfig, entry: &Entry, since: Option<NaiveDateTime>) -> Section<Facts> {
    let mut route = "/steward/check?machine=true".to_owned();
    if let Some(since) = since {
        let _ = write!(route, "&since={}", since.format("%Y-%m-%dT%H:%M:%S"));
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
            matches!(&facts.machine.needs_you, Section::Read { facts } if facts.rows.iter().any(|listed| listed.selector == *row))
        }
        Allowed::Label { issue, .. } => issue_reference(issue).is_ok_and(|issue| {
            reach.names_issue(&issue)
                || facts
                    .issues
                    .iter()
                    .filter_map(|url| crate::issue::IssueUrl::parse(url).ok())
                    .any(|listed| listed.identity() == issue.identity())
        }),
        Allowed::File { .. } | Allowed::Comment { .. } => false,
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
