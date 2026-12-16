//! `thirdshift steward`: one steward tick. thirdshift gathers the fleet
//! check's facts, starts one read-only session with the steward skill,
//! checks what it returns, carries out the actions on the allowed list that
//! pass its own checks, records the rest as proposals, and writes the
//! fleet's memory itself.
//!
//! The session runs in the read-only whole-machine sandbox a Triage run uses
//! (ADR 0038): it reads issue text and logs other people can influence, so
//! it holds no GitHub credentials, no ssh and no writable path outside its
//! workspace and scratch. Where that sandbox can't start, the tick refuses.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};

use super::act::{Carried, Outcome, Steward};
use super::memory::Memory;
use super::output::Output;
use crate::config::UserConfig;
use crate::git::Git;
use crate::harness::{Choice, ChosenBy};
use crate::sandbox::triage::Availability;
use crate::session::{self, Kind, Purpose};
use crate::{logs, plan_usage, progress, prompt};

/// The file in the workspace holding the fleet check's facts.
pub(crate) const CHECK: &str = "check.json";
/// The file in the workspace holding this account's crontab entries.
pub(crate) const CRONJOBS: &str = "cronjobs.json";

/// How a tick that completed ended: what came of its actions, and how many
/// questions it asked.
pub(crate) struct Ended {
    pub done: usize,
    pub skipped: usize,
    pub failed: usize,
    pub proposals: usize,
    pub questions: usize,
}

impl Ended {
    fn of(carried: &[Carried], questions: usize) -> Self {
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
            proposals: count(|outcome| matches!(outcome, Outcome::Proposed { .. })),
            questions,
        }
    }

    pub fn summary(&self) -> String {
        let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
        format!(
            "Steward tick complete: {} done, {} skipped, {} failed, {}, {}",
            self.done,
            self.skipped,
            self.failed,
            plural(self.proposals, "proposal"),
            plural(self.questions, "question")
        )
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
    let mut steward = Steward::new(config, &facts, memory.directory().to_owned())?;
    let carried = steward.carry_out(&output.actions, &mut output.questions);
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
    Ok(Ended::of(&carried, output.questions.len()))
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
    if harness.chosen_by != ChosenBy::Routes || candidates.len() < 2 {
        return attempt(&plan_usage::settled_route(harness), 0);
    }
    let mut tried: Vec<usize> = Vec::new();
    loop {
        let index = match router.pick(false, &tried) {
            Some(picked) => picked.index,
            None if tried.is_empty() => 0,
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
