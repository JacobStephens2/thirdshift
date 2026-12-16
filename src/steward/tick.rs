//! `thirdshift steward`: one steward tick. thirdshift gathers the fleet
//! check's facts, starts one read-only session with the steward skill,
//! checks what it returns, and writes the fleet's memory itself. In this
//! version a tick carries out no actions: each one its session wants is
//! recorded as a proposal.
//!
//! The session runs in the read-only whole-machine sandbox a Triage run uses
//! (ADR 0038): it reads issue text and logs other people can influence, so
//! it holds no GitHub credentials, no ssh and no writable path outside its
//! workspace and scratch. Where that sandbox can't start, the tick refuses.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::Local;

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

/// How a tick that completed ended.
pub(crate) struct Ended {
    pub proposals: usize,
    pub questions: usize,
}

impl Ended {
    pub fn summary(&self) -> String {
        let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
        format!(
            "Steward tick complete: {}, {}",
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
    let check = super::check::Check::read(config)?;
    let first_tick = !memory.has_fleet()?;
    let workspace = tempfile::Builder::new()
        .prefix("steward-")
        .tempdir_in(crate::scratch::temp_dir().unwrap_or_else(std::env::temp_dir))
        .context("could not create the steward session's workspace")?;
    let workspace = workspace.path().canonicalize()?;
    Git::new(&workspace)
        .run(&["init", "--quiet"])
        .context("could not prepare the steward session's workspace")?;
    fs::write(workspace.join(CHECK), serde_json::to_string_pretty(&check)?)?;
    let cronjobs = crate::cronjobs::show(true).unwrap_or_else(|error| {
        serde_json::json!({"state": "unread", "reason": format!("{error:#}")}).to_string()
    });
    fs::write(workspace.join(CRONJOBS), cronjobs)?;
    memory.copy_into(&workspace, started)?;
    let skill = crate::skills::find(&workspace, "thirdshift-steward")?;
    let (home, user_config) = crate::config::home_and_path()?;
    let prompt = prompt::steward_tick(
        &skill.path,
        &super::fleet_directory(&home),
        &config.logs_dir,
        &user_config,
        first_tick,
    );
    let sandbox = Sandbox {
        workspace: &workspace,
        bwrap: &bwrap,
        read_token_files: &config.triage_read_token_files,
    };
    on_routes(config, harness, |choice, route| {
        session(choice, route, &sandbox, &prompt)
    })?;
    let output = Output::read(&workspace, first_tick)?;
    report(&output);
    let backup = memory.write(&output, started)?;
    if let Some(backup) = backup {
        progress::step(format_args!(
            "{} backed up to {}",
            super::memory::FLEET,
            backup.display()
        ));
    }
    Ok(Ended {
        proposals: output.actions.len(),
        questions: output.questions.len(),
    })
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

/// Show what the tick returned in its Command log: its note, each action as
/// a proposal, and each question.
fn report(output: &Output) {
    let shown = |text: &str| crate::cronjobs::report_line(text);
    logs::print(&format!("Steward note: {}", shown(&output.note)));
    for action in &output.actions {
        logs::print(&format!(
            "Proposed: {} ({})",
            shown(&action.command),
            shown(&action.reason)
        ));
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
