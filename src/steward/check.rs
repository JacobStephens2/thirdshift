//! `thirdshift steward --check`: the facts a steward tick reads about this
//! machine's fleet, printed once. It starts no session and changes nothing:
//! it never moves `last-tick`, records no Quota wait and refreshes no
//! kept GitHub answer.
//!
//! Each section is read on its own. One that can't be read is reported as
//! unread, the others still print, and the command exits nonzero.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, bail};
use chrono::Local;
use serde::{Deserialize, Serialize};

use super::activity::{LocalRead, Progress, Since, TIME_FORMAT};
use super::memory::{Completion, PeerCutoffs, Pending};
use crate::config::UserConfig;
use crate::config::steward::Settings;
use crate::github::GitHub;
use crate::github::steward::{FailedIssue, Quotas};
use crate::logs::ActivityLine;
use crate::logs::failure_limit::FailureLimitSkip;
use crate::logs::status::{NeedsYou, StewardRow};

/// The JSON document's version.
const VERSION: u32 = 1;

/// One section of the check: its facts, or why they couldn't be read.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub(crate) enum Section<T> {
    Read { facts: T },
    Unread { reason: String },
}

impl<T> Section<T> {
    pub(super) fn of(result: Result<T>) -> Self {
        match result {
            Ok(facts) => Self::Read { facts },
            Err(error) => Self::Unread {
                reason: format!("{error:#}"),
            },
        }
    }

    pub(super) fn is_read(&self) -> bool {
        matches!(self, Self::Read { .. })
    }
}

/// Everything the check read.
#[derive(Debug, Serialize)]
pub(crate) struct Check {
    pub version: u32,
    pub hostname: String,
    /// Local time, as `YYYY-mm-dd HH:MM:SS`.
    pub now: String,
    /// `None` when the saved cutoff couldn't be read. The Activity log
    /// section says why.
    pub since: Option<Since>,
    pub quota: Section<Quotas>,
    pub agent_failed: Section<Vec<FailedIssue>>,
    /// Each Pass kind still skipped at the Failure limit on a repository
    /// on this machine, as its last skip saw it. The Activity log keeps a
    /// repeated skip only once, so this shows it after that line leaves
    /// the window.
    pub failure_limit_skips: Section<Vec<FailureLimitSkip>>,
    #[serde(flatten)]
    pub(super) machine: MachineSections,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub machines: Vec<super::fleet::Peer>,
    /// Lines that matched `steward.ignore` or were routine idle skips.
    pub left_out: usize,
}

/// What a check read that a scheduled tick's completion advances by.
struct Observed {
    local: Progress,
    peers: Option<PeerCutoffs>,
}

impl Check {
    /// Read every section for `config`, whose `steward.owners` must name
    /// someone. It changes nothing: Fleet memory is only read.
    pub fn read(config: &UserConfig) -> Result<Self> {
        let directory = super::fleet_directory(&crate::config::home()?);
        Ok(Self::read_fleet(config, &Completion::read(&directory))?.0)
    }

    /// A scheduled tick's check, under its lock, with the completion only
    /// the tick can publish. A completion it can't read or decode fails the
    /// tick before its session.
    pub(super) fn for_tick(config: &UserConfig, directory: &Path) -> Result<(Self, Pending)> {
        let (completion, mut pending) = Completion::for_tick(directory)?;
        let (check, observed) = Self::read_fleet(config, &completion)?;
        pending.advance_local(observed.local);
        if let Some(cutoffs) = observed.peers {
            pending.advance_peers(
                cutoffs,
                check
                    .machines
                    .iter()
                    .filter_map(super::fleet::Peer::activity_read),
            );
        }
        Ok((check, pending))
    }

    fn read_fleet(config: &UserConfig, completion: &Completion) -> Result<(Self, Observed)> {
        let (mut check, local) = Self::read_local(config, completion)?;
        let (machines, peers) = super::fleet::read(config, completion)?;
        check.machines = machines;
        Ok((check, Observed { local, peers }))
    }

    /// This machine's sections only: no paired Console is read.
    pub fn local(config: &UserConfig) -> Result<Self> {
        let directory = super::fleet_directory(&crate::config::home()?);
        Ok(Self::read_local(config, &Completion::read(&directory))?.0)
    }

    fn read_local(config: &UserConfig, completion: &Completion) -> Result<(Self, Progress)> {
        let settings = configured(config)?;
        let now = Local::now().naive_local();
        let activity = LocalRead::at(config, completion.activity_cutoff().as_ref().copied(), now);
        let github = GitHub::new();
        let quota = Section::of(github.steward_quotas());
        let (agent_failed, ignored_issues) = Section::of(agent_failed(&github, settings))
            .retain(|issue| !settings.ignores(&issue_line(issue)));
        let (failure_limit_skips, ignored_skips) =
            Section::of(crate::logs::failure_limit::load(&config.logs_dir))
                .retain(|skip| !settings.ignores(&skip.line()));
        let (machine, ignored_running) = MachineSections::read(config, activity.section);
        let check = Self {
            version: VERSION,
            hostname: crate::host::name().unwrap_or_else(|| "unknown".into()),
            now: now.format(TIME_FORMAT).to_string(),
            since: activity.since,
            quota,
            agent_failed,
            failure_limit_skips,
            machine,
            machines: Vec::new(),
            left_out: ignored_issues + ignored_skips + activity.left_out + ignored_running,
        };
        Ok((check, activity.progress))
    }

    /// Sections or machines that couldn't be read.
    pub fn unread(&self) -> Vec<String> {
        [
            ("GitHub quota", self.quota.is_read()),
            ("agent-failed issues", self.agent_failed.is_read()),
            ("Failure limit skips", self.failure_limit_skips.is_read()),
        ]
        .into_iter()
        .filter(|(_, read)| !read)
        .map(|(name, _)| name)
        .chain(self.machine.unread())
        .map(str::to_owned)
        .chain(self.machines.iter().flat_map(super::fleet::Peer::unread))
        .collect()
    }

    pub fn text(&self) -> String {
        let mut text = String::new();
        let since = self
            .since
            .as_ref()
            .map_or_else(|| "with no readable last tick".to_owned(), Since::text);
        let _ = writeln!(
            text,
            "Fleet check on {} at {}, {since}",
            self.hostname, self.now
        );
        section(&mut text, "GitHub quota", &self.quota, |text, quotas| {
            let _ = writeln!(
                text,
                "REST {}; GraphQL {}",
                quota_text(&quotas.rest),
                quota_text(&quotas.graphql)
            );
        });
        section(
            &mut text,
            "Open agent-failed issues",
            &self.agent_failed,
            |text, issues| lines(text, issues.iter().map(issue_line)),
        );
        section(
            &mut text,
            "Failure limit skips",
            &self.failure_limit_skips,
            |text, skips| lines(text, skips.iter().map(FailureLimitSkip::line)),
        );
        self.machine.write_text(&mut text);
        if self.left_out > 0 {
            let _ = writeln!(
                text,
                "Left out {} line{} matching steward.ignore or routine skips.",
                self.left_out,
                if self.left_out == 1 { "" } else { "s" }
            );
        }
        for peer in &self.machines {
            peer.write_text(&mut text);
        }
        text
    }
}

pub(super) fn inbox(config: &UserConfig) -> (Section<Vec<StewardRow>>, Section<NeedsYou>, usize) {
    let (running, needs_you) = match crate::logs::status::steward_rows(config) {
        Ok(rows) => (
            Section::Read {
                facts: rows.running,
            },
            Section::Read {
                facts: rows.needs_you,
            },
        ),
        Err(error) => {
            let reason = format!("{error:#}");
            (
                Section::Unread {
                    reason: reason.clone(),
                },
                Section::Unread { reason },
            )
        }
    };
    let (running, ignored_running) = running.retain(|row| !config.steward.ignores(&row.line));
    (running, needs_you, ignored_running)
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct MachineSections {
    pub activity: Section<Vec<ActivityLine>>,
    pub needs_you: Section<NeedsYou>,
    running: Section<Vec<StewardRow>>,
    resources: Section<crate::resources::Measurements>,
}

impl MachineSections {
    pub fn read(config: &UserConfig, activity: Section<Vec<ActivityLine>>) -> (Self, usize) {
        let (running, needs_you, ignored_running) = inbox(config);
        let resources =
            Section::of(crate::resources::observe(config.resources).map(|snapshot| snapshot.host));
        (
            Self {
                activity,
                needs_you,
                running,
                resources,
            },
            ignored_running,
        )
    }

    pub fn unread(&self) -> impl Iterator<Item = &'static str> {
        [
            ("Activity log", self.activity.is_read()),
            ("running Commands", self.running.is_read()),
            ("Needs you", self.needs_you.is_read()),
            ("load and disk", self.resources.is_read()),
        ]
        .into_iter()
        .filter(|(_, read)| !read)
        .map(|(section, _)| section)
    }

    pub fn write_text(&self, text: &mut String) {
        section(text, "Activity log", &self.activity, |text, found| {
            lines(text, found.iter().map(ToString::to_string))
        });
        section(text, "Running Commands", &self.running, |text, rows| {
            lines(text, rows.iter().map(|row| row.line.clone()))
        });
        section(text, "Needs you", &self.needs_you, |text, needs_you| {
            if let Some(answer) = needs_you.github_answer.line() {
                let _ = writeln!(text, "{}", crate::cronjobs::report_line(&answer));
            }
            lines(
                text,
                needs_you
                    .rows
                    .iter()
                    .map(|row| format!("{} [{}]", row.line, row.selector)),
            )
        });
        section(text, "Load and disk", &self.resources, |text, host| {
            let _ = writeln!(
                text,
                "Load {:.2} across {} logical CPUs, {} MB disk available",
                host.load_one, host.logical_cpus, host.available_disk_mb
            );
        });
    }
}

impl<T> Section<Vec<T>> {
    /// Keep the facts `keep` accepts, and say how many it left out.
    pub(super) fn retain(self, mut keep: impl FnMut(&T) -> bool) -> (Self, usize) {
        match self {
            Self::Read { mut facts } => {
                let before = facts.len();
                facts.retain(|item| keep(item));
                let left_out = before - facts.len();
                (Self::Read { facts }, left_out)
            }
            unread @ Self::Unread { .. } => (unread, 0),
        }
    }
}

/// `config`'s `[steward]`, or what to configure when it has none.
fn configured(config: &UserConfig) -> Result<&Settings> {
    if config.steward.is_configured() {
        return Ok(&config.steward);
    }
    let (_, path) = crate::config::home_and_path()?;
    let mut message = format!(
        "no steward configuration. Set steward.owners in {} to the GitHub owners \
         whose agent-failed issues the steward reads, and steward.ignore to any regular \
         expressions for lines it should leave out:\n\n[steward]\nowners = [\"your-user\", \"your-org\"]\nignore = []",
        path.display()
    );
    let fleet_conf = super::fleet_conf(&crate::config::home()?);
    if fleet_conf.exists() {
        let _ = write!(
            message,
            "\n\nA legacy fleet config at {} lists them as OWNERS and IGNORE. \
             Run thirdshift setup to copy the lists into an unconfigured [steward].",
            fleet_conf.display()
        );
    }
    bail!(message)
}

pub(super) fn agent_failed(github: &GitHub, settings: &Settings) -> Result<Vec<FailedIssue>> {
    let mut issues = Vec::new();
    for owner in &settings.owners {
        issues.extend(github.open_agent_failed(owner)?);
    }
    issues.sort_by(|a, b| (&a.repository, a.number).cmp(&(&b.repository, b.number)));
    Ok(issues)
}

fn issue_line(issue: &FailedIssue) -> String {
    format!(
        "{}#{} {} [{}]",
        issue.repository,
        issue.number,
        issue.title,
        issue.labels.join(",")
    )
}

fn quota_text(quota: &crate::github::steward::Quota) -> String {
    let left = match quota.limit {
        Some(limit) => format!("{}/{limit}", quota.remaining),
        None => quota.remaining.to_string(),
    };
    format!(
        "{left} left, resets {}",
        quota.reset_at.with_timezone(&Local).format("%H:%M")
    )
}

fn section<T>(
    text: &mut String,
    title: &str,
    section: &Section<T>,
    facts: impl FnOnce(&mut String, &T),
) {
    let _ = writeln!(text, "## {title}");
    match section {
        Section::Read { facts: read } => facts(text, read),
        Section::Unread { reason } => {
            let _ = writeln!(text, "unread: {reason}");
        }
    }
}

/// Each of `lines` on one line of `text`. An issue's author chooses its
/// title, and a line break, carriage return or escape in it would forge
/// another section or rewrite the terminal, so each shows as visible text.
/// `--json` keeps the original text.
fn lines(text: &mut String, lines: impl Iterator<Item = String>) {
    let mut any = false;
    for line in lines {
        any = true;
        let _ = writeln!(text, "{}", crate::cronjobs::report_line(&line));
    }
    if !any {
        let _ = writeln!(text, "none");
    }
}
