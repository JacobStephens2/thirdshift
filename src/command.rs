//! A command's lifecycle, from its start to its exit code, for every command
//! that does factory work: a Run or Spec run started on an Issue URL,
//! or a Pass. A child Run goes through it too, as part
//! of the command that started it.
//!
//! A command [`start`]s: it begins its record in the logs, loads the User
//! config, offering Setup, installs the interrupt handler and checks its Run
//! notification, in that order. It does its work, then [`Started::finish`]es
//! with its [`Ending`]: the Factory skills it wrote out for its sessions
//! removed, then the Activity log's end line, the terminal display and the
//! Run notification, in that order, only the display of those three for a
//! skipped pass; then, best effort, its Run metrics pushed to any report
//! destination.

use std::process::ExitCode;
use std::time::Instant;

use crate::architect::{self, Reviewed};
use crate::asks::{Flags, MissingSelfMergeCheck};
use crate::config::UserConfig;
use crate::failed_run::FailedRun;
use crate::harness::Choice;
use crate::interrupt;
use crate::issue::IssueUrl;
use crate::logs::{self, Begin};
use crate::notification::{About, NotificationAsk, RunNotification};
use crate::pickup;
use crate::progress;
use crate::run::Ended;
use crate::run_ending;
use crate::setup;
use crate::skills;

/// How a command that did factory work, or was skipped before any, ended.
pub enum Ending {
    Scoring(Result<usize, FailedRun>),
    Release(Result<crate::release::Ended, FailedRun>),
    Triage(Result<crate::triage::Ended, FailedRun>),
    Steward(Result<crate::steward::tick::Ended, FailedRun>),
    /// A Run or a Spec run ended: started by hand, or dispatched by a Pickup
    /// run.
    Run(Ended),
    /// An Architect run was not skipped: how its Architecture review ended,
    /// failing if anything before it did, and how the run it dispatched its
    /// plan as ended, if it dispatched one.
    Architect {
        review: Result<Reviewed, FailedRun>,
        dispatched: Option<Ended>,
    },
    /// A Security run completed its audit, or failed.
    Security(crate::security::Ended),
    /// A Security run dispatched a fix: how the fix's Run ended, the
    /// Security finding it was dispatched for, and the audit before it, if
    /// the Security run audited.
    SecurityFix {
        ended: Ended,
        finding: crate::security::RecordedFinding,
        audit: Option<Box<crate::security::Ended>>,
        close: crate::security::CloseOutcome,
    },
    /// A Pass was skipped before any work.
    Skipped(Skip),
}

/// Why a pass was skipped, and what it prints.
pub struct Skip {
    /// The line that says why, on stderr.
    pub reason: String,
    /// The URLs it puts on stdout, a line each: those of the issues it was
    /// skipped for, if any.
    pub urls: Vec<String>,
}

impl From<architect::Skipped> for Skip {
    /// An Architect run's skip: its reason, and the URLs of the issues it
    /// was skipped for.
    fn from(skipped: architect::Skipped) -> Self {
        Skip {
            reason: skipped.to_string(),
            urls: skipped.urls().into_iter().map(String::from).collect(),
        }
    }
}

impl From<pickup::Skipped> for Skip {
    /// A Pickup run's skip: its reason, with nothing on stdout.
    fn from(skipped: pickup::Skipped) -> Self {
        Skip {
            reason: skipped.to_string(),
            urls: Vec::new(),
        }
    }
}

/// A command started, with its Run notification checked if it asked for
/// one, to finish with its [`Ending`].
pub struct Started {
    notification: Option<RunNotification>,
    /// Only the top-level command reports elapsed wall time.
    started: Option<Instant>,
}

/// Start a command that begins in the logs as `begin` says: load the User
/// config, after offering Setup where there is none; install the interrupt
/// handler; then check the Run notification that `ask` of that config asks
/// for, if any, about `about`. Returns the User config, for the command's
/// own asks, and the command to finish, or, if any of that fails, the
/// failure to exit with, its error reported.
pub fn start(
    begin: Begin,
    ask: impl FnOnce(&UserConfig) -> NotificationAsk,
    about: About,
) -> Result<(UserConfig, Started), ExitCode> {
    start_with_merge_check(begin, ask, about, None)
}

/// Validate an explicitly required Self-merge check before announcing work
/// or gathering the Run notification's GitHub context.
pub fn start_with_merge_check(
    begin: Begin,
    ask: impl FnOnce(&UserConfig) -> NotificationAsk,
    about: About,
    flags: Option<&Flags>,
) -> Result<(UserConfig, Started), ExitCode> {
    let started = (!matches!(begin, Begin::ChildRun(..))).then(Instant::now);
    let preflight_config = if let Some(flags) = flags.filter(|flags| flags.requires_merge_check()) {
        let config = UserConfig::load().map_err(|error| failure(&error))?;
        if let About::Issue(issue) = &about {
            flags.required_merge_check(&issue.repo(), &config)
        } else {
            flags.required_launch_merge_check(&config)
        }
        .map_err(|error| failure(&error))?;
        Some(config)
    } else {
        None
    };
    logs::begin(begin);
    let config = match preflight_config {
        Some(config) => config,
        None => setup::offer()
            .and_then(|()| UserConfig::load())
            .map_err(|error| failure(&error))?,
    };
    logs::configured(&config);
    // First, so no interrupt can end the command once its notification is
    // checked.
    interrupt::install().map_err(|error| failure(&error))?;
    if let About::Issue(issue) = &about {
        logs::preflight_issue(issue);
    }
    let notification = if started.is_some() {
        Some(
            RunNotification::new(ask(&config), &config.email, about)
                .map_err(|error| failure(&error))?,
        )
    } else {
        None
    };
    Ok((
        config,
        Started {
            notification,
            started,
        },
    ))
}

impl Started {
    /// Whether this is the top-level command, not a child Run it started.
    fn top_level(&self) -> bool {
        self.started.is_some()
    }

    /// Take note that the command's sessions run on `harness`, which its Run
    /// notification names.
    pub fn built_with(&mut self, harness: &Choice) {
        if let Some(notification) = &mut self.notification {
            notification.built_with(harness);
        }
    }

    /// Take note that the Pickup run took the Ready issue `issue`, titled
    /// `title`, which its Run notification is then about.
    pub fn took(&mut self, issue: &IssueUrl, title: String, is_spec: bool) {
        if let Some(notification) = &mut self.notification {
            notification.took(issue, title, is_spec);
        }
    }

    /// Retain a Fix run's PR snapshot before Delivery can fail or be interrupted.
    pub fn pull_request(&mut self, pr: &crate::review::PullRequestUrl, title: &str) {
        if let Some(notification) = &mut self.notification {
            notification.pull_request(pr, title);
        }
    }

    /// Finish the command that ended as `ending`: remove the Factory skills
    /// it wrote out for its sessions, if it did, write the Activity log's
    /// end line, show how it ended, then save its Run notification and
    /// email it if asked. A skipped pass only shows how it ended: its skip is
    /// recorded where it was decided, and it sends no notification. Returns
    /// its exit code.
    pub fn finish(self, ending: Ending) -> ExitCode {
        skills::remove_written();
        let account = match run_ending::read(&ending) {
            Ok(account) => account,
            Err(skip) => return run_ending::show_skip(skip),
        };
        if account.outcome == "paused"
            && let Ending::Scoring(Err(failed)) = &ending
            && let Some(reached) = failed
                .error
                .downcast_ref::<crate::session::limits::Reached>()
        {
            logs::paused(&reached.0);
            progress::step("Scoring run paused");
        }
        logs::ended(account.summary());
        logs::finished(&account);
        let elapsed = match &ending {
            Ending::Run(_)
            | Ending::Architect {
                dispatched: Some(_),
                ..
            }
            | Ending::SecurityFix { .. } => self.started.map(|started| started.elapsed()),
            Ending::Scoring(_)
            | Ending::Steward(_)
            | Ending::Release(_)
            | Ending::Triage(_)
            | Ending::Architect { .. }
            | Ending::Security(_)
            | Ending::Skipped(_) => None,
        };
        // progress::step keeps lines in a Command log a Quota wait may already
        // have opened. The raw pre-audit diagnostic stays on the terminal.
        if let Some(diagnostic) = account
            .pre_audit_failure
            .and(account.ended.as_ref().err().map(|cause| cause.full()))
        {
            eprintln!("{diagnostic}");
        }
        let code = account.show(elapsed);
        let top_level = self.top_level();
        if let Some(notification) = self.notification {
            notification.finish(&account);
        }
        // Only the top-level Command reports, once its own record is written.
        if top_level {
            crate::console::report::after_command();
        }
        code
    }
}

/// `error` on stderr, after any lines a pass held from the terminal, then
/// what to do when the host running out of disk space caused it, and the exit
/// code of a failure.
pub fn failure(error: &anyhow::Error) -> ExitCode {
    if let Some(error) = error.downcast_ref::<MissingSelfMergeCheck>() {
        return crate::argument_error(format_args!("{error}"));
    }
    logs::show_held();
    progress::step(format_args!("{error:#}"));
    if crate::failed_run::out_of_disk(error) {
        progress::step(crate::failed_run::OUT_OF_DISK);
    }
    if crate::session::limits::plan_usage_paused(error).is_some() {
        return ExitCode::from(run_ending::PAUSED_EXIT);
    }
    ExitCode::FAILURE
}
