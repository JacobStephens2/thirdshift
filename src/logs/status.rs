//! Format machine-wide Command observations.

pub(crate) mod fleet;
pub(crate) mod generated;
mod inbox;
pub mod inspect;
mod ready;
pub(crate) mod rows;
mod target;
mod text;
pub(crate) mod time;
mod watching;
pub(crate) use inbox::{Archive, ArchivePage};
pub(crate) use inbox::{
    DisplayRow, DisplaySection, Inbox, Row, issue_url, subject, subject_link_matches,
};
pub(crate) use target::GitHubTarget;
pub(crate) use watching::{Process, watching};

use anyhow::Result;
use chrono::Local;
use serde::{Deserialize, Serialize};

use super::command_record::CommandRecord;
use super::pass_starts::PassStart;
use super::reading::{Command, Group, IdlePass, NeedsYouKind, Snapshot};
use crate::config::UserConfig;
use crate::issue::IssueUrl;

/// A selection of Inbox groups. An empty selection shows the full status.
#[derive(Default)]
pub(crate) struct GroupFilter(Vec<Group>);

impl GroupFilter {
    const NAMES: [(Group, &'static str); 6] = [
        (Group::NeedsYou, "needs-you"),
        (Group::ReadyForReview, "ready-for-review"),
        (Group::Landing, "landing"),
        (Group::Working, "working"),
        (Group::Done, "done"),
        (Group::Resolved, "resolved"),
    ];

    pub fn names() -> impl Iterator<Item = &'static str> {
        Self::NAMES.into_iter().map(|(_, name)| name)
    }

    pub fn add(&mut self, name: &str) -> Result<()> {
        let Some((group, _)) = Self::NAMES.into_iter().find(|&(_, slug)| slug == name) else {
            anyhow::bail!(
                "unknown Inbox group {name:?}; choose from {}",
                Self::names().collect::<Vec<_>>().join(", ")
            );
        };
        self.0.push(group);
        Ok(())
    }

    fn includes(&self, group: Group) -> bool {
        self.0.is_empty() || self.0.contains(&group)
    }

    fn retain_wire_rows(&self, document: &mut rows::WireDocument) {
        if !self.0.is_empty() {
            document.commands.retain(|row| {
                Group::deserialize(&row["group"]).is_ok_and(|group| self.includes(group))
            });
        }
    }
}

#[derive(Serialize)]
struct Status<'a> {
    version: u32,
    hostname: String,
    active_runs: usize,
    commands: Vec<serde_json::Value>,
    idle_passes: &'a [IdlePass],
    pass_starts: &'a [PassStart],
    github_quota_wait: Option<String>,
    /// Every route a Command with no Harness flags would take on this
    /// machine is unavailable by Plan usage, so scheduled Passes skip.
    plan_usage_banner: Option<String>,
    /// How old the Inbox's kept GitHub answer is, in seconds. `None` where
    /// no answer is kept: with no ready pull requests to read, or before
    /// the first read.
    github_answer_age_seconds: Option<u64>,
    github_last_answered_at: Option<String>,
    github_failure: Option<&'a str>,
}

/// One captured read, rendered by the CLI, Console page or Console API.
pub(crate) struct Read {
    snapshot: Snapshot,
    kept: super::github::Kept,
    now: chrono::DateTime<Local>,
    /// Needs you rows no Command backs: reservations, a steward's open
    /// questions and a steward that has missed its ticks.
    generated: Vec<generated::Row>,
}

impl Read {
    /// A read that records when it first saw new steward entries in the
    /// crontab, so they get three ticks of their own.
    pub fn capture(config: &UserConfig, refresh: bool) -> Result<Self> {
        Self::capture_with(config, refresh, true)
    }

    /// A read that writes nothing at all, refreshing nothing and recording
    /// no steward entries: what the Fleet check needs.
    fn capture_unchanged(config: &UserConfig) -> Result<Self> {
        Self::capture_with(config, false, false)
    }

    fn capture_with(config: &UserConfig, refresh: bool, remember: bool) -> Result<Self> {
        if refresh {
            crate::reservation::inbox::refresh(config);
        }
        let now = Local::now();
        let snapshot = Snapshot::for_user(config, now)?;
        let kept = if refresh {
            super::github::refresh(&snapshot, config, super::github::FRESH_FOR)?
        } else {
            super::github::load_for_snapshot(&config.logs_dir, &snapshot)
        };
        let mut generated = crate::reservation::inbox::rows(config);
        generated.extend(crate::steward::questions::rows(config));
        generated.extend(
            crate::steward::missed::read(config, live_steward_tick(&snapshot), remember).row,
        );
        Ok(Self {
            snapshot,
            kept,
            now,
            generated,
        })
    }

    fn status(&self, config: &UserConfig, all: bool) -> Result<Status<'_>> {
        let mut commands = self
            .snapshot
            .evaluate_inbox(config.inbox_days, &self.kept)
            .into_rows(all)
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()?;
        commands.extend(self.generated.iter().map(generated::Row::to_value));
        Ok(Status {
            version: rows::VERSION,
            hostname: crate::host::name().unwrap_or_else(|| "unknown".into()),
            active_runs: self.snapshot.active_runs(),
            commands,
            idle_passes: &self.snapshot.idle_passes,
            pass_starts: &self.snapshot.pass_starts,
            github_quota_wait: self.kept.quota_wait(),
            plan_usage_banner: crate::plan_usage::banner(config),
            github_answer_age_seconds: self.kept.age.map(|age| age.as_secs()),
            github_last_answered_at: self.kept.last_answered_at(),
            github_failure: self.kept.failure.as_deref(),
        })
    }

    pub fn json(&self, config: &UserConfig, all: bool) -> Result<serde_json::Value> {
        self.json_with_groups(config, all, &GroupFilter::default())
    }

    pub fn json_with_groups(
        &self,
        config: &UserConfig,
        all: bool,
        groups: &GroupFilter,
    ) -> Result<serde_json::Value> {
        let mut document = self.local_document(config, all)?;
        groups.retain_wire_rows(&mut document);
        Ok(serde_json::to_value(document)?)
    }

    /// This read's `status --json` document for this machine alone.
    fn local_document(&self, config: &UserConfig, all: bool) -> Result<rows::WireDocument> {
        fleet::local(
            serde_json::to_value(self.status(config, all)?)?,
            self.now.into(),
        )
    }

    pub fn inbox(&self, config: &UserConfig) -> Result<Inbox> {
        let mut inbox = inbox::from_read(config, &self.snapshot, &self.kept, self.now)?;
        inbox.add_generated(&self.generated, self.now);
        Ok(inbox)
    }

    pub fn archive(
        &self,
        config: &UserConfig,
        page: ArchivePage,
        outcome: &str,
        repository: &str,
        commands: Option<&[String]>,
    ) -> Result<Archive> {
        inbox::archive_from_read(
            config,
            page,
            &inbox::Chosen {
                outcome,
                repository,
                commands,
            },
            &self.snapshot,
            self.now,
        )
    }

    pub fn times(&self, hours: f64, by_repository: bool) -> Result<time::Views> {
        time::from_read(self, hours, by_repository)
    }
}

/// When the oldest live steward tick of this account started.
fn live_steward_tick(snapshot: &Snapshot) -> Option<chrono::DateTime<Local>> {
    snapshot
        .entries()
        .iter()
        .filter_map(|entry| {
            let super::reading::Entry::Record(command) = entry else {
                return None;
            };
            (command.account.is_none()
                && command.state == "live"
                && command.record.kind == "Steward tick")
                .then(|| chrono::DateTime::parse_from_rfc3339(&command.record.started_at).ok())?
        })
        .min()
        .map(|started| started.with_timezone(&Local))
}

/// One Inbox row as `thirdshift steward --check` lists it.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub(crate) struct StewardRow {
    /// What `show`, `stop` and `dismiss` take for this row.
    pub selector: String,
    /// The row's first `status` line.
    pub line: String,
    /// What a steward action reads about the row's Command; not in the
    /// check's output.
    #[serde(skip)]
    pub facts: RowFacts,
    /// Whether Needs you is reporting a failed or dead Command.
    #[serde(skip)]
    pub failed: bool,
}

/// A steward row's Command, as its record has it.
#[derive(Debug, Clone, Default)]
pub(crate) struct RowFacts {
    /// Whether a Command record of this OS account backs the row.
    pub own_record: bool,
    /// `owner/repo`, or none for a Command that belongs to the machine.
    pub repository: Option<String>,
    /// The Issue URL it worked on, if it had one.
    pub issue: Option<String>,
    pub harness: Option<String>,
    /// The command that continues or retries it, as its Recovery gives it.
    pub recovery: Option<String>,
}

impl RowFacts {
    fn of(facts: &rows::Cli) -> Self {
        match facts {
            rows::Cli::Record(record) => {
                let facts = &record.facts;
                Self {
                    own_record: record.view.account.is_none(),
                    repository: facts.repository.clone(),
                    issue: facts.issue.as_ref().map(|issue| issue.url.clone()),
                    harness: Some(facts.harness.clone()),
                    recovery: facts.resume_command.clone(),
                }
            }
            rows::Cli::History(summary) => Self {
                own_record: false,
                repository: summary.repository.clone(),
                issue: summary.issue.as_ref().map(|issue| issue.url.clone()),
                harness: None,
                recovery: None,
            },
            // None is backed by a Command record a steward could act on.
            rows::Cli::Reservation(_) | rows::Cli::MissedTicks(_) | rows::Cli::Question(_) => {
                Self::default()
            }
        }
    }
}

/// The Inbox's kept GitHub answer that Needs you rows were grouped from,
/// as `status --json` reports it.
#[derive(Debug, Serialize, serde::Deserialize)]
pub(crate) struct KeptAnswer {
    /// How old the answer is, in seconds. `None` where no answer is kept.
    pub age_seconds: Option<u64>,
    pub last_answered_at: Option<String>,
    /// Why the last GitHub read failed, when it did.
    pub failure: Option<String>,
    /// Whether rows that rely on it show stale GitHub facts.
    pub stale: bool,
}

impl KeptAnswer {
    /// How old the answer is and whether it can be trusted, when there is
    /// anything to say.
    pub fn line(&self) -> Option<String> {
        let kept = match self.age_seconds {
            Some(age) => format!(
                "From the GitHub answer kept {} ago{}",
                self::age(age as i64),
                if self.stale { ", which is stale" } else { "" }
            ),
            None if self.failure.is_some() => "No GitHub answer kept".to_owned(),
            None => return None,
        };
        Some(match &self.failure {
            Some(failure) => format!("{kept}. The last GitHub read failed: {failure}"),
            None => format!("{kept}."),
        })
    }
}

/// This machine's Needs you rows, with the answer they came from.
#[derive(Debug, Serialize, serde::Deserialize)]
pub(crate) struct NeedsYou {
    pub github_answer: KeptAnswer,
    pub rows: Vec<StewardRow>,
}

/// This machine's Needs you rows and running Commands.
pub(crate) struct StewardRows {
    pub needs_you: NeedsYou,
    pub running: Vec<StewardRow>,
}

/// This machine's rows, with the GitHub answer the Inbox last kept: unlike
/// `status`, the check makes no GitHub call here and writes nothing.
pub(crate) fn steward_rows(config: &UserConfig) -> Result<StewardRows> {
    let read = Read::capture_unchanged(config)?;
    let document = read.local_document(config, false)?.check_cli()?;
    let age_seconds = read.kept.age.map(|age| age.as_secs());
    let mut rows = StewardRows {
        needs_you: NeedsYou {
            github_answer: KeptAnswer {
                age_seconds,
                last_answered_at: read.kept.last_answered_at(),
                failure: read.kept.failure.clone(),
                stale: stale_github_answer(age_seconds, read.kept.failure.is_some()),
            },
            rows: Vec::new(),
        },
        running: Vec::new(),
    };
    for row in &document.commands {
        // Each row is listed by what `show`, `stop` and `dismiss` take. The
        // steward's own missed ticks are no Command, and the tick that reads
        // this is the one that would end them.
        if matches!(row.command().facts, rows::Cli::MissedTicks(_)) {
            continue;
        }
        let listed = || StewardRow {
            selector: row.command().selector().to_owned(),
            line: row.line(),
            facts: RowFacts::of(row.command().facts),
            failed: matches!(
                row.metadata.needs_you_kind,
                Some(NeedsYouKind::Failed | NeedsYouKind::Died)
            ),
        };
        if row.metadata.group == Group::NeedsYou {
            rows.needs_you.rows.push(listed());
        }
        if row.command().facts.state() == "live" {
            rows.running.push(listed());
        }
    }
    Ok(rows)
}

fn command_line(
    facts: &CommandRecord,
    stage: &str,
    account: Option<&str>,
    state_word: &str,
    indent: &str,
    machine: Option<&str>,
) -> String {
    let mut subject = if let Some(name) = facts.process_label() {
        match &facts.issue {
            Some(issue) => format!(
                "{name} {} {}",
                facts.issue_reference(issue.number),
                issue.title.as_deref().unwrap_or("(title unavailable)")
            ),
            None => format!("{name} on {}", facts.place()),
        }
    } else {
        match &facts.issue {
            Some(issue) => format!(
                "{} {}",
                facts.issue_reference(issue.number),
                issue.title.as_deref().unwrap_or("(title unavailable)")
            ),
            None => format!("{} on {}", facts.name, facts.place()),
        }
    };
    if let Some(pull_request) = &facts.pull_request {
        subject.push_str(&format!(" · {pull_request}"));
    }
    if let Some(release) = inbox::command_release_link(
        &facts.kind,
        facts.release_url.as_deref(),
        facts.repository.as_deref(),
    ) {
        subject.push_str(&format!(" · {}", release.url));
    }
    if let Some(account) = account {
        subject.push_str(&format!(" · [{account}]"));
    }
    let tag = machine
        .map(|machine| format!("[{machine}] "))
        .unwrap_or_default();
    format!(
        "{indent}{tag}{} {subject} · {} · {} · {} · {} · {stage}",
        super::display_name(&facts.kind),
        state_word,
        facts.harness,
        facts.model.as_deref().unwrap_or("default Model"),
        facts.effort.as_deref().unwrap_or("default Effort")
    )
}

pub(super) fn print_pause(facts: &super::command_record::CommandRecord, indent: &str) {
    if facts.outcome.as_deref() == Some("paused") {
        if let Some(cause) = &facts.cause {
            println!("{indent}  {cause}");
        }
        if let Some(command) = &facts.resume_command {
            println!("{indent}  Resume: {command}");
        }
    }
}

pub(super) fn print_history(command: &super::reading::HistoricalCommand) {
    if let Some(account) = &command.account {
        print!("[{account}] ");
    }
    let issue = command
        .issue
        .as_ref()
        .map(|issue| format!("#{}", issue.number))
        .unwrap_or_default();
    println!(
        "{}{issue} {} · {} → {} · {}",
        command.repository,
        super::display_name(&command.kind),
        command.started_at,
        command.ended_at.as_deref().unwrap_or("unknown end"),
        command.outcome.as_deref().unwrap_or("unknown outcome")
    );
}

pub fn show(
    json: bool,
    all: bool,
    machine: Option<&str>,
    local_only: bool,
    groups: &GroupFilter,
) -> Result<()> {
    let config = UserConfig::load()?;
    let waiting = config.effective_waiting_line_interval();
    if waiting != config.waiting_line_interval {
        eprintln!(
            "thirdshift: warning: logs.waiting_line_minutes must be less than inbox.silent_minutes; using half the silent time ({} sec) for waiting lines",
            waiting.as_secs()
        );
    }
    if let Some(warning) = config.silence_limit_warning() {
        eprintln!("thirdshift: warning: {warning}");
    }
    let read = Read::capture(&config, true)?;
    for account in &read.snapshot.unavailable_accounts {
        eprintln!("thirdshift: account {account}: logs unavailable or unreadable");
    }
    let status = read.status(&config, all)?;
    let mut local = fleet::local(serde_json::to_value(&status)?, read.now.into())?;
    let include_local = machine.is_none_or(|machine| machine == status.hostname);
    let merge = !local_only && (!include_local || !config.console.fleet.is_empty());
    if json && !merge {
        groups.retain_wire_rows(&mut local);
        println!("{}", serde_json::to_string_pretty(&local)?);
        return Ok(());
    }
    let mut document = if merge {
        fleet::fetch_and_merge(&config, local, machine, all)?
    } else {
        local.check_cli()?
    };
    let tags = document.machines.len() > 1 || !include_local;
    if json {
        document
            .commands
            .retain(|row| groups.includes(row.metadata.group));
        println!("{}", serde_json::to_string_pretty(&document)?);
    } else {
        println!("{}", status.hostname);
        println!("{}", active_runs_text(document.active_runs));
        if tags {
            for machine in &document.machines {
                let reachability = serde_json::to_value(&machine.reachability)?;
                println!(
                    "{}: {} · {}{}",
                    machine.name,
                    active_runs_text(machine.active_runs),
                    reachability.as_str().unwrap(),
                    machine
                        .error
                        .as_ref()
                        .map(|error| format!(" · {error}"))
                        .unwrap_or_default()
                );
            }
        }
        if include_local && let Some(warning) = read.kept.warning() {
            println!("Warning: {warning}");
        }
        let rows = &document.commands;
        for group in Group::ORDER
            .into_iter()
            .filter(|&group| groups.includes(group))
        {
            let items: Vec<_> = rows
                .iter()
                .filter(|row| row.metadata.group == group)
                .collect();
            let references: Vec<_> = rows
                .iter()
                .filter(|row| group == Group::Landing && row.lands_from_needs_you())
                .collect();
            if items.is_empty() && references.is_empty() {
                continue;
            }
            println!("{}:", group.title());
            if group == Group::ReadyForReview {
                text::print_ready(items, tags);
            } else {
                for item in items {
                    item.print(tags);
                }
            }
            for item in references {
                item.print_reference(tags);
            }
        }
        if include_local && groups.0.is_empty() {
            for pass in status.idle_passes {
                println!("{}", pass.line());
            }
            for pass in status.pass_starts {
                println!("{}", pass.line());
            }
        }
        if include_local && let Some(wait) = status.github_quota_wait {
            println!("{wait}");
        }
        if include_local && let Some(banner) = status.plan_usage_banner {
            println!("{banner}");
        }
    }
    Ok(())
}

fn stale_github_answer(age_seconds: Option<u64>, failed: bool) -> bool {
    age_seconds.map_or(failed, |age| age >= super::github::FRESH_FOR.as_secs())
}

/// Leave out the rows of Commands that belong to the machine: a Fleet
/// machine on an older version reads every row's repository as text and
/// would refuse the whole Inbox. Only the outer rows can be such Commands.
pub(crate) fn omit_machine_commands(document: &mut serde_json::Value) {
    if let Some(commands) = document["commands"].as_array_mut() {
        commands.retain(|command| {
            command
                .get("repository")
                .is_none_or(|repository| !repository.is_null())
        });
    }
}

/// The Inbox's total of outer Command trees with live work, in every group.
pub(crate) fn active_runs_text(count: usize) -> String {
    format!("{count} active run{}", if count == 1 { "" } else { "s" })
}

pub(super) fn stage_text(command: &Command) -> String {
    stage_details(
        command.record.outcome.as_deref(),
        command.state,
        command.stage.as_ref(),
        command.health.as_ref(),
        &command.record.waiting_for,
    )
}

fn stage_details(
    outcome: Option<&str>,
    state: &str,
    stage: Option<&super::reading::CurrentStage>,
    health: Option<&super::reading::Health>,
    waiting_for: &[String],
) -> String {
    if let Some(outcome) = outcome {
        return outcome.to_owned();
    }
    let mut text = stage.map_or_else(
        || {
            if state == "died" {
                "died before first stage".into()
            } else {
                "starting".into()
            }
        },
        |stage| {
            if state == "died" {
                format!("died at {}", super::display_name(&stage.name))
            } else {
                format!(
                    "{} · {}",
                    super::display_name(&stage.name),
                    stage_time(Some(stage.age_seconds as f64), stage.suspended_seconds)
                )
            }
        },
    );
    if state == "live" && !waiting_for.is_empty() {
        text.push_str(&format!(" · {}", waiting_for.join(", ")));
    }
    if let Some(health) = health.and_then(super::reading::Health::text) {
        text.push_str(&format!(" · {health}"));
    }
    text
}

pub(super) fn print_tickets(facts: &CommandRecord, indent: &str) {
    for ticket in &facts.tickets {
        println!(
            "{indent}{}",
            ticket_text(ticket, facts.repository.as_deref())
        );
    }
}

fn ticket_text(ticket: &super::command_record::TicketRecord, repository: Option<&str>) -> String {
    use super::command_record::TicketState;
    let state = match ticket.state {
        TicketState::Running => "running".into(),
        TicketState::Merged => "merged".into(),
        TicketState::Failed => "failed".into(),
        TicketState::NotStarted => "not started".into(),
        TicketState::Waiting => format!(
            "waiting on {}",
            ticket
                .blockers
                .iter()
                .map(|issue| {
                    if IssueUrl::parse(&issue.url).is_ok_and(|blocker| {
                        repository.is_some_and(|repository| {
                            blocker.repo_slug().eq_ignore_ascii_case(repository)
                        })
                    }) {
                        format!("#{}", issue.number)
                    } else {
                        issue.url.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    format!("Ticket #{} · {state}", ticket.issue.number)
}

pub(super) fn stage_time(seconds: Option<f64>, suspended_seconds: u64) -> String {
    let mut time = seconds
        .map(|seconds| age(seconds as i64))
        .unwrap_or_else(|| "time unknown".into());
    if suspended_seconds > 0 {
        time.push_str(&format!(" · {} suspended", age(suspended_seconds as i64)));
    }
    time
}

pub(super) fn age(seconds: i64) -> String {
    if seconds < 60 {
        format!("{seconds} sec")
    } else if seconds < 3600 {
        format!("{} min", seconds / 60)
    } else {
        format!("{} hr {} min", seconds / 3600, seconds % 3600 / 60)
    }
}
