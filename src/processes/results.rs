//! Retained files and accepted results for one Process execution.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};

use super::{ResolvedStep, StepFailure, StepKind, failure_outcome, one_line};
use crate::issue::IssueUrl;
use crate::{interrupt, logs, progress, prompt};

pub(super) struct StepResults {
    directory: PathBuf,
    accepted: Vec<AcceptedStep>,
    last: String,
}

struct AcceptedStep {
    position: usize,
    began_at: DateTime<Utc>,
    name: String,
    path: PathBuf,
}

pub(super) struct StepResultPaths<'a> {
    pub(super) directory: &'a Path,
    pub(super) file: PathBuf,
}

#[derive(Debug)]
struct StepResultWriteError(PathBuf);

impl std::fmt::Display for StepResultWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "could not write {}", self.0.display())
    }
}

impl StepResultPaths<'_> {
    pub(super) fn command_output(&self, output: Output) -> Result<String> {
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        if !output.status.success() {
            self.write(&text)?;
            match output.status.code() {
                Some(code) => bail!("exit status {code}"),
                None => bail!("exit status {}", output.status),
            }
        }
        Ok(text)
    }

    fn write(&self, text: &str) -> Result<()> {
        fs::write(&self.file, text).with_context(|| StepResultWriteError(self.file.clone()))
    }
}

impl StepResults {
    pub(super) fn for_command(dispatched_issue: Option<&IssueUrl>) -> Result<Self> {
        let owner = logs::captured_owner().map_err(anyhow::Error::msg)?;
        let mut directory = owner
            .log_path()
            .context("a Process has no Command log")?
            .with_extension("steps");
        if let Some(issue) = dispatched_issue {
            directory.push(format!("issue-{}", issue.number));
        }
        Self::create(directory)
    }

    pub(super) fn for_trial(output: &Path) -> Result<Self> {
        Self::create(output.join("steps"))
    }

    fn create(directory: PathBuf) -> Result<Self> {
        fs::create_dir_all(&directory)
            .with_context(|| format!("could not create {}", directory.display()))?;
        Ok(Self {
            directory,
            accepted: Vec::new(),
            last: String::new(),
        })
    }

    pub(super) fn paths(&self, step: &ResolvedStep) -> StepResultPaths<'_> {
        StepResultPaths {
            directory: &self.directory,
            file: self.directory.join(format!("{}.txt", step.name)),
        }
    }

    pub(super) fn earlier(&self, step: &ResolvedStep) -> prompt::EarlierSteps<'_> {
        prompt::EarlierSteps {
            results: self
                .accepted
                .iter()
                .map(|result| (result.name.as_str(), result.path.as_path()))
                .collect(),
            first: step.position == 0,
        }
    }

    pub(super) fn result(&self, position: usize) -> Option<(&Path, DateTime<Utc>)> {
        let result = self
            .accepted
            .iter()
            .find(|result| result.position == position)?;
        Some((&result.path, result.began_at))
    }

    pub(super) fn into_last(self) -> String {
        self.last
    }

    /// Executors finish Steps in declaration order, after all siblings have run.
    pub(super) fn finish<'a>(
        &mut self,
        step: &'a ResolvedStep,
        elapsed: Duration,
        began_at: DateTime<Utc>,
        outcome: Result<String>,
    ) -> Result<(), StepFailure<'a>> {
        let failure = |error| StepFailure { step, error };
        let duration = progress::duration(elapsed);
        let paths = self.paths(step);
        let message = match outcome {
            Ok(message) => {
                progress::step(format_args!(
                    "step {}: {duration} succeeded ({})",
                    step.log_name(),
                    step.log_context()
                ));
                paths.write(&message).map_err(failure)?;
                message
            }
            Err(error) => {
                progress::step(format_args!(
                    "step {}: {duration} {}: {} ({})",
                    step.log_name(),
                    failure_outcome(&error),
                    one_line(&error),
                    step.log_context()
                ));
                // A result write failure stops even an optional Step. A file
                // cannot loosen a catalogue review's trust gate either.
                if !step.optional
                    || error.is::<StepResultWriteError>()
                    || matches!(step.kind, StepKind::SecurityReview)
                    || interrupt::requested()
                {
                    return Err(failure(error));
                }
                if !paths.file.is_file() {
                    return Ok(());
                }
                fs::read_to_string(&paths.file)
                    .with_context(|| format!("could not read {}", paths.file.display()))
                    .map_err(failure)?
            }
        };
        self.accepted.push(AcceptedStep {
            position: step.position,
            began_at,
            name: step.name.clone(),
            path: paths.file,
        });
        self.last = message;
        Ok(())
    }
}
