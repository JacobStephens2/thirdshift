//! `thirdshift steward`: one steward tick. thirdshift gathers the fleet
//! check's facts, starts one read-only session with the steward skill,
//! checks what it returns, carries out the actions on the allowed list that
//! pass its own checks, records the rest as proposals, and writes the
//! fleet's memory itself. Its questions become Needs you rows, and its Run
//! notification is emailed when a question, proposal or action failure is new.
//!
//! The session runs in the read-only whole-machine sandbox a Triage run uses
//! (ADR 0038): it reads issue text and logs other people can influence, so
//! it holds no GitHub credentials, no ssh and no writable path outside its
//! workspace and scratch. Where that sandbox can't start, the tick refuses.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};

use super::act::{Steward, Summary, TickResult};
use super::memory::Memory;
use super::output::Output;
use super::questions::{Comparison, Counts};
use crate::config::UserConfig;
use crate::git::Git;
use crate::harness::{Choice, ChosenBy};
use crate::notification::NotificationAsk;
use crate::sandbox::triage::Availability;
use crate::session::{self, Kind, Purpose};
use crate::{logs, plan_usage, progress, prompt};

/// The file in the workspace holding the fleet check's facts.
pub(crate) const CHECK: &str = "check.json";
/// The file in the workspace holding this account's crontab entries.
pub(crate) const CRONJOBS: &str = "cronjobs.json";

/// A completed tick shares only counts and a local pointer (ADR 0038).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Ended {
    summary: Summary,
    notification: Comparison,
    open_md: PathBuf,
}

impl Ended {
    pub fn summary(&self) -> String {
        format!(
            "Steward tick complete: {} done, {} skipped, {} failed, {}, {}",
            self.summary.done,
            self.summary.skipped,
            self.summary.failed,
            plural(self.summary.proposed, "proposal"),
            plural(self.summary.questions, "question")
        )
    }

    /// Whether the tick has something for the Day shift to hear about by
    /// email: a question, proposal or action failure the last tick didn't leave.
    pub fn tells_the_day_shift(&self) -> bool {
        self.notification.new != Counts::default()
    }

    /// The Run notification's subject: what is new.
    pub fn subject(&self, host: &str) -> String {
        let new = tally("new ", &self.notification.new);
        format!(
            "[thirdshift] Steward tick on {}: {new}",
            crate::notification::notification_field(host),
        )
    }

    /// What the Run notification adds: how many questions, proposals and
    /// action failures are new and how many an earlier tick already told,
    /// and where the Day shift finds them. The email passes through a third
    /// party, so it carries no text the session wrote, not even a question's
    /// id: each question waits in Needs you, and each proposal and action
    /// failure is in the Command log.
    pub fn notification(&self) -> String {
        let mut text = String::new();
        let fresh = tally("", &self.notification.new);
        if !fresh.is_empty() {
            text += &format!("New:          {fresh}\n");
        }
        let again = tally("", &self.notification.seen);
        if !again.is_empty() {
            text += &format!("Seen before:  {again}\n");
        }
        if self.summary.questions > 0 {
            text += &format!(
                "Needs you:    {} open in Needs you (thirdshift status, or the Console); \
                 answer each under its heading in {}, or dismiss its row\n",
                plural(self.summary.questions, "question"),
                self.open_md.display()
            );
        }
        if self.notification.new.has_details() || self.notification.seen.has_details() {
            text += "Details:      each proposal's command and reason, and each action failure, \
                     are in the Command log\n";
        }
        if !text.is_empty() {
            text.insert(0, '\n');
            text.push('\n');
        }
        text
    }
}

impl Counts {
    /// Proposal commands and action failures have details in the Command log.
    fn has_details(&self) -> bool {
        self.proposals > 0 || self.failures > 0
    }
}

/// Leave out empty categories: "2 new questions, 1 new proposal".
fn tally(prefix: &str, counts: &Counts) -> String {
    [
        (counts.questions, "question"),
        (counts.proposals, "proposal"),
        (counts.failures, "action failure"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, word)| plural(n, &format!("{prefix}{word}")))
    .collect::<Vec<_>>()
    .join(", ")
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// Whether a tick's Run notification may be emailed: when the User config
/// asks every Command for one, or names an address, and Resend can be
/// reached. Which endings are emailed is the notification's own call. An
/// email that can't be sent never stops a tick: its questions still wait in
/// Needs you, so it is saved, with a warning.
pub(crate) fn notification_ask(settings: &crate::config::EmailSettings) -> NotificationAsk {
    if !settings.every_command_emailed() && settings.to.is_none() {
        return NotificationAsk::Skip;
    }
    match crate::email::Resend::new(None, settings) {
        Ok(_) => NotificationAsk::Send(None),
        Err(error) => {
            progress::step(format_args!(
                "warning: this steward tick emails nothing; its questions wait in Needs you: {}",
                format!("{error:#}")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
            NotificationAsk::Skip
        }
    }
}

/// One tick on `harness`, writing to `memory`. `config`'s `[steward]` must
/// name the owners whose fleet it tends.
pub(crate) fn run(config: &UserConfig, memory: &Memory, harness: &Choice) -> Result<Ended> {
    logs::started(logs::Work::StewardTick, harness);
    let started = Local::now();
    let bwrap = match crate::sandbox::triage::availability()? {
        Availability::Available(bwrap) => bwrap,
        Availability::Unavailable(reason) => bail!(
            "Steward tick refused: its read-only sandbox can't start here ({reason}). \
             A tick reads text other people can write, so it never runs unconfined."
        ),
    };
    let (facts, pending) = super::check::Check::for_tick(config, memory.directory())?;
    let unread = facts.unread();
    if !unread.is_empty() {
        progress::step(format_args!(
            "Fleet check incomplete: {} unread",
            unread.join(", ")
        ));
    }
    let check = serde_json::to_string_pretty(&facts)?;
    let first_tick = !memory.has_fleet()?;
    let cronjobs = crate::cronjobs::show(true).unwrap_or_else(|error| {
        serde_json::json!({"state": "unread", "reason": format!("{error:#}")}).to_string()
    });
    let inputs = Inputs {
        check: &check,
        cronjobs: &cronjobs,
        memory,
        started,
    };
    let (home, user_config) = crate::config::home_and_path()?;
    let mut finished = None;
    on_routes(config, harness, |choice, route| {
        // A route's session may leave links anywhere in its workspace, and
        // thirdshift prepares a session's workspace outside the sandbox: so
        // each route starts from a workspace no session has had.
        let workspace = inputs.workspace()?;
        let path = workspace.path().canonicalize()?;
        let skill = crate::skills::find(&path, "thirdshift-steward")?;
        let prompt = prompt::steward_tick(
            &skill.path,
            &super::fleet_directory(&home),
            &config.logs_dir,
            &user_config,
            first_tick,
        );
        let sandbox = Sandbox {
            workspace: &path,
            bwrap: &bwrap,
            read_token_files: &config.triage_read_token_files,
        };
        session(choice, route, &sandbox, &prompt)?;
        finished = Some((workspace, path));
        Ok(())
    })?;
    let (_workspace, workspace) = finished.context("the steward session ran on no route")?;
    let output = Output::read(&workspace, first_tick)?;
    // Read before any file changes or action: a tick that can't read what
    // the last one left fails with the fleet's memory as it was.
    let left = super::questions::Left::read(&config.logs_dir)?;
    let mut steward = Steward::new(config, &facts, memory.directory().to_owned());
    let mut tick = steward.carry_out(output, &left);
    super::questions::add_missing(&mut tick.output.open, &tick.output.questions);
    report(&tick);
    let backup = memory.write(&tick.output, &tick.lines, started)?;
    if let Some(backup) = backup {
        progress::step(format_args!(
            "{} backed up to {}",
            super::memory::FLEET,
            backup.display()
        ));
    }
    let notification = left.replace(tick.history(), started)?;
    // The tick's completion is its last write.
    pending.publish(started)?;
    Ok(Ended {
        summary: tick.summary,
        notification,
        open_md: super::open_threads(&home),
    })
}

/// What every route's workspace starts with: the fleet check's facts, this
/// account's crontab entries, and the fleet's memory as the tick started.
struct Inputs<'a> {
    check: &'a str,
    cronjobs: &'a str,
    memory: &'a Memory,
    started: DateTime<Local>,
}

impl Inputs<'_> {
    /// A new workspace holding the inputs, in a Git repository of its own.
    fn workspace(&self) -> Result<tempfile::TempDir> {
        let workspace = tempfile::Builder::new()
            .prefix("steward-")
            .tempdir_in(crate::scratch::temp_dir().unwrap_or_else(std::env::temp_dir))
            .context("could not create the steward session's workspace")?;
        let path = workspace.path();
        Git::new(path)
            .run(&["init", "--quiet"])
            .context("could not prepare the steward session's workspace")?;
        fs::write(path.join(CHECK), self.check)?;
        fs::write(path.join(CRONJOBS), self.cronjobs)?;
        self.memory.copy_into(path, self.started)?;
        Ok(workspace)
    }
}

/// What every route's sandbox is made from: the tick's workspace, the
/// Bubblewrap that confines it, and the GitHub read tokens the User config
/// names for Triage, which the sandbox masks like any other credential.
struct Sandbox<'a> {
    workspace: &'a Path,
    bwrap: &'a Path,
    read_token_files: &'a crate::config::triage::ReadTokenFiles,
}

/// Context on the error of a route whose Harness can't run here, so the
/// tick moves to the next route.
#[derive(Debug)]
struct HarnessCannotRun;

impl std::fmt::Display for HarnessCannotRun {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("its Harness can't run here")
    }
}

/// The tick's session on `choice`, in a sandbox of its own: a sandbox binds
/// one Harness's files, so a later route gets a new one.
fn session(choice: &Choice, route: usize, sandbox: &Sandbox, prompt: &str) -> Result<()> {
    let mut choice = choice.clone();
    choice
        .check_without_probe()
        .map_err(|error| error.context(HarnessCannotRun))?;
    let launch = crate::sandbox::triage::prepare(
        &Git::new(sandbox.workspace),
        sandbox.workspace,
        choice.harness,
        sandbox.bwrap,
        true,
        sandbox.read_token_files,
    )?;
    let logs = session::Logs::of_steward_tick(route);
    let (result, _) = session::Sessions::within_sandboxed(
        &logs,
        sandbox.workspace,
        &choice,
        &launch,
        |sessions| {
            // Triage's launch policy with no token: the session gets no
            // GitHub credentials at all, which is what a tick needs.
            sessions.run_to_final_message(Purpose::Triage(None), Kind::Steward, prompt)
        },
    );
    result.map(drop)
}

/// Run `attempt` on the first of the User config's routes that could take
/// it now, and, when it stops on a Plan usage limit or a Harness error, or
/// its Harness can't run, on the next route not yet tried. A Harness the
/// command named is pinned.
fn on_routes(
    config: &UserConfig,
    harness: &Choice,
    mut attempt: impl FnMut(&Choice, usize) -> Result<()>,
) -> Result<()> {
    let router = plan_usage::Router::of(config, harness, None, None);
    let candidates = router.candidates(false);
    if harness.chosen_by != ChosenBy::Routes {
        return attempt(&plan_usage::settled_route(harness), 0);
    }
    let check_plan = || -> Result<()> {
        if let Some(exhaustion) = router.exhaustion(false, harness) {
            return Err(crate::session::limits::PlanUsagePaused::recorded(
                exhaustion.limit(),
                Some(exhaustion.routes()),
            ));
        }
        Ok(())
    };
    if candidates.len() < 2 {
        check_plan()?;
        return attempt(&plan_usage::settled_route(harness), 0);
    }
    let mut tried: Vec<usize> = Vec::new();
    loop {
        let index = match router.pick(false, &tried) {
            Some(picked) => picked.index,
            None if tried.is_empty() => {
                check_plan()?;
                0
            }
            None => bail!("Steward tick: no other route is available"),
        };
        let choice = &candidates[index].choice;
        let error = match attempt(choice, tried.len()) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if !routable(&error) {
            return Err(error);
        }
        tried.push(index);
        if tried.len() >= candidates.len() {
            return Err(error.context("Steward tick: no other route is available"));
        }
        progress::step(format_args!(
            "steward: {} stopped ({}); trying the next route",
            choice,
            format!("{error:#}")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
}

/// Whether a session's failure moves the tick to another route: a Plan
/// usage limit or a Harness error (including the Silence limit), never a
/// cybersecurity safeguard refusal, or a Harness that can't run here.
fn routable(error: &anyhow::Error) -> bool {
    use crate::harness::interpretation::{SafeguardRefusal, SessionFailure};
    if error.is::<SafeguardRefusal>() {
        return false;
    }
    match error.downcast_ref::<SessionFailure>() {
        Some(failure) => {
            !failure.safeguard_refused
                && (failure.plan_usage_exhausted || failure.is_harness_error())
        }
        None => error.is::<HarnessCannotRun>() || error.is::<crate::process::Silenced>(),
    }
}

/// Show what the tick returned in its Command log: its note, what came of
/// each action, and each question.
fn report(tick: &TickResult) {
    let output = &tick.output;
    let shown = |text: &str| crate::cronjobs::report_line(text);
    logs::print(&format!("Steward note: {}", shown(&output.note)));
    for line in &tick.lines {
        logs::print(&shown(line));
    }
    for question in &output.questions {
        logs::print(&format!(
            "Question {}: {}",
            question.id,
            shown(&question.question)
        ));
        if let Some(command) = &question.command {
            logs::print(&format!("Proposed for {}: {}", question.id, shown(command)));
        }
    }
    if output.fleet.is_some() {
        logs::print(&format!("{} rewritten", super::memory::FLEET));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_harness_cli_is_routable() {
        let error =
            anyhow::anyhow!("rustup is not on PATH").context("could not prepare the sandbox");
        assert!(!routable(&error));
    }

    #[test]
    fn a_harness_that_cannot_run_is_routable() {
        let error = anyhow::anyhow!("claude is not on PATH").context(HarnessCannotRun);
        assert!(routable(&error));
    }
}
