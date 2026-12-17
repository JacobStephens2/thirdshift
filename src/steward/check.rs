//! `thirdshift steward --check`: the facts a steward tick reads about this
//! machine's fleet, printed once. It starts no session and changes nothing:
//! it never moves `last-tick`, records no Quota wait and refreshes no
//! kept GitHub answer.
//!
//! Each section is read on its own. One that can't be read is reported as
//! unread, the others still print, and the command exits nonzero.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveDateTime, TimeDelta};
use serde::{Deserialize, Serialize, Serializer};

use crate::config::UserConfig;
use crate::config::steward::Settings;
use crate::github::GitHub;
use crate::github::steward::{FailedIssue, Quotas};
use crate::logs::ActivityLine;
use crate::logs::status::{NeedsYou, StewardRow};

mod routine;

/// The JSON document's version.
const VERSION: u32 = 1;
/// The steward's record of its last completed tick, in its fleet directory.
pub(super) const LAST_TICK: &str = "last-tick";
/// The local time format of `last-tick` and the check's own times.
pub(super) const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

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

/// Where the Activity log section starts.
#[derive(Debug, Serialize)]
pub(crate) struct Since {
    /// Local time, as `YYYY-mm-dd HH:MM:SS`.
    #[serde(serialize_with = "local_time")]
    pub at: NaiveDateTime,
    /// Whether `at` came from a completed tick's checkpoint.
    pub last_tick: bool,
    #[serde(skip)]
    activity_checkpoint: bool,
}

fn local_time<S: Serializer>(time: &NaiveDateTime, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&time.format(TIME_FORMAT))
}

/// Everything the check read.
#[derive(Debug, Serialize)]
pub(crate) struct Check {
    pub version: u32,
    pub hostname: String,
    /// Local time, as `YYYY-mm-dd HH:MM:SS`.
    pub now: String,
    /// `None` when `last-tick` couldn't be read; the Activity log section
    /// says why.
    pub since: Option<Since>,
    pub quota: Section<Quotas>,
    pub agent_failed: Section<Vec<FailedIssue>>,
    #[serde(flatten)]
    pub(super) machine: MachineSections,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub machines: Vec<super::fleet::Peer>,
    /// Lines that matched `steward.ignore` or were routine idle skips.
    pub left_out: usize,
}

impl Check {
    /// Read every section for `config`, whose `steward.owners` must name someone.
    pub fn read(config: &UserConfig) -> Result<Self> {
        let mut check = Self::local(config)?;
        check.machines = super::fleet::read(config)?;
        Ok(check)
    }

    pub fn local(config: &UserConfig) -> Result<Self> {
        let settings = configured(config)?;
        let now = Local::now();
        let github = GitHub::new();
        let since = since(&super::fleet_directory(&crate::config::home()?), now);
        let quota = Section::of(github.steward_quotas());
        let (agent_failed, ignored_issues) = Section::of(agent_failed(&github, settings))
            .retain(|issue| !settings.ignores(&issue_line(issue)));
        let activity = match &since {
            Ok(since) => Section::of(crate::logs::activity_lines_since(
                &config.logs_dir,
                since.at,
            )),
            Err(error) => Section::Unread {
                reason: format!("{error:#}"),
            },
        };
        let (activity, left_out_activity) = activity.retain(|line| keeps_activity(settings, line));
        let (machine, ignored_running) = MachineSections::read(config, activity);
        Ok(Self {
            version: VERSION,
            hostname: crate::host::name().unwrap_or_else(|| "unknown".into()),
            now: now.format(TIME_FORMAT).to_string(),
            since: since.ok(),
            quota,
            agent_failed,
            machine,
            machines: Vec::new(),
            left_out: ignored_issues + left_out_activity + ignored_running,
        })
    }

    /// Advance the local Activity checkpoint only if its read succeeded.
    pub(super) fn activity_after(&self, started: DateTime<Local>) -> NaiveDateTime {
        if self.machine.activity.is_read() {
            return (started - TimeDelta::seconds(1)).naive_local();
        }
        self.since.as_ref().map_or_else(
            || (started - TimeDelta::hours(1)).naive_local(),
            |since| since.at,
        )
    }

    /// Sections or machines that couldn't be read.
    pub fn unread(&self) -> Vec<String> {
        [
            ("GitHub quota", self.quota.is_read()),
            ("agent-failed issues", self.agent_failed.is_read()),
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
        let since = match &self.since {
            Some(Since {
                at,
                activity_checkpoint: true,
                ..
            }) => {
                format!(
                    "since the Activity checkpoint at {}",
                    at.format(TIME_FORMAT)
                )
            }
            Some(Since {
                at,
                last_tick: true,
                ..
            }) => format!("since the last tick at {}", at.format(TIME_FORMAT)),
            Some(Since {
                at,
                last_tick: false,
                ..
            }) => format!(
                "since {}, an hour ago: no tick has completed",
                at.format(TIME_FORMAT)
            ),
            None => "with no readable last tick".to_owned(),
        };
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

pub(super) fn keeps_activity(settings: &Settings, line: &ActivityLine) -> bool {
    !routine::is_routine(&line.text) && !settings.ignores(&line.to_string())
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
    fn retain(self, mut keep: impl FnMut(&T) -> bool) -> (Self, usize) {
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

/// The last completed tick, or an hour before `now` when none has completed.
fn since(fleet: &Path, now: DateTime<Local>) -> Result<Since> {
    if let Some(at) = super::memory::Completion::read(fleet).and_then(|tick| tick.activity_after) {
        return Ok(Since {
            at,
            last_tick: true,
            activity_checkpoint: true,
        });
    }
    let path = fleet.join(LAST_TICK);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let at =
                NaiveDateTime::parse_from_str(text.trim(), TIME_FORMAT).with_context(|| {
                    format!(
                        "{} does not hold a YYYY-mm-dd HH:MM:SS time",
                        path.display()
                    )
                })?;
            Ok(Since {
                at,
                last_tick: true,
                activity_checkpoint: false,
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Since {
            at: (now - TimeDelta::hours(1)).naive_local(),
            last_tick: false,
            activity_checkpoint: false,
        }),
        Err(error) => Err(error).with_context(|| format!("can't read {}", path.display())),
    }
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
