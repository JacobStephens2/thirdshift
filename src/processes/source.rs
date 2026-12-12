//! The Ticket source and publication seam. Factory policy lives here; local
//! execution supplies a prepared checkout and never publishes it.

use super::*;
use crate::claim::{self, Claim};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;

/// Preserve unfinished Issue-branch work consistently for direct and
/// dispatched Custom processes.
pub(super) fn execute_issue_steps(
    process: &str,
    prepared: &Prepared,
    issue_run: &mut IssueRun<'_>,
) -> Result<StepOutcome> {
    if issue_run.child_asks.self_merge_check.is_some() {
        issue_run.pull_request.before_opening_session()?;
    }
    if prepared.spec_branch
        && let Some(checkout) = issue_run.checkout.as_mut()
    {
        checkout.keep_unpublished_on_cleanup();
    }
    let result = execute_groups(process, prepared, Some(&mut *issue_run));
    if let Err(error) = &result {
        let context = continuation(issue_run);
        let on_origin = issue_run.on_origin;
        if issue_run.failure.is_none()
            && let Some(checkout) = issue_run.checkout.as_mut()
        {
            issue_run.failure = Some(preserve_step_failure(
                checkout,
                &mut issue_run.pull_request,
                context,
                on_origin,
                error,
                recovery::Stage::Implementation,
            ));
        }
        if let Some(tickets) = &issue_run.spec_tickets {
            let _ = issue_run.pull_request.show_checklist(&tickets.checklist);
            if let Some(failed) = &mut issue_run.failure {
                tickets.record_failure(failed);
            }
        }
        if !issue_run.delivered {
            let context = continuation(issue_run);
            if let Some(failed) = &mut issue_run.failure
                && let Some(recovery) = &mut failed.recovery
            {
                if crate::failed_run::out_of_disk(failure_cause(&failed.error, error)) {
                    recovery.add_out_of_disk();
                }
                recovery.add_command_context(context, on_origin);
                for line in recovery.lines() {
                    progress::step(line);
                }
            }
        }
    }
    result
}

fn failure_cause<'a>(retained: &'a anyhow::Error, step: &'a anyhow::Error) -> &'a anyhow::Error {
    if retained.is::<CauseInStepResult>() {
        step
    } else {
        retained
    }
}

pub(super) fn preserve_step_failure(
    checkout: &mut Worktree,
    pull_request: &mut PullRequest,
    context: recovery::Continuation,
    on_origin: bool,
    error: &anyhow::Error,
    stage: recovery::Stage,
) -> crate::failed_run::FailedRun {
    let reason = Cause::of(error).first_line().to_string();
    let preserved = checkout.preserve_failed_run(&context.base, &reason, &mut || {
        pull_request.ensure_preservable()
    });
    let preservation = recovery::preservation_of(preserved, progress::step);
    let mut recovery = Recovery::new(stage, preservation);
    recovery.record_worktree(checkout.path().to_path_buf());
    recovery.add_command_context(context, on_origin);
    let mut failed: crate::failed_run::FailedRun = anyhow!("{error:#}").into();
    failed.recovery = Some(Box::new(recovery));
    match pull_request.finish_failed_run(false) {
        Ok(url) => failed.pr_url = url,
        Err(error) => progress::step(format_args!(
            "warning: could not finish the failed PR: {error:#}"
        )),
    }
    failed
}

pub(super) fn resolve_process_issue(issue: Option<IssueInput>) -> Result<Option<IssueUrl>> {
    let Some(issue) = issue else {
        return Ok(None);
    };
    let issue = launch::resolve_issue(issue)?;
    let origin = Git::new(std::env::current_dir()?).run(&["config", "remote.origin.url"])?;
    if !issue.matches_origin(&origin) {
        bail!(
            "origin mismatch: {} is not in the repository at origin {origin}",
            issue.url
        );
    }
    Ok(Some(issue))
}

pub(super) fn require_issue(
    path: &Path,
    file: &ProcessFile,
    issue: Option<&IssueUrl>,
) -> Result<()> {
    ensure!(
        !review::has_pull_request(file),
        "{} needs a pull-request <PR URL> input",
        path.display()
    );
    let Some(worktree) = file
        .worktrees
        .iter()
        .find(|worktree| worktree.branch_line().is_some())
    else {
        return Ok(());
    };
    let spec = worktree.kind == WorktreeKind::SpecBranch;
    let kind = if spec { "Spec" } else { "Issue" };
    if let Some(issue) = issue {
        let tickets = GitHub::new().tickets(issue)?;
        if spec == tickets.is_empty() {
            return Err(rule(
                path,
                worktree.branch_line().expect("branch line"),
                "issue",
                if tickets.is_empty() {
                    "a Spec-branch worktree needs an issue with sub-issues"
                } else {
                    "an Issue-branch worktree refuses an issue with sub-issues"
                },
            ));
        }
        return Ok(());
    }
    Err(rule(
        path,
        worktree.branch_line().expect("branch line"),
        "issue",
        format!(
            "a{article} {kind}-branch worktree needs an issue",
            article = if kind == "Issue" { "n" } else { "" }
        ),
    ))
}

/// All Ticket source and publication policy used by the Step engine.
/// The local adapter borrows a prepared repository; it never owns its cleanup.
pub(super) enum TicketSource {
    Factory,
    Local(Box<Local>),
}

pub(super) struct Local {
    choice: Choice,
    repository: PathBuf,
    issue_text: String,
    issue: IssueUrl,
    base: String,
    /// Base commit sampled before any session. Later moves of the base ref
    /// must not shrink the Security review diff.
    base_commit: String,
    branch: String,
    output: PathBuf,
    sandbox: Option<crate::sandbox::Launch>,
    last_log: Mutex<Option<PathBuf>>,
    steps: Mutex<Vec<crate::trial::Step>>,
}

impl TicketSource {
    pub(super) fn prepare_choices(
        &self,
        command: &mut CommandChoice,
        steps: &mut [ResolvedStep],
        security_review: bool,
        config: &UserConfig,
    ) {
        match self {
            Self::Factory => {
                command.check_steps(steps);
                for step in steps {
                    if matches!(step.kind, StepKind::SecurityReview) {
                        step.check_security_review(security_review, config);
                    }
                }
            }
            Self::Local(local) => {
                command.choice = local.choice.clone();
                for step in steps {
                    if !matches!(step.sources.harness, Source::Step) {
                        step.choice.harness = local.choice.harness;
                    }
                    if !matches!(step.sources.model, Source::Step) {
                        step.choice.model = local.choice.model.clone();
                    }
                    if !matches!(step.sources.effort, Source::Step) {
                        step.choice.effort = local.choice.effort.clone();
                    }
                }
            }
        }
    }

    pub(super) fn session<T>(
        &self,
        run: &StepRun<'_>,
        worktree: &Path,
        step: &ResolvedStep,
        action: impl FnOnce(&session::Sessions<'_>, usize) -> Result<T>,
    ) -> Result<T> {
        let ordinal = step.position + 1;
        match self {
            Self::Local(local) => {
                local
                    .session(ordinal, &step.name, worktree, run.choice, action)
                    .0
            }
            Self::Factory => {
                let mut logs = session::Logs::of_process(&launch::repo()?);
                if let Some(identity) = run.dispatched {
                    logs = logs.for_child(
                        run.issue.expect("a dispatched Ticket has an issue"),
                        identity.clone(),
                    );
                }
                let before_each = || match run.issue_author {
                    Some(author) => prepare_for_session(author, run.started, worktree),
                    None => Ok(()),
                };
                session::Sessions::checked_within(
                    &logs,
                    worktree,
                    run.choice,
                    None,
                    None,
                    &before_each,
                    |sessions| action(sessions, ordinal),
                )
                .0
            }
        }
    }

    pub(super) fn local_checkout(&self) -> Option<&Path> {
        match self {
            Self::Factory => None,
            Self::Local(local) => Some(&local.repository),
        }
    }

    pub(super) fn allow_step(&self, kind: &StepKind) -> Result<()> {
        if matches!(self, Self::Local(_)) {
            Local::allow_step(kind)?;
        }
        Ok(())
    }

    pub(super) fn step_results(&self, dispatched: Option<&IssueUrl>) -> Result<StepResults> {
        match self {
            Self::Factory => StepResults::for_command(dispatched),
            Self::Local(local) => StepResults::for_trial(&local.output),
        }
    }

    pub(super) fn implement(
        &self,
        run: &StepRun<'_>,
        worktree: &Path,
        step: &ResolvedStep,
    ) -> Result<StepOutcome> {
        match self {
            Self::Factory => run_implement(run, worktree, step),
            Self::Local(local) => {
                let text = prompt::local_implement(&local.issue, &local.base, &local.branch);
                run_session_step(run, worktree, step, |sessions, index| {
                    let message = sessions.run(session::Kind::ProcessStep(index), &text)?;
                    crate::trial::check_question(message.as_deref())?;
                    local.ensure_actionable()?;
                    Ok(StepOutcome::Text(message.unwrap_or_default()))
                })
            }
        }
    }

    pub(super) fn security_review(
        &self,
        prepared: &Prepared,
        step: &ResolvedStep,
        index: usize,
        issue_run: Option<&mut IssueRun<'_>>,
    ) -> Result<String> {
        match self {
            Self::Factory => run_security_review(
                prepared,
                step,
                index,
                issue_run.context("security-review has no Issue branch")?,
            ),
            Self::Local(local) => {
                let text = prompt::local_security_review(&local.issue, &local.base, &local.branch);
                local
                    .session(
                        index + 1,
                        &step.name,
                        &local.repository,
                        &step.choice,
                        |sessions, _| {
                            local.ensure_actionable()?;
                            let review = crate::security::review::run_local(
                                sessions,
                                &local.repository,
                                &local.issue,
                                &local.base_commit,
                                &local.output,
                                &text,
                            )?;
                            local.ensure_actionable()?;
                            retain_killed_work(&prepared.killed_work, index + 1, sessions);
                            let outcome = crate::security::review::Outcome::of(
                                Ok(review),
                                sessions.last_log_of(session::Kind::SecurityReview),
                            )?;
                            if let Some(hold) = outcome.hold() {
                                return Err(hold.into());
                            }
                            Ok(outcome.entry())
                        },
                    )
                    .0
            }
        }
    }
}

impl Local {
    pub(super) fn allow_step(kind: &StepKind) -> Result<()> {
        match kind {
            StepKind::Implement
            | StepKind::SecurityReview
            | StepKind::Skill { .. }
            | StepKind::Command(_) => Ok(()),
            StepKind::Delivery => bail!("local Ticket source refuses publishing Step delivery"),
            StepKind::SelfMerge => bail!("local Ticket source refuses publishing Step self-merge"),
            StepKind::ReviewAndAddress
            | StepKind::ArchitectureReview
            | StepKind::SpecReview
            | StepKind::SecurityAudit
            | StepKind::ReproduceFindings
            | StepKind::RunPublishedIssue { .. }
            | StepKind::LandTickets { .. }
            | StepKind::FixFindings { .. }
            | StepKind::CloseFindings => bail!("this Step requires the factory Ticket source"),
        }
    }
}

impl Local {
    fn ensure_actionable(&self) -> Result<()> {
        let git = Git::new(&self.repository);
        ensure!(
            git.run(&["symbolic-ref", "--short", "HEAD"])? == self.branch,
            "local Ticket source requires Issue branch {}",
            self.branch
        );
        git.run(&["merge-base", &self.base, "HEAD"])?;
        Ok(())
    }

    pub(super) fn session<T>(
        &self,
        index: usize,
        role: &str,
        worktree: &Path,
        choice: &Choice,
        action: impl FnOnce(&session::Sessions<'_>, usize) -> Result<T>,
    ) -> (Result<T>, Option<PathBuf>) {
        let logs = session::Logs::of_trial_step(&self.output, role);
        let before_each = || {
            self.ensure_actionable()?;
            restore_issue_file(&self.repository, &self.issue_text)?;
            if worktree != self.repository {
                skills::exclude(&Git::new(worktree), &format!("/{}", prompt::ISSUE_FILE))?;
                restore_issue_file(worktree, &self.issue_text)?;
            }
            Ok(())
        };
        let action = |sessions: &session::Sessions<'_>| action(sessions, index);
        // Different Step Harnesses need their own login, provider allowlist
        // and launcher. Keep its guard alive through completion and Resume.
        let alternate = if self.sandbox.is_some()
            && (choice.harness != self.choice.harness
                || (choice.harness == Harness::OpenCode && choice.model != self.choice.model))
        {
            match crate::sandbox::for_trial(choice, &self.repository, &self.output) {
                Ok(sandbox) => sandbox,
                Err(error) => return (Err(error), None),
            }
        } else {
            None
        };
        let launch = alternate
            .as_ref()
            .map(|prepared| prepared.launch())
            .or_else(|| self.sandbox.clone())
            .map(|launch| {
                launch
                    .with_writable_directory(worktree)
                    .with_writable_directory(&self.output.join("security-reviews"))
            });
        let result = match launch.as_ref() {
            Some(sandbox) => session::Sessions::checked_within_sandboxed(
                &logs,
                worktree,
                choice,
                sandbox,
                &before_each,
                action,
            ),
            None => session::Sessions::checked_within(
                &logs,
                worktree,
                choice,
                None,
                None,
                &before_each,
                action,
            ),
        };
        if result.1.is_some() {
            *self.last_log.lock().expect("local session log") = result.1.clone();
        }
        result
    }
}

/// One admitted Process definition, including the declarations after the Trial's cutoff.
pub(crate) struct TrialProcess {
    requested_process: String,
    diagnostic_path: PathBuf,
    text: String,
    file: ProcessFile,
}

pub(crate) struct ArmInputs {
    pub file_stem: String,
    pub text: String,
    pub steps: Vec<(String, Choice)>,
    pub skills: Vec<String>,
}

impl TrialProcess {
    /// Admit the full definition from the selected Arm build or the local source.
    pub(crate) fn admit(process: &str, compiled: Option<&str>) -> Result<Self> {
        let (definition, name) = match compiled {
            Some(text) => (
                ProcessText::compiled(
                    PathBuf::from("processes").join(format!("{process}.toml")),
                    text.to_owned(),
                ),
                Some(process),
            ),
            None if process.ends_with(".toml") => {
                let path = PathBuf::from(process);
                let definition = ProcessText::read(&path)
                    .with_context(|| format!("could not read Process {}", path.display()))?;
                (definition, None)
            }
            None => (Catalog::installed()?.source(process)?, Some(process)),
        };
        let file = validated(
            &definition.path,
            &definition.text,
            Some(AdmittedSource {
                name,
                definition: &definition,
            }),
        )?;
        validate_trial_prefix(process, &file)?;
        Ok(Self {
            requested_process: process.into(),
            diagnostic_path: definition.path,
            text: definition.text,
            file,
        })
    }

    /// Execute the non-publishing prefix in the Trial's prepared repository
    /// with its local origin and issue file.
    pub(crate) fn execute(
        self,
        repository: &Path,
        inputs: &crate::trial::Inputs,
        choice: &Choice,
        output: &Path,
        sandbox: Option<crate::sandbox::Launch>,
    ) -> (Result<String>, Option<PathBuf>, Vec<crate::trial::Step>) {
        let Self {
            requested_process,
            diagnostic_path,
            mut file,
            ..
        } = self;
        let mut last_log = None;
        let mut steps = Vec::new();
        let result = (|| {
            let git = Git::new(repository);
            let origin = git.run(&["remote", "get-url", "origin"])?;
            ensure!(
                Path::new(&origin).is_absolute() && Path::new(&origin).is_dir(),
                "local Ticket source requires a local origin directory"
            );
            let reports = output.join("security-reviews");
            fs::create_dir_all(&reports)?;
            let sandbox = sandbox.map(|sandbox| sandbox.with_writable_directory(&reports));
            // Sample before any session. The Security review diffs against this
            // commit, not against whatever the base ref names afterwards.
            let commit = git.run(&["rev-parse", &inputs.base])?;
            let source = Local {
                choice: choice.clone(),
                repository: repository.to_path_buf(),
                issue_text: read_regular_issue(repository)?,
                issue: IssueUrl::parse(&inputs.issue_url)?,
                base: inputs.base.clone(),
                base_commit: commit.clone(),
                branch: inputs.branch.clone(),
                output: output.to_path_buf(),
                sandbox,
                last_log: Mutex::default(),
                steps: Mutex::default(),
            };
            source.ensure_actionable()?;
            skills::exclude(&git, &format!("/{}", prompt::ISSUE_FILE))?;
            file.security_review = true;
            // The local Ticket source also guards publication during execution.
            let publishing = file
                .retain_trial_prefix()
                .context("Ticket Process has no publishing Step")?;
            let prepared = prepare_from(
                &diagnostic_path,
                &UserConfig::load()?,
                &Asked {
                    harness: Some(choice.harness),
                    model_and_effort: harness::ModelAndEffort {
                        model: choice.model.clone(),
                        effort: choice.effort.clone(),
                    },
                },
                file,
                Some(source.issue.clone()),
                Utc::now(),
                WorktreeSource {
                    ticket: TicketSource::Local(Box::new(source)),
                    git: &git,
                    commit: &commit,
                    issue_checkout: Some(repository),
                    base: &inputs.base,
                },
            )?;
            let result = execute_steps(&requested_process, &prepared);
            if let TicketSource::Local(local) = &prepared.source {
                last_log = local.last_log.lock().expect("local session log").clone();
                steps = std::mem::take(&mut *local.steps.lock().expect("local Steps"));
            }
            if result.is_ok() {
                progress::step(format!("stopped before publishing Step {publishing}"));
            }
            result.map(StepOutcome::into_text)
        })();
        (result, last_log, steps)
    }

    /// Capture all declared Step choices and referenced skills without probes.
    pub(crate) fn into_arm_inputs(self, choice: &Choice) -> Result<ArmInputs> {
        let command = CommandChoice {
            choice: choice.clone(),
            sources: Sources {
                harness: Source::Command,
                model: Source::Command,
                effort: Source::Command,
            },
        };
        let steps = self
            .file
            .steps
            .iter()
            .map(|step| (step.name.clone(), command.step(step).0))
            .collect();
        let skills = self
            .file
            .steps
            .iter()
            .filter_map(|step| match &step.kind {
                DraftKind::Skill { skill, .. } => Some(skill.clone()),
                DraftKind::ReviewAndAddress { .. }
                | DraftKind::Command { .. }
                | DraftKind::Implement { .. }
                | DraftKind::ArchitectureReview { .. }
                | DraftKind::SpecReview { .. }
                | DraftKind::SecurityReview { .. }
                | DraftKind::SecurityAudit { .. }
                | DraftKind::ReproduceFindings { .. }
                | DraftKind::Delivery { .. }
                | DraftKind::SelfMerge { .. }
                | DraftKind::RunPublishedIssue { .. }
                | DraftKind::LandTickets { .. }
                | DraftKind::FixFindings { .. }
                | DraftKind::CloseFindings { .. } => None,
            })
            .collect();
        Ok(ArmInputs {
            file_stem: self
                .diagnostic_path
                .file_stem()
                .and_then(|name| name.to_str())
                .context("Process name must be UTF-8")?
                .into(),
            text: self.text,
            steps,
            skills,
        })
    }
}

fn validate_trial_prefix(process: &str, file: &ProcessFile) -> Result<()> {
    ensure!(
        file.worktrees
            .iter()
            .any(|w| w.kind == WorktreeKind::IssueBranch),
        "Process {process} requires GitHub before its first publishing Step: no Issue-branch worktree"
    );
    let prefix = file.trial_prefix();
    for step in prefix.unwrap_or(&file.steps) {
        ensure!(
            matches!(
                step.kind,
                DraftKind::Implement { .. }
                    | DraftKind::SecurityReview { .. }
                    | DraftKind::Skill { .. }
                    | DraftKind::Command { .. }
            ),
            "Process {process} Step {} requires GitHub before its first publishing Step",
            step.name
        );
    }
    ensure!(prefix.is_some(), "Process {process} has no publishing Step");
    Ok(())
}

impl TicketSource {
    pub(super) fn command(
        &self,
        worktree: &Path,
        command: &str,
        results: StepResultPaths<'_>,
        input: Option<CommandInput<'_>>,
    ) -> Result<String> {
        let sandbox = match self {
            Self::Local(local) => local
                .sandbox
                .clone()
                .map(|launch| launch.with_writable_directory(worktree)),
            Self::Factory => None,
        };
        run_command(worktree, command, results, input, sandbox.as_ref())
    }

    pub(super) fn record_step(
        &self,
        step: &ResolvedStep,
        began_at: DateTime<Utc>,
        elapsed: Duration,
        result: &Result<String>,
    ) -> Result<()> {
        if let Self::Local(local) = self {
            let mut steps = local.steps.lock().expect("local Steps");
            steps.push(crate::trial::Step {
                name: step.name.clone(),
                outcome: if result.is_ok() {
                    crate::trial::Outcome::Succeeded
                } else if result
                    .as_ref()
                    .is_err_and(|e| e.is::<crate::trial::StoppedToAsk>())
                {
                    crate::trial::Outcome::StoppedToAsk
                } else {
                    crate::trial::Outcome::Failed
                },
                started_at: began_at.to_rfc3339(),
                ended_at: Utc::now().to_rfc3339(),
                elapsed_ms: elapsed.as_millis(),
            });
            let mut saved = tempfile::NamedTempFile::new_in(&local.output)?;
            serde_json::to_writer(&mut saved, &*steps)?;
            saved.persist(local.output.join("steps.json"))?;
        }
        Ok(())
    }
}

/// The supplied issue file, read without following a symlink. A repository
/// can point that path at a file outside the checkout; the session must not
/// receive that file's contents.
fn read_regular_issue(repository: &Path) -> Result<String> {
    let path = repository.join(prompt::ISSUE_FILE);
    if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        bail!("local Ticket source refuses a symlinked issue file");
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("could not read {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "local Ticket source requires a regular issue file"
    );
    let mut text = String::new();
    file.read_to_string(&mut text)
        .with_context(|| format!("could not read {}", path.display()))?;
    Ok(text)
}

/// Put the sampled issue text back without following a symlink planted by an
/// earlier sandboxed session. Following one would write outside the repository.
fn restore_issue_file(repository: &Path, text: &str) -> Result<()> {
    let path = repository.join(prompt::ISSUE_FILE);
    if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        fs::remove_file(&path)
            .with_context(|| format!("could not remove symlinked {}", path.display()))?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("could not write {}", path.display()))?;
    file.write_all(text.as_bytes())
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

/// Ends the Claim on drop unless the run removed it or ended it already.
struct HeldClaim<'a> {
    claim: Option<Claim<'a>>,
}

impl HeldClaim<'_> {
    fn remove(&mut self) {
        if let Some(claim) = self.claim.take() {
            claim.remove();
        }
    }

    fn end(&mut self, ending: claim::Ending, comment: Option<String>) {
        if let Some(claim) = self.claim.take() {
            claim.end(ending, comment);
        }
    }

    /// End the Claim as failed by `error` before any Step ran on `selection`'s
    /// Issue branch, with its Recovery comment if the ending owes one, and
    /// hand `error` on.
    fn fail(&mut self, selection: &Selection, error: anyhow::Error) -> anyhow::Error {
        self.end(
            claim::Ending::failed(&error),
            Some(before_steps_comment(selection, &error)),
        );
        error
    }
}

/// The Recovery comment for a run on `selection`'s Issue branch that failed
/// with `error` before its Steps left a Failed run: it names the Issue branch,
/// and the pull request a Continuation continues.
fn before_steps_comment(selection: &Selection, error: &anyhow::Error) -> String {
    let pr_url = match selection {
        Selection::Continuation { pr, .. } => pr.as_ref().map(|pr| pr.url.as_str()),
        Selection::Fresh { .. } => None,
    };
    recovery::comment(
        None,
        Some(selection.branch()),
        &recovery::cause(error),
        pr_url,
        crate::host::name().as_deref(),
    )
}

impl Drop for HeldClaim<'_> {
    fn drop(&mut self) {
        self.end(claim::Ending::Failed, None);
    }
}

pub(super) fn run_issue_branch(
    command: &ProcessRun,
    config: &UserConfig,
    path: &Path,
    file: ProcessFile,
    issue: IssueUrl,
    started: DateTime<Utc>,
    mut notification: RunNotification,
) -> Result<String> {
    let name = &command.name;
    let base_branch = match launch::checked_out_base() {
        Ok(base) => base,
        Err(error) => return Err(failed_before_steps(notification, error)),
    };
    let launch_git = match std::env::current_dir() {
        Ok(dir) => Git::new(dir),
        Err(error) => return Err(failed_before_steps(notification, error.into())),
    };
    let selection = match branch::select(
        &launch_git,
        &GitHub::new(),
        &issue,
        crate::worktree::Retry::OriginalCommand,
    ) {
        Ok(selection) => selection,
        Err(error) => return Err(failed_before_steps(notification, error)),
    };
    let base = selection
        .pr_base(None, Some(base_branch.name()), |line| progress::step(&line))
        .unwrap_or(base_branch.name())
        .to_string();
    let on_origin = matches!(selection, Selection::Continuation { .. });
    let branch = selection.branch().to_string();
    let made = match claim::make(
        crate::trust::IssueAuthor::repository(&issue),
        &launch_git,
        &branch,
    ) {
        Ok(claim) => claim,
        Err(error) => return Err(failed_before_steps(notification, error)),
    };
    let mut claim = HeldClaim { claim: Some(made) };
    let checkout = match &selection {
        Selection::Fresh { .. } => Worktree::create_fresh(&launch_git, &issue.repo, &branch, &base),
        Selection::Continuation { .. } => {
            Worktree::continue_existing(&launch_git, &issue.repo, &branch, &base)
        }
    };
    let checkout = match checkout {
        Ok(checkout) => checkout,
        Err(error) => {
            return Err(failed_before_steps(
                notification,
                claim.fail(&selection, error),
            ));
        }
    };
    let commit = if base == base_branch.name() {
        base_branch.origin_commit().to_string()
    } else {
        match launch_git.run(&["rev-parse", &format!("origin/{base}")]) {
            Ok(commit) => commit,
            Err(error) => {
                return Err(failed_before_steps(
                    notification,
                    claim.fail(&selection, error),
                ));
            }
        }
    };
    let prepared = match prepare_from(
        path,
        config,
        &command.asked,
        file,
        Some(issue.clone()),
        started,
        WorktreeSource {
            ticket: source::TicketSource::Factory,
            git: &launch_git,
            commit: &commit,
            issue_checkout: Some(checkout.path()),
            base: &base,
        },
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            return Err(failed_before_steps(
                notification,
                claim.fail(&selection, error),
            ));
        }
    };
    if let Err(error) = refuse_unstartable(&prepared) {
        return Err(failed_before_steps(
            notification,
            claim.fail(&selection, error),
        ));
    }
    let repo = match launch::repo() {
        Ok(repo) => repo,
        Err(error) => {
            return Err(failed_before_steps(
                notification,
                claim.fail(&selection, error),
            ));
        }
    };
    let mut held = Some(checkout);
    // Recording began before preflight GitHub reads. The Command record
    // stays the Process; the Session traces are named for the issue.
    if let Some(made) = &mut claim.claim {
        made.capture_private_reports();
    }
    let logs = session::Logs::of_run(&issue);
    let mut base_fix = BaseFix::new(None, BaseFixAsk::Forbid);
    logs::started(Work::Process { repo: &repo, name }, &prepared.choice);
    notification.built_with(&prepared.choice);
    let delivered;
    let merged;
    let result = {
        let mut issue_run = IssueRun {
            checkout: &mut held,
            issue: &issue,
            branch: &branch,
            base: &base,
            scope: prompt::TicketScope::Standard,
            on_origin,
            selection: &selection,
            logs: &logs,
            base_fix: &mut base_fix,
            process: name,
            delivered: false,
            merged: false,
            pull_request: PullRequest::for_selection(&issue, &selection, &base, GitHub::new()),
            reviews: Vec::new(),
            spec_tickets: None,
            child_asks: ChildAsks {
                sign_off_hold: config.sign_off_hold(&repo).cloned(),
                self_merge_check: prepared.run_flags.merge_check_for(&repo, config).cloned(),
                ..ChildAsks::default()
            },
            failure: None,
        };
        let result = execute_issue_steps(name, &prepared, &mut issue_run);
        delivered = issue_run.delivered;
        merged = issue_run.merged;
        prepared
            .completed
            .lock()
            .expect("completed Runs")
            .failed_run = issue_run.failure.take();
        result
    };
    let ending = result.as_ref().ok().and_then(StepOutcome::ending);
    let not_reproduced = matches!(ending, Some(EarlyEnding::NotReproduced { .. }));
    // An Architecture review that ends before Delivery did not publish the
    // Issue branch. Release the Claim, as a run that published nothing does,
    // instead of removing it the way a finished Delivery does.
    let ended_before_delivery =
        matches!(ending, Some(EarlyEnding::ArchitectureReview { .. })) && !delivered;
    // A land-tickets Step whose Spec only waits ends the Claim as a waiting
    // Spec run does, matching its comment.
    let completed = prepared.completed.lock().expect("completed Runs");
    let (comment, failed_ending) = match (&completed.failed_run, &result) {
        (Some(failed), _) if failed.waiting() => {
            (Some(failed.comment(Some(&branch))), claim::Ending::Waiting)
        }
        (Some(failed), result) => {
            let cause = match result {
                Err(error) => failure_cause(&failed.error, error),
                Ok(_) => &failed.error,
            };
            (
                Some(failed.comment_with_cause(Some(&branch), cause)),
                claim::Ending::failed(cause),
            )
        }
        (None, Err(error)) => (
            Some(before_steps_comment(&selection, error)),
            claim::Ending::failed(error),
        ),
        (None, Ok(_)) => (None, claim::Ending::Failed),
    };
    drop(completed);
    if not_reproduced {
        claim.end(claim::Ending::NotReproduced, None);
    } else if delivered && merged && result.is_ok() {
        // A Self-merge that merged ends the Claim as a Ticket run's does:
        // only once the issue is closed, so a closing that failed stays
        // visible.
        claim.end(claim::Ending::Reached(Goal::Merged), None);
    } else if (delivered || (!prepared.spec_branch && result.is_ok())) && !ended_before_delivery {
        claim.remove();
    } else if result.is_ok() {
        claim.end(claim::Ending::BeforeDelivery, None);
    } else {
        claim.end(failed_ending, comment);
    }
    // Earlier task descriptions belong in the Command diagnostic, after
    // constructing the public Recovery comment from the failure cause.
    let result = with_killed_step_work(&prepared, result);
    let ending = ProcessEnding::of(result.as_ref());
    let completed = std::mem::take(&mut *prepared.completed.lock().expect("completed Runs"));
    drop(prepared);
    drop(held);
    if result.is_ok()
        && let Some(delivered) = completed.last_delivery()
        && let Some(hold) = delivered.review_hold()
    {
        let line = crate::run_ending::held_ready(delivered.url(), hold);
        progress::step(&line);
        logs::ended(&line);
        logs::complete_held(delivered.url(), hold);
    } else {
        logs::ended(ending.outcome());
        logs::complete(
            if not_reproduced {
                "bug not reproduced"
            } else {
                ending.outcome()
            },
            ending.command_cause().as_deref(),
        );
    }
    notify(notification, &completed, &ending);
    result.map(StepOutcome::into_text)
}

pub(super) fn run_security_review(
    prepared: &Prepared,
    step: &ResolvedStep,
    index: usize,
    issue_run: &mut IssueRun<'_>,
) -> Result<String> {
    if !prepared.security_review {
        let skipped = "Security review skipped: not requested";
        progress::step(skipped);
        return Ok(skipped.to_string());
    }
    let checkout = issue_run
        .checkout
        .as_ref()
        .context("the Issue-branch worktree is gone")?;
    let author = prepared
        .issue_author()
        .context("Security review needs an issue")?;
    let before_each = || prepare_for_session(author, prepared.started, checkout.path());
    let text = prompt::security_review(
        issue_run.issue,
        issue_run.base,
        issue_run.branch,
        issue_run.scope,
    );
    let mut logs = session::Logs::of_process_review(&issue_run.issue.repo(), index + 1);
    if let Some(identity) = &prepared.dispatched {
        logs = logs.for_child(issue_run.issue, identity.clone());
    }
    let (review, log) = session::Sessions::checked_within(
        &logs,
        checkout.path(),
        &step.choice,
        None,
        step.review_default.as_ref(),
        &before_each,
        |sessions| {
            let review = crate::security::review::step::Step {
                sessions,
                worktree: checkout,
                issue: issue_run.issue,
                base: issue_run.base,
            }
            .run(&mut issue_run.pull_request, &text);
            retain_killed_work(&prepared.killed_work, index + 1, sessions);
            review
        },
    );
    let review = match review {
        Ok(review) => review,
        Err(error) if error.is::<delivery::UntrustedEdit>() => return Err(error),
        Err(error) => crate::security::review::Outcome::of(Err(error), log)?,
    };
    let entry = review.entry();
    issue_run.reviews.push(review);
    issue_run.pull_request.security_reviewed(
        issue_run
            .reviews
            .iter()
            .map(crate::security::review::Outcome::unaddressed_count)
            .sum(),
    );
    Ok(entry)
}

/// Check the issue, then write it into the worktree for the session about
/// to start. An untrusted edit fails the Step instead of starting it.
pub(super) fn prepare_for_session(
    author: crate::trust::IssueAuthor<'_>,
    started: DateTime<Utc>,
    worktree: &Path,
) -> Result<()> {
    delivery::no_untrusted_edit_since(author, started, "Process")?;
    delivery::hand_over_issue(author, worktree)
}

pub(super) fn run_implement(
    run: &StepRun<'_>,
    worktree: &Path,
    step: &ResolvedStep,
) -> Result<StepOutcome> {
    let issue = run.issue.context("implement needs an issue")?;
    let checkout = run
        .checkout
        .filter(|_| run.issue_branch)
        .context("implement needs an Issue-branch worktree")?;
    let selection = run.selection.context("implement needs an Issue branch")?;
    let labels = GitHub::new().issue_labels(issue)?;
    let opening = crate::implement::prepare(
        issue,
        run.base,
        checkout,
        crate::implement::opening(issue, run.base, selection, run.scope),
        Some(&labels),
    )?;
    let mut pr = PullRequest::new(issue, checkout.branch(), run.base, GitHub::new());
    run_session_step(run, worktree, step, |sessions, index| {
        let completed = crate::implement::run(issue, &opening, |prompt, continuation| {
            let mut continue_with = |committed: bool| {
                crate::implement::continue_with(continuation, committed, run.base, &mut pr)
            };
            let message = sessions.run_implementation(
                session::Kind::ProcessStep(index),
                prompt,
                Some(&mut continue_with),
            )?;
            pr.ensure_actionable(false)?;
            Ok(message)
        })?;
        match completed {
            crate::implement::Completed::Implemented(message) => {
                Ok(StepOutcome::Text(message.unwrap_or_default()))
            }
            crate::implement::Completed::NotReproduced(comment_url) => {
                crate::implement::confirm_needs_info(&GitHub::new().issue_labels(issue)?)?;
                Ok(StepOutcome::Ended(EarlyEnding::NotReproduced {
                    comment_url,
                }))
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trial_executes_the_process_it_admitted() {
        if crate::test_support::ran_in_isolated_child(|root, command| {
            command
                .env("HOME", root)
                .env_remove("THIRDSHIFT_TRIAL_HOME");
        }) {
            return;
        }
        let repository = crate::test_support::scratch_worktree();
        let origin = crate::test_support::scratch_worktree();
        let git = Git::new(repository.path());
        git.run(&[
            "-c",
            "user.name=Eval",
            "-c",
            "user.email=eval@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "Base",
        ])
        .unwrap();
        git.run(&["branch", "trial-base"]).unwrap();
        git.run(&["checkout", "-b", "issue-7"]).unwrap();
        git.run(&["remote", "add", "origin", origin.path().to_str().unwrap()])
            .unwrap();
        fs::write(
            repository.path().join(prompt::ISSUE_FILE),
            "Fixture Ticket\n",
        )
        .unwrap();
        let artifacts = tempfile::tempdir().unwrap();
        let inputs = crate::trial::Inputs {
            issue_url: "https://github.com/acme/widgets/issues/7".into(),
            base: "trial-base".into(),
            branch: "issue-7".into(),
            pr_url: String::new(),
        };
        let choice = Choice {
            harness: Harness::Claude,
            model: None,
            effort: None,
            chosen_by: harness::ChosenBy::Command,
        };
        let path = artifacts.path().join("candidate.toml");
        let definition = |step, publisher, result| {
            format!(
                r#"version = 1
description = "Fixture Process"
[worktrees.ticket]
kind = "issue-branch"
[[steps]]
name = "{step}"
command = "echo {result}"
worktree = "ticket"
[[steps]]
name = "{publisher}"
catalogue = "delivery"
worktree = "ticket"
"#
            )
        };
        let admit = || TrialProcess::admit(path.to_str().unwrap(), None).unwrap();
        fs::write(&path, definition("original", "publish-original", "before")).unwrap();
        let original = admit();
        fs::write(
            &path,
            definition("replacement", "publish-replacement", "after"),
        )
        .unwrap();
        let output = artifacts.path().join("first");
        let (ended, _, steps) =
            original.execute(repository.path(), &inputs, &choice, &output, None);
        assert_eq!(ended.unwrap(), "before\n");
        assert_eq!(
            steps
                .iter()
                .map(|step| step.name.as_str())
                .collect::<Vec<_>>(),
            ["original"]
        );

        let replacement = admit();
        fs::remove_file(&path).unwrap();
        let output = artifacts.path().join("second");
        let (ended, _, steps) =
            replacement.execute(repository.path(), &inputs, &choice, &output, None);
        assert_eq!(ended.unwrap(), "after\n");
        assert_eq!(
            steps
                .iter()
                .map(|step| step.name.as_str())
                .collect::<Vec<_>>(),
            ["replacement"]
        );
    }

    #[test]
    fn local_source_refuses_publishing_steps() {
        for (kind, name) in [
            (StepKind::Delivery, "delivery"),
            (StepKind::SelfMerge, "self-merge"),
        ] {
            let error = Local::allow_step(&kind).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("local Ticket source refuses publishing Step {name}")
            );
        }
    }
}
