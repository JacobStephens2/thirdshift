//! Stop a Command by its durable record, retaining the request for its cleanup.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::command_record::{CommandRecord, CommandTree};
use super::effects::OnMachine;
use super::reading::{self, Snapshot};
use crate::config::UserConfig;

#[derive(Clone, Copy)]
pub enum Ending {
    Triage,
    Requeue,
}

#[derive(Deserialize, Serialize)]
pub struct Request {
    #[serde(flatten)]
    pub actor: super::Actor,
    pub requeue: bool,
}

impl Request {
    pub fn ending(&self) -> Ending {
        if self.requeue {
            Ending::Requeue
        } else {
            Ending::Triage
        }
    }
}

fn request_path(record: &Path) -> PathBuf {
    record.with_extension("stop.json")
}

pub(super) fn requested(record: &Path) -> Option<Request> {
    serde_json::from_slice(&std::fs::read(request_path(record)).ok()?).ok()
}

fn read(record: &Path) -> Result<CommandTree> {
    serde_json::from_slice(&std::fs::read(record)?)
        .with_context(|| format!("could not read Command record {}", record.display()))
}

fn require_live(record: &CommandRecord) -> Result<()> {
    if let Some(outcome) = &record.outcome {
        bail!("cannot stop {}: Command ended: {outcome}", record.name);
    }
    if !record.live(&mut OnMachine) {
        bail!(
            "cannot stop {}: Command died (its process is gone or its identity changed)",
            record.name
        );
    }
    Ok(())
}

pub fn stop(input: &str, requeue: bool, json: bool) -> Result<()> {
    let request = Request {
        actor: super::Actor::cli("Stop")?,
        requeue,
    };
    let path = request_stop(input, request)?;
    wait(
        &path,
        &mut WallClock(Instant::now()),
        &mut std::io::stdout(),
        json,
    )
}

/// API Stop has the CLI's quiet wait and exact JSON result.
pub(crate) fn request_json(input: &str, request: Request) -> Result<serde_json::Value> {
    let path = request_stop(input, request)?;
    let mut output = Vec::new();
    wait(&path, &mut WallClock(Instant::now()), &mut output, true)?;
    Ok(serde_json::from_slice(&output)?)
}

/// Both callers publish and signal the same captured Command. Only the CLI
/// blocks waiting; the Console observes cleanup through its existing stream.
pub(crate) fn request_stop(input: &str, request: Request) -> Result<PathBuf> {
    let config = UserConfig::load()?;
    let snapshot = Snapshot::for_user(&config, chrono::Local::now())?;
    let path = snapshot.resolve(input)?.stop_target(input)?;
    let tree = read(&path)?;
    require_live(&tree.command)?;
    let mut file =
        tempfile::NamedTempFile::new_in(path.parent().context("Command record has no directory")?)?;
    file.write_all(&serde_json::to_vec(&request)?)?;
    file.persist_noclobber(request_path(&path))
        .context("could not write Stop request (a Stop may already have been requested)")?;
    // Recheck the durable outcome too: cleanup may have finished while the
    // requester was being identified. Signal only the original process.
    let signal = (|| {
        require_live(&read(&path)?.command)?;
        super::process_identity::terminate(tree.command.process_id, &tree.command.process_start)
    })();
    if let Err(error) = signal {
        let _ = std::fs::remove_file(request_path(&path));
        return Err(error);
    }
    Ok(path)
}

pub(crate) struct Inspection {
    pub details: serde_json::Value,
    pub command_log: Option<PathBuf>,
    /// A dispatched Run keeps the privacy of its owning Security run.
    pub security_details: bool,
    pub dismissal: Option<super::dismiss::Action>,
    pub can_stop: bool,
    pub stopping: bool,
    pub branches: Vec<String>,
    pub pull_requests: Vec<String>,
    /// Canonical log directory an Other-account Process Step read must stay
    /// under. Absent for the serving account. It is not resolved again.
    pub accepted_log_directory: Option<PathBuf>,
}

/// Read privacy from captured ownership, without Scoring or detail enrichment.
pub(crate) fn security_details(config: &UserConfig, input: &str) -> Result<bool> {
    let snapshot = Snapshot::for_user(config, chrono::Local::now())?;
    Ok(snapshot.resolve(input)?.security_details())
}

/// Availability follows the CLI's child refusal and captured process identity.
pub(crate) fn inspect(config: &UserConfig, input: &str) -> Result<Inspection> {
    let snapshot = Snapshot::details_for_user(config, chrono::Local::now(), input)?;
    let selected = snapshot.resolve(input)?;
    let pending = selected
        .owner
        .is_some_and(|owner| requested(&owner.record_path).is_some());
    let details = super::status::inspect::details(config, &snapshot, selected)?;
    let security_details = selected.security_details();
    let stopping = pending && !selected.process_exited() && details["outcome"].is_null();
    let work = if selected.process_exited() || !details["outcome"].is_null() {
        selected
            .owner
            .map(|owner| reading::retained_work(&owner.record_path, chrono::Local::now()))
            .transpose()?
            .unwrap_or_default()
    } else {
        reading::RetainedWork::default()
    };
    let github = super::github::load_for_snapshot(&config.logs_dir, &snapshot);
    let accepted_log_directory = selected
        .observation
        .accepted_log_directory()
        .map(Path::to_path_buf);
    Ok(Inspection {
        security_details,
        dismissal: super::dismiss::action(&snapshot, &github, input, config.inbox_days),
        details,
        command_log: selected.observation.command_log().map(Path::to_path_buf),
        can_stop: selected.stop_target(input).is_ok() && !pending,
        stopping,
        branches: work.branches.into_iter().collect(),
        pull_requests: work.pull_requests.into_iter().collect(),
        accepted_log_directory,
    })
}

trait Clock {
    fn elapsed(&self) -> Duration;
    fn sleep(&mut self);
}

struct WallClock(Instant);

impl Clock for WallClock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&mut self) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait(path: &Path, clock: &mut impl Clock, output: &mut impl Write, json: bool) -> Result<()> {
    let mut reminder = clock.elapsed();
    loop {
        let tree = read(path)?;
        if !tree.command.live(&mut OnMachine) {
            print_ending(path, &tree.command.name, output, json)?;
            return Ok(());
        }
        if !json && clock.elapsed().saturating_sub(reminder) >= Duration::from_secs(60) {
            writeln!(output, "{} still ending", tree.command.name)?;
            output.flush()?;
            reminder = clock.elapsed();
        }
        clock.sleep();
    }
}

fn print_ending(path: &Path, name: &str, output: &mut impl Write, json: bool) -> Result<()> {
    // The Command can save its outcome and exit between the poll's record
    // read and its liveness check. Take the outcome from the cleanup reload.
    let work = reading::retained_work(path, chrono::Local::now())?;
    Completion {
        version: 1,
        name: name.into(),
        outcome: work
            .outcome
            .unwrap_or_else(|| "died before recording an outcome".into()),
        issue_branches: work.branches.into_iter().collect(),
        pull_requests: work.pull_requests.into_iter().collect(),
    }
    .write(output, json)
}

#[derive(Deserialize, Serialize)]
struct Completion {
    version: u32,
    name: String,
    outcome: String,
    issue_branches: Vec<String>,
    pull_requests: Vec<String>,
}

impl Completion {
    fn write(&self, output: &mut impl Write, json: bool) -> Result<()> {
        if json {
            writeln!(output, "{}", serde_json::to_string(self)?)?;
        } else {
            writeln!(output, "{}: {}", self.name, self.outcome)?;
            for branch in &self.issue_branches {
                writeln!(output, "Issue branch left: {branch}")?;
            }
            for pr in &self.pull_requests {
                writeln!(output, "Pull request left: {pr}")?;
            }
        }
        Ok(())
    }
}

pub(crate) fn print_remote(value: serde_json::Value, json: bool) -> Result<()> {
    let completion: Completion = serde_json::from_value(value)?;
    completion.write(&mut std::io::stdout(), json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{Choice, ChosenBy, Harness};
    use crate::issue::IssueUrl;
    use crate::logs::Work;

    fn running_command() -> CommandTree {
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        let mut command = CommandRecord::new(
            Work::Run(&issue),
            "stamp",
            &Choice {
                harness: Harness::Claude,
                model: None,
                effort: None,
                chosen_by: ChosenBy::Default,
            },
            chrono::Local::now().fixed_offset(),
        );
        command.process_start = super::super::process_identity::start(command.process_id).unwrap();
        CommandTree {
            command,
            dispatched: Vec::new(),
        }
    }

    #[test]
    fn stop_reports_the_outcome_saved_between_polling_the_record_and_observing_exit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("example.command.json");
        let poll = running_command();
        let mut ended = poll.clone();
        ended.command.outcome = Some("interrupted".into());
        std::fs::write(&path, serde_json::to_vec(&ended).unwrap()).unwrap();

        let mut output = Vec::new();
        print_ending(&path, &poll.command.name, &mut output, true).unwrap();
        let stopped: Completion = serde_json::from_slice(&output).unwrap();
        assert_eq!(stopped.outcome, "interrupted");
    }

    #[test]
    fn waiting_reports_still_ending_each_minute_then_the_outcome_and_resources() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("example.command.json");
        let tree = running_command();
        std::fs::write(&path, serde_json::to_vec(&tree).unwrap()).unwrap();
        struct Minutes {
            elapsed: u64,
            path: PathBuf,
        }
        impl Clock for Minutes {
            fn elapsed(&self) -> Duration {
                Duration::from_secs(self.elapsed)
            }
            fn sleep(&mut self) {
                self.elapsed += 1;
                if self.elapsed == 125 {
                    let mut tree = read(&self.path).unwrap();
                    tree.command.outcome = Some("interrupted".into());
                    tree.command.issue_branch = Some("issue-7".into());
                    tree.command.pull_request =
                        Some("https://github.com/acme/widgets/pull/1".into());
                    std::fs::write(&self.path, serde_json::to_vec(&tree).unwrap()).unwrap();
                }
            }
        }
        let mut output = Vec::new();
        wait(
            &path,
            &mut Minutes {
                elapsed: 0,
                path: path.clone(),
            },
            &mut output,
            false,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "acme/widgets#7 still ending\nacme/widgets#7 still ending\nacme/widgets#7: interrupted\nIssue branch left: issue-7\nPull request left: https://github.com/acme/widgets/pull/1\n"
        );
    }
}
