//! `thirdshift steward`: one steward tick. thirdshift gathers the fleet
//! check's facts, starts one read-only session with the steward skill,
//! checks what it returns, carries out the actions on the allowed list that
//! pass its own checks, records the rest as proposals, and writes the
//! fleet's memory itself. Its questions become Needs you rows, and its Run
//! notification is emailed only when a question or proposal is new.
//!
//! The session runs in the read-only whole-machine sandbox a Triage run uses
//! (ADR 0038): it reads issue text and logs other people can influence, so
//! it holds no GitHub credentials, no ssh and no writable path outside its
//! workspace and scratch. Where that sandbox can't start, the tick refuses.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};

use super::act::{ActionFailure, Carried, Outcome, Steward};
use super::memory::Memory;
use super::output::{Output, Proposal, Question};
use super::questions::New;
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

/// How a tick that completed ended: what came of its actions, the questions
/// it asked, and which of those and its proposals the Day shift hasn't heard
/// of.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Ended {
    pub done: usize,
    pub skipped: usize,
    pub failed: usize,
    /// How many actions were not done, each a proposal.
    pub proposed: usize,
    /// The proposals with an exact command for the Day shift to run.
    pub proposals: Vec<Proposal>,
    failures: BTreeMap<String, String>,
    pub questions: Vec<Question>,
    /// The questions and proposals the last completed tick didn't leave.
    pub new: New,
    /// The Open threads, where the Day shift answers a question.
    pub open_md: PathBuf,
}

impl Ended {
    fn of(
        carried: &[Carried],
        proposals: Vec<Proposal>,
        failures: BTreeMap<String, String>,
        questions: Vec<Question>,
        new: New,
        open_md: PathBuf,
    ) -> Self {
        let count = |matches: fn(&Outcome) -> bool| {
            carried
                .iter()
                .filter(|carried| matches(&carried.outcome))
                .count()
        };
        Self {
            done: count(|outcome| matches!(outcome, Outcome::Done(_))),
            skipped: count(|outcome| matches!(outcome, Outcome::Skipped(_))),
            failed: count(|outcome| matches!(outcome, Outcome::Failed(_))),
            proposed: count(|outcome| matches!(outcome, Outcome::Proposed { .. })),
            proposals,
            failures,
            questions,
            new,
            open_md,
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "Steward tick complete: {} done, {} skipped, {} failed, {}, {}",
            self.done,
            self.skipped,
            self.failed,
            plural(self.proposed, "proposal"),
            plural(self.questions.len(), "question")
        )
    }

    /// Whether the tick has something for the Day shift to hear about by
    /// email: a question or a proposal the last completed tick didn't leave.
    /// A proposal is what the tick may not do itself, so each one is a
    /// failure or chore it could not resolve.
    pub fn tells_the_day_shift(&self) -> bool {
        !self.new.questions.is_empty()
            || !self.new.proposals.is_empty()
            || !self.new.failures.is_empty()
    }

    /// The Run notification's subject: what is new.
    pub fn subject(&self, host: &str) -> String {
        let new = [
            (self.new.questions.len(), "new question"),
            (self.new.proposals.len(), "new proposal"),
            (self.new.failures.len(), "new action failure"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, word)| plural(n, word))
        .collect::<Vec<_>>()
        .join(", ");
        format!(
            "[thirdshift] Steward tick on {}: {new}",
            crate::notification::notification_field(host),
        )
    }

    /// What the Run notification adds: each new question, with the command
    /// it proposes, those still open from earlier ticks, and the tick's
    /// proposals, new ones first. Text the session wrote is indented under
    /// its label, a line at a time, with every control character shown, so
    /// none of it can pass for one of the notification's own lines.
    pub fn notification(&self) -> String {
        let shown = crate::cronjobs::report_line;
        let mut text = String::new();
        if !self.new.questions.is_empty() {
            text += &format!(
                "\nNew questions: answer each under its heading in {}, or dismiss its Needs you row.\n",
                self.open_md.display()
            );
        }
        for question in &self.new.questions {
            text += &format!("\nQuestion {}:\n", question.id);
            for line in question.question.lines() {
                text += &format!("    {}\n", shown(line));
            }
            if let Some(command) = &question.command {
                text += &format!("  Proposed: {}\n", shown(command));
            }
            text += &format!(
                "  Dismiss:  thirdshift dismiss {}{}\n",
                super::questions::SELECTOR,
                question.id
            );
        }
        let still_open: Vec<&str> = self
            .questions
            .iter()
            .filter(|question| !self.new.questions.contains(question))
            .map(|question| question.id.as_str())
            .collect();
        if !still_open.is_empty() {
            text += &format!("\nStill open:   {}\n", still_open.join(", "));
        }
        let (new, again): (Vec<&Proposal>, Vec<&Proposal>) = self
            .proposals
            .iter()
            .partition(|proposal| self.new.proposals.contains(proposal));
        for (label, proposals) in [("New proposals", new), ("Proposed again", again)] {
            if proposals.is_empty() {
                continue;
            }
            text += &format!("\n{label}:\n");
            for proposal in proposals {
                text += &format!(
                    "  {}\n    {}\n",
                    shown(&proposal.command),
                    shown(&proposal.reason)
                );
            }
        }
        for (label, fresh) in [
            ("New action failures", true),
            ("Action failures seen again", false),
        ] {
            let failures = self
                .failures
                .iter()
                .filter(|(action, _)| self.new.failures.contains(action) == fresh);
            let mut heading = Some(label);
            for (action, error) in failures {
                if let Some(label) = heading.take() {
                    text += &format!("\n{label}:\n");
                }
                text += &format!("  {}\n    {}\n", shown(action), shown(error));
            }
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text
    }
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
    let facts = super::check::Check::read(config)?;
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
    let mut output = Output::read(&workspace, first_tick)?;
    // Read before any file changes or action: a tick that can't read what
    // the last one left fails with the fleet's memory as it was.
    let left = super::questions::Left::read(&config.logs_dir)?;
    let mut steward = Steward::new(config, &facts, memory.directory().to_owned());
    let carried = steward.carry_out(&output.actions, &mut output.questions, &left);
    super::questions::add_to_open(&mut output.open, &output.questions);
    report(&output, &carried);
    let lines: Vec<String> = carried.iter().map(Carried::line).collect();
    let backup = memory.write(&output, &lines, started)?;
    if let Some(backup) = backup {
        progress::step(format_args!(
            "{} backed up to {}",
            super::memory::FLEET,
            backup.display()
        ));
    }
    let proposals: Vec<_> = carried.iter().filter_map(Carried::proposal).collect();
    let failures: BTreeMap<_, _> = carried
        .iter()
        .filter_map(|action| action.failure(&config.logs_dir))
        .map(|ActionFailure { action, error }| (action, error))
        .collect();
    let failure_keys: Vec<_> = failures.keys().cloned().collect();
    let new = left.replace(&output.questions, &proposals, &failure_keys, started)?;
    super::fleet::remember(memory.directory(), &facts.machines)?;
    memory.complete(started, facts.activity_after(started))?;
    Ok(Ended::of(
        &carried,
        proposals,
        failures,
        output.questions,
        new,
        super::open_threads(&home),
    ))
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
/// usage limit or a Harness error a wire frame reported, never a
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
        None => error.is::<HarnessCannotRun>(),
    }
}

/// Show what the tick returned in its Command log: its note, what came of
/// each action, and each question.
fn report(output: &Output, carried: &[Carried]) {
    let shown = |text: &str| crate::cronjobs::report_line(text);
    logs::print(&format!("Steward note: {}", shown(&output.note)));
    for carried in carried {
        logs::print(&shown(&carried.line()));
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
