//! Pull-request Processes share eligibility, captured-head checkout, session
//! execution and comment delivery. Recommend-only never publishes branch work.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

use super::*;
use crate::args::ReviewArgs;
use crate::github::review::ReviewPullRequest;
use crate::review::{Mode, PullRequestUrl, Reservation};

mod admission;
mod conflicts;
mod delivery;
mod self_merge;

pub(crate) fn run(command: ReviewArgs) -> Result<String> {
    let (pr, reservation, required_check) = match command.target {
        crate::review::Target::PullRequest(pr) => (pr, None, None),
        crate::review::Target::Author(author) => {
            interrupt::install()?;
            let config = UserConfig::load()?;
            let launch = Git::new(std::env::current_dir()?);
            let repo =
                crate::issue::Repo::of_origin(&launch.run(&["config", "remote.origin.url"])?)
                    .context("review --author needs a GitHub origin")?;
            let required_check = command.flags.required_merge_check(&repo, &config)?.cloned();
            logs::begin(Begin::ReviewRun { pass: true });
            logs::configured(&config);
            logs::pass_fired(&repo);
            let skip = |reason: &dyn std::fmt::Display| {
                logs::skipped(logs::Pass::Review, &repo, reason);
                progress::step(reason);
                String::new()
            };
            let harness = command.flags.harness(&config);
            if let Some(skipped) =
                command_limit::early_skip(&repo, config.command_limit, &harness, false)
            {
                return Ok(skip(&skipped));
            }
            if let Some(running) = command_limit::hold_pass(
                &repo,
                config.command_limit,
                command_limit::Sharing::UpToTheLimit,
            )? {
                return Ok(skip(&running));
            }
            crate::reservation::recover(&launch, &repo);
            let github = GitHub::new();
            let mut selected = None;
            for listed in github.waiting_review_pull_requests(&repo, &author, None)? {
                let pr = &listed.pr;
                if !admission::eligible(&launch, &github, pr)? {
                    continue;
                }
                if let Some(held) = Reservation::take(&launch, &github, pr)?
                    && github
                        .waiting_review_pull_requests(&repo, &author, Some(pr.issue.number))?
                        .iter()
                        .any(|candidate| candidate.pr == *pr)
                    && admission::eligible(&launch, &github, pr)?
                    && conflicts::eligible(&launch, &github, pr, &command.flags, &config)?
                {
                    selected = Some((listed.pr, Some((held, listed.body))));
                    break;
                }
            }
            let Some((pr, reservation)) = selected else {
                let reason = format!("no waiting pull request by {author} on {}", repo.slug());
                return Ok(skip(&reason));
            };
            (pr, reservation, required_check)
        }
    };
    ReviewProcess::built_in()?.execute(
        &pr,
        &command.flags,
        command.mode,
        false,
        reservation,
        required_check.as_ref(),
    )
}

pub(super) fn custom(command: &ProcessRun, checking: bool) -> Result<String> {
    ensure!(
        command.issue.is_none(),
        "a Process takes an issue or a pull request, not both"
    );
    ensure!(
        command.security_fix.is_none() && command.security_close.is_none() && !command.plan_only,
        "security-fix, security-close and plan-only flags do not apply to pull-request Processes"
    );
    let process = if checking && command.name == "review-run" {
        ReviewProcess::built_in()?
    } else {
        let (path, file, identity) = load(&command.name)?;
        ensure!(
            has_pull_request(&file),
            "{} needs a pull-request worktree to take a pull request",
            path.display()
        );
        ReviewProcess {
            name: command.name.clone(),
            path,
            file,
            identity,
            built_in: false,
        }
    };
    process.execute(
        command
            .pull_request
            .as_ref()
            .context("pull-request input is required")?,
        &Flags {
            harness: command.asked.clone(),
            email: command.email.clone(),
            security_review: command.security_review,
            goal: command.goal,
            self_merge_check: command.self_merge_check,
            ..Flags::default()
        },
        Mode::Address,
        checking,
        None,
        None,
    )
}

struct ReviewProcess {
    name: String,
    path: PathBuf,
    file: ProcessFile,
    identity: Identity,
    built_in: bool,
}

impl ReviewProcess {
    fn built_in() -> Result<Self> {
        let file = load_inherited_builtin("review-run")?;
        ensure!(
            file.steps.len() == 4
                && matches!(file.steps[0].kind, DraftKind::ReviewAndAddress { .. })
                && matches!(file.steps[1].kind, DraftKind::SecurityReview { .. })
                && matches!(file.steps[2].kind, DraftKind::Delivery { .. })
                && matches!(file.steps[3].kind, DraftKind::SelfMerge { .. }),
            "review-run needs review-and-address, security-review, delivery and self-merge"
        );
        Ok(Self {
            name: "review-run".into(),
            path: "processes/review-run.toml".into(),
            file,
            identity: Identity::built_in("review-run", "Review run"),
            built_in: true,
        })
    }

    fn execute(
        &self,
        pr: &PullRequestUrl,
        flags: &Flags,
        mode: Mode,
        checking: bool,
        reservation: Option<(Reservation, String)>,
        required_check: Option<&crate::self_merge_check::Check>,
    ) -> Result<String> {
        interrupt::install()?;
        let config = UserConfig::load()?;
        // A recommend-only review changes nothing, so the machine's default
        // cannot make it merge; only an explicit merge word is refused.
        let goal = Goal::from_flag(flags.goal, config.review.merge && mode == Mode::Address);
        ensure!(
            mode != Mode::RecommendOnly || goal != Goal::Merged,
            "--recommend-only cannot be combined with merge"
        );
        // Freeze the effective choice for Recovery, even if config changes.
        let flags = &Flags {
            goal: Some(goal),
            ..flags.clone()
        };
        let security_review = mode == Mode::Address && flags.security_review(&config);
        let launch = Git::new(std::env::current_dir()?);
        let origin = launch.run(&["config", "remote.origin.url"])?;
        ensure!(
            pr.issue.matches_origin(&origin),
            "origin mismatch: {} is not in {origin}",
            pr.url
        );
        let repo = pr.issue.repo();
        let check = match required_check {
            Some(check) => Some(check),
            None => flags
                .required_merge_check(&repo, &config)?
                .or_else(|| flags.merge_check_for(&repo, &config)),
        };
        let mut command = CommandChoice::of(&flags.harness, &config);
        if checking {
            let snapshot = GitHub::new().review_pull_request(pr)?;
            launch.fetch(&[
                &snapshot.branch,
                &snapshot.base,
                &snapshot.head,
                &snapshot.base_head,
            ])?;
            // Inspection holds no PR Reservation and must never adopt a live
            // Review checkout. Resolve the plan in isolated detached scratch.
            let checkout = SkillWorktree::at(&launch, &snapshot.head)?;
            let steps = self.resolve(checkout.path(), &mut command, security_review, &config)?;
            return Ok(steps
                .iter()
                .map(|step| {
                    format!(
                        "{}; {}; harness: {} ({}), model: {} ({}), effort: {} ({})\n",
                        step_plan(step, true),
                        step.choice,
                        step.choice.harness.name(),
                        step.sources.harness,
                        step.choice.model.as_deref().unwrap_or("default"),
                        step.sources.model,
                        step.choice.effort.as_deref().unwrap_or("default"),
                        step.sources.effort
                    )
                })
                .collect());
        }
        let mut notification = RunNotification::new(
            flags.notification(&config),
            &config.email,
            if self.built_in {
                About::ReviewRun
            } else {
                About::Process { name: &self.name }
            },
        )?;
        if reservation.is_none() {
            logs::begin(if self.built_in {
                Begin::ReviewRun { pass: false }
            } else {
                Begin::Process {
                    name: &self.name,
                    pass: false,
                }
            });
            logs::configured(&config);
        }
        logs::process_loaded(self.identity.clone());
        if reservation.is_none() {
            command_limit::hold_slot(&repo);
        }
        logs::started(
            if self.built_in {
                Work::ReviewRun(&repo)
            } else {
                Work::Process {
                    repo: &repo,
                    name: &self.name,
                }
            },
            &command.choice,
        );
        let retry = crate::args::review_retry(&pr.url, flags);
        // Only a merge request has a Continuation for its Self-merge.
        let resumable = mode == Mode::Address && self.built_in && goal == Goal::Merged;
        if resumable {
            logs::resumable(&retry);
        }
        let mut last_log = None;
        let mut delivered = false;
        let mut merged = false;
        let mut sign_off_hold = None;
        let mut review_hold = None;
        let mut recovery = None;
        let pass = reservation.is_some();
        let run_started = Utc::now() - crate::run::STARTED_MARGIN;
        let result = (|| {
            let github = GitHub::new();
            // Validate before reserving, so an ineligible explicit PR changes
            // no label. Capture again after reservation for the actual run.
            let initial = github.review_pull_request(pr)?;
            notification.pull_request(pr, &initial.title);
            let (_reservation, start_body) = match reservation {
                Some((held, body)) => (held, body),
                None => (
                    Reservation::take(&launch, &github, pr)?
                        .context("pull request is already reserved or labelled in-progress")?,
                    initial.body,
                ),
            };
            let snapshot = github.review_pull_request(pr)?;
            notification.pull_request(pr, &snapshot.title);
            logs::issue_branch(Some(&snapshot.branch));
            logs::pull_request(&pr.url);
            logs::pull_request_title(Some(snapshot.title.clone()));
            progress::step(format_args!("working on pull request {}", pr.url));
            launch.fetch(&[
                &snapshot.branch,
                &snapshot.base,
                &snapshot.head,
                &snapshot.base_head,
            ])?;
            let mut checkout =
                SkillWorktree::on_pull_request(&launch, &snapshot.branch, &snapshot.head)?;
            if mode == Mode::RecommendOnly {
                checkout.restart_recommendation(&snapshot.head)?;
            }
            let steps = self.resolve(checkout.path(), &mut command, security_review, &config)?;
            notification.built_with(&command.choice);
            let run_name = if self.built_in {
                "Review run"
            } else {
                "Process"
            };
            let git = Git::new(checkout.path());
            let closing_issues =
                crate::delivery::ClosingIssues::new(pr.clone(), run_started, run_name);
            let guard = Guard {
                github: &github,
                pr,
                closing_issues: &closing_issues,
            };
            // Since-start edits fail first, before the issue text is read.
            let linked = github.closing_issues(pr)?;
            guard.check_known_issues(&linked)?;
            let input = github.review_input(pr, &snapshot)?;
            guard.check_known_issues(&input.closing_issues)?;
            skills::exclude(&git, "/.thirdshift-review-input.md")?;
            // The checked-out branch chooses this path. A symlink here would
            // send the packet write outside the worktree.
            write_review_input(
                &checkout.path().join(".thirdshift-review-input.md"),
                &input.markdown,
            )?;
            let results = step_results_dir(None)?;
            let mut earlier = Vec::new();
            let mut findings = None;
            let mut validation_head = None;
            let mut security_outcomes = Vec::new();
            let mut last = String::new();
            // Captured before any session. A session can read a private
            // Security report and delete it, and its final message is posted.
            let earlier_private_reports = crate::security::review::private_report_material(&repo);
            for (index, step) in steps.iter().enumerate() {
                crate::resources::wait()?;
                // Once the captured head has been reviewed, later Steps still
                // work on that checkout. A remote head move must reach Delivery
                // so it can post the findings while withholding the fixes.
                let reviewed = findings.is_some();
                let before_each = || {
                    if reviewed && mode == Mode::Address {
                        guard.compatible(&snapshot).map(|_| ())
                    } else {
                        guard.unchanged(&snapshot)
                    }
                };
                if mode == Mode::Address && matches!(step.kind, StepKind::Delivery) {
                    guard.compatible(&snapshot)?;
                } else if security_review || !matches!(step.kind, StepKind::SecurityReview) {
                    before_each()?;
                }
                let started = Instant::now();
                progress::step(format_args!(
                    "running step {} with {}",
                    step.name, step.choice
                ));
                let outcome = (|| {
                    Ok(match &step.kind {
                        StepKind::ReviewAndAddress | StepKind::Skill { .. } => {
                            let reviewing = matches!(step.kind, StepKind::ReviewAndAddress);
                            if reviewing {
                                if mode == Mode::Address && checkout.recovered() {
                                    ensure!(
                                        git.succeeds(&[
                                            "merge-base",
                                            "--is-ancestor",
                                            &snapshot.head,
                                            "HEAD"
                                        ])? && git.run(&["branch", "--show-current"])?
                                            == snapshot.branch
                                            && git
                                                .run(&[
                                                    "-c",
                                                    "core.hooksPath=/dev/null",
                                                    "-c",
                                                    "core.fsmonitor=false",
                                                    "status",
                                                    "--porcelain",
                                                    "--untracked-files=no",
                                                ])?
                                                .is_empty(),
                                        "recovered Review worktree changed before review"
                                    );
                                } else {
                                    unchanged_checkout(&git, &snapshot)?;
                                }
                            }
                            let text = if let StepKind::Skill { name, path } = &step.kind {
                                prompt::process_step(
                                    &self.name,
                                    &step.name,
                                    name,
                                    path,
                                    prompt::EarlierSteps {
                                        results: &earlier,
                                        first: index == 0,
                                    },
                                    None,
                                    prompt::ProcessWorktree::PullRequest {
                                        url: pr,
                                        base: &snapshot.base_head,
                                    },
                                )
                            } else {
                                prompt::pull_request_review(
                                    pr,
                                    &snapshot.base_head,
                                    mode,
                                    config.review.commands_for(&repo),
                                    prompt::EarlierSteps {
                                        results: &earlier,
                                        first: index == 0,
                                    },
                                )
                            };
                            let logs = session::Logs::of_process_review(&repo, index + 1);
                            let (result, log) = session::Sessions::checked_within(
                                &logs,
                                checkout.path(),
                                &step.choice,
                                None,
                                None,
                                &before_each,
                                |sessions| {
                                    sessions.run_to_final_message(
                                        if reviewing {
                                            session::Purpose::CodeReview
                                        } else {
                                            session::Purpose::Ordinary
                                        },
                                        if reviewing {
                                            session::Kind::CodeReview
                                        } else {
                                            session::Kind::ProcessStep(index + 1)
                                        },
                                        &text,
                                    )
                                },
                            );
                            last_log = log;
                            let message = result?;
                            guard.check_issues()?;
                            let mut message = message
                                .filter(|text| !text.trim().is_empty())
                                .context("session left no final report")?;
                            if reviewing {
                                validation_head = Some(git.run(&["rev-parse", "HEAD"])?);
                                // The validation section is not the only text
                                // Delivery posts. This report is posted too.
                                message = withhold_private(
                                    message,
                                    &[&earlier_private_reports],
                                    "Review report withheld: it included private Security review material.",
                                );
                                findings = Some(message.clone());
                            }
                            message
                        }
                        StepKind::Command(text) => {
                            let output = run_command(
                                checkout.path(),
                                text,
                                &results,
                                &results.join(format!("{}.txt", step.name)),
                                Some(CommandInput::PullRequest(&pr.url)),
                                None,
                            )?;
                            guard.check_issues()?;
                            output
                        }
                        StepKind::SecurityReview => {
                            if !security_review {
                                "Security review skipped: not requested".to_string()
                            } else {
                                let text = prompt::pull_request_security_review(
                                    pr,
                                    &snapshot.base,
                                    &snapshot.branch,
                                );
                                let logs = session::Logs::of_process_review(&repo, index + 1);
                                let (review, log) = session::Sessions::checked_within(
                                    &logs,
                                    checkout.path(),
                                    &step.choice,
                                    None,
                                    step.review_default.as_ref(),
                                    &before_each,
                                    |sessions| {
                                        crate::security::review::run_on_pull_request(
                                            sessions,
                                            &checkout,
                                            pr,
                                            &snapshot.base_head,
                                            &text,
                                        )
                                    },
                                );
                                last_log = log.clone();
                                let review = match review {
                                    Err(error)
                                        if crate::delivery::ClosingIssues::is_untrusted_closing_issue(
                                            &error,
                                        ) =>
                                    {
                                        return Err(error);
                                    }
                                    other => other,
                                };
                                guard.check_issues()?;
                                let outcome = crate::security::review::Outcome::of(review, log)?;
                                let entry = outcome.entry();
                                security_outcomes.push(outcome);
                                let current_private_reports =
                                    crate::security::review::private_report_material(&repo);
                                let entry = withhold_private(
                                    entry,
                                    &[&earlier_private_reports, &current_private_reports],
                                    "Security review results withheld: the report included private Security review material.",
                                );
                                let report = findings
                                    .as_mut()
                                    .context("Security review needs a review report")?;
                                report.push_str(&format!("\n\n### Security\n\n{entry}"));
                                entry
                            }
                        }
                        StepKind::Delivery => {
                            let head = git.run(&["rev-parse", "HEAD"])?;
                            if mode == Mode::Address
                                && validation_head.as_deref() != Some(head.as_str())
                            {
                                let text = prompt::pull_request_validation(
                                    pr,
                                    &head,
                                    config.review.commands_for(&repo),
                                );
                                let logs = session::Logs::of_process_review(&repo, index + 1);
                                let before_validation = || guard.compatible(&snapshot).map(|_| ());
                                // Captured before the session. It can read and
                                // then remove the report, and Delivery posts
                                // its final message. A prompt not to copy the
                                // report is not a boundary.
                                let private_reports =
                                    crate::security::review::private_report_material(&repo);
                                let (result, log) = session::Sessions::checked_within(
                                    &logs,
                                    checkout.path(),
                                    &step.choice,
                                    None,
                                    None,
                                    &before_validation,
                                    |sessions| {
                                        sessions.run_to_final_message(
                                            session::Purpose::Ordinary,
                                            session::Kind::ProcessStep(index + 1),
                                            &text,
                                        )
                                    },
                                );
                                last_log = log;
                                let validation = result?;
                                guard.check_issues()?;
                                let validation = validation
                                    .filter(|text| !text.trim().is_empty())
                                    .context("validation session left no final report")?;
                                ensure!(
                                    git.run(&["rev-parse", "HEAD"])? == head,
                                    "validation session changed the final Review run head"
                                );
                                let validation = withhold_private(
                                    validation,
                                    &[&earlier_private_reports, &private_reports],
                                    "Validation results withheld: the report included private Security review material.",
                                );
                                findings
                                    .as_mut()
                                    .context("delivery needs a review report")?
                                    .push_str(&format!(
                                        "\n\n### Final validation at {head}\n\n{validation}"
                                    ));
                            }
                            let findings = findings
                                .as_deref()
                                .context("delivery needs a review report")?;
                            let hold = delivery::Delivery {
                                git: &git,
                                github: &github,
                                pr,
                                snapshot: &snapshot,
                                mode,
                                merge: goal == Goal::Merged,
                                sign_off_hold: config.sign_off_hold(&repo),
                                input: &input,
                                guard,
                            }.run(findings, self.file.limits.repair_cap, |kind, failed, expected| {
                                let text = prompt::pull_request_ci_fix_repair(
                                    pr, &expected.base, &expected.branch, failed,
                                    config.review.commands_for(&repo),
                                );
                                let logs = session::Logs::of_process_review(&repo, index + 1);
                                let before_repair = || guard.unchanged(expected);
                                let private_reports = crate::security::review::private_report_material(&repo);
                                let (result, log) = session::Sessions::checked_within(
                                    &logs, checkout.path(), &step.choice, None, None,
                                    &before_repair,
                                    |sessions| sessions.run_to_final_message(session::Purpose::Ordinary, kind, &text),
                                );
                                last_log = log;
                                let entry = result?;
                                guard.check_issues()?;
                                let entry = entry
                                    .filter(|text| !text.trim().is_empty())
                                    .context("CI-fix Repair left no final report")?;
                                let current_private_reports = crate::security::review::private_report_material(&repo);
                                Ok(withhold_private(entry,
                                    &[&earlier_private_reports, &private_reports, &current_private_reports],
                                    "Repair results withheld: the report included private Security review material.",
                                ))
                            })?;
                            if let Some(hold) = hold {
                                progress::step(crate::run_ending::held_ready(&pr.url, &hold));
                                sign_off_hold = Some(crate::run::ReviewHold::SignOff(hold));
                            }
                            delivered = true;
                            pr.url.clone()
                        }
                        StepKind::SelfMerge => {
                            if goal != Goal::Merged || self.file.limits.forbid_self_merge {
                                "Self-merge skipped: not requested or forbidden by Process".into()
                            } else if sign_off_hold.is_some() {
                                pr.url.clone()
                            } else {
                                if let Some(hold) = security_outcomes
                                    .iter()
                                    .find_map(crate::security::review::Outcome::hold)
                                {
                                    return Err(hold.into());
                                }
                                let worktree = checkout.take_for_delivery(&snapshot.branch);
                                let logs = session::Logs::of_process_review(&repo, index + 1);
                                match (self_merge::SelfMerge {
                                    pr,
                                    snapshot: &snapshot,
                                    start_body: &start_body,
                                    check,
                                    closing_issues: &closing_issues,
                                    choice: &step.choice,
                                    logs: &logs,
                                    retry: &retry,
                                    limits: &self.file.limits,
                                    started: run_started,
                                })
                                .run(worktree)
                                {
                                    Ok(reached) => {
                                        last_log = reached.log.or(last_log.take());
                                        merged = reached.resolution.goal() == Some(Goal::Merged);
                                        if let crate::run::Resolution::Held { hold, .. } =
                                            reached.resolution
                                        {
                                            progress::step(crate::run_ending::held_ready(
                                                &pr.url, &hold,
                                            ));
                                            review_hold = Some(hold);
                                        }
                                        pr.url.clone()
                                    }
                                    Err(failed) => {
                                        last_log = failed.log.or(last_log.take());
                                        recovery = failed.recovery;
                                        return Err(failed.error);
                                    }
                                }
                            }
                        }
                        StepKind::Implement
                        | StepKind::ArchitectureReview
                        | StepKind::SpecReview
                        | StepKind::SecurityAudit
                        | StepKind::ReproduceFindings
                        | StepKind::RunPublishedIssue { .. }
                        | StepKind::LandTickets { .. }
                        | StepKind::FixFindings { .. }
                        | StepKind::CloseFindings => {
                            bail!("unsupported pull-request Step {}", step.name)
                        }
                    })
                })();
                finish_step(
                    step,
                    started.elapsed(),
                    outcome,
                    &results,
                    &mut earlier,
                    &mut last,
                )?;
            }
            if delivered {
                checkout.discard_validation_artifacts();
            }
            Ok(last)
        })();
        skills::remove_written();
        let held = result
            .as_ref()
            .err()
            .is_some_and(crate::failed_run::is_hold);
        let outcome = match &result {
            Ok(_) if merged => "merged",
            Ok(_) if delivered => "ready for review",
            Err(_) if held => "ready for review",
            Ok(_) => "succeeded",
            Err(error) => failure_outcome(error),
        };
        let account = Account {
            recovery: recovery.as_deref(),
            outcome,
            ended: match &result {
                Err(error) => Err(Cause::of(error)),
                Ok(_) => Ok(match &sign_off_hold {
                    Some(hold) => crate::run_ending::held_ready(&pr.url, hold),
                    None => format!("{outcome}: {}", pr.url),
                }),
            },
            interrupted: outcome == "interrupted",
            pr_url: Some(&pr.url),
            release_url: None,
            advice: &[],
            base_fix: None,
            log: last_log.as_deref(),
            merge_labels: &[],
            ticket_lines: &[],
            review: None,
            triage: None,
            failed_reproduction: None,
            review_hold: sign_off_hold.as_ref().or(review_hold.as_deref()),
            pre_audit_failure: None,
            security_findings: None,
            security_findings_waiting: false,
            security_fix: None,
            security_close: None,
            urls: vec![&pr.url],
        };
        logs::finished(&account);
        logs::ended(outcome);
        notification.finish(&account);
        if !pass && let Some(hold) = &review_hold {
            return Err(crate::failed_run::MergeHold {
                reason: hold.to_string(),
            }
            .into());
        }
        if result.is_err() && !held && resumable {
            progress::step(format_args!("Recovery: {retry}"));
        }
        if held && pass {
            if let Err(error) = &result {
                progress::step(format_args!("Self-merge held: {error:#}"));
            }
            Ok(pr.url.clone())
        } else {
            result
        }
    }

    fn resolve(
        &self,
        checkout: &Path,
        command: &mut CommandChoice,
        security_review: bool,
        config: &UserConfig,
    ) -> Result<Vec<ResolvedStep>> {
        let mut steps = self
            .file
            .steps
            .iter()
            .enumerate()
            .map(|(position, step)| resolve(&self.path, step, position, checkout, command))
            .collect::<Result<Vec<_>>>()?;
        command.check_steps(&mut steps);
        for step in &mut steps {
            if matches!(step.kind, StepKind::SecurityReview) {
                step.check_security_review(security_review, config);
            }
        }
        for step in &steps {
            if let Some(failure) = &step.start_failure {
                bail!("step {} cannot start: {failure}", step.name);
            }
        }
        Ok(steps)
    }
}

/// Session output is posted on the pull request. A prompt not to copy a
/// private Security report is not a boundary, so any stored report fragment
/// replaces the whole public text.
fn withhold_private(
    text: String,
    reports: &[&crate::security::review::PrivateReportMaterial],
    withheld: &str,
) -> String {
    if reports.iter().any(|report| report.exposes(&text)) {
        withheld.to_string()
    } else {
        text
    }
}

pub(crate) fn write_review_input(path: &Path, markdown: &str) -> Result<()> {
    let replacing = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!(
                "review input {} is a symlink; refusing to follow it",
                path.display()
            );
        }
        Ok(metadata) if metadata.is_file() => true,
        Ok(_) => bail!("review input {} is not a regular file", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("could not inspect review input {}", path.display()));
        }
    };
    let mut options = fs::OpenOptions::new();
    options
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    if replacing {
        options.truncate(true);
    } else {
        options.create_new(true).mode(0o600);
    }
    let mut file = options.open(path).with_context(|| {
        format!(
            "refusing to follow a symlink for the review input {}",
            path.display()
        )
    })?;
    file.write_all(markdown.as_bytes())?;
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct Guard<'a> {
    github: &'a GitHub,
    pr: &'a PullRequestUrl,
    closing_issues: &'a crate::delivery::ClosingIssues,
}

impl Guard<'_> {
    pub(super) fn check_issues(&self) -> Result<()> {
        self.closing_issues.check(self.github)
    }

    pub(super) fn check_known_issues(&self, issues: &[crate::issue::IssueUrl]) -> Result<()> {
        self.closing_issues.check_known(issues)
    }

    /// Ensure PR metadata, head commit, and linked closing issues are intact.
    pub(super) fn unchanged(&self, snapshot: &ReviewPullRequest) -> Result<()> {
        let current = self.compatible(snapshot)?;
        check_review_head(&snapshot.head, &current.head)
    }

    /// Delivery may report a moved head and the Base branch tip may advance,
    /// but never publish to changed branch names, an ineligible pull request,
    /// or after an untrusted closing-issue edit.
    pub(super) fn compatible(&self, snapshot: &ReviewPullRequest) -> Result<ReviewPullRequest> {
        let current = self.github.review_pull_request(self.pr)?;
        ensure!(
            current.base == snapshot.base,
            "pull request changed during Review run: base branch moved; expected {}, actual {}",
            snapshot.base,
            current.base,
        );
        ensure!(
            current.branch == snapshot.branch,
            "pull request changed during Review run: branch renamed; expected {}, actual {}",
            snapshot.branch,
            current.branch,
        );
        self.check_issues()?;
        Ok(current)
    }
}

fn check_review_head(expected: &str, actual: &str) -> Result<()> {
    ensure!(
        actual == expected,
        "pull request changed during Review run: head moved; expected {expected}, actual {actual}",
    );
    Ok(())
}

fn unchanged_checkout(git: &Git, snapshot: &ReviewPullRequest) -> Result<()> {
    ensure!(
        git.run(&["rev-parse", "HEAD"])? == snapshot.head
            && git.run(&["branch", "--show-current"])? == snapshot.branch
            && git
                .run(&["status", "--porcelain", "--untracked-files=no"])?
                .is_empty(),
        "recommend-only session changed the branch; no comment posted"
    );
    Ok(())
}

pub(super) fn has_pull_request(file: &ProcessFile) -> bool {
    file.worktrees
        .iter()
        .any(|worktree| worktree.kind == WorktreeKind::PullRequest)
}

pub(super) fn validate(path: &Path, file: &ProcessFile) -> Result<()> {
    if !has_pull_request(file) {
        if let Some(line) = file.steps.iter().find_map(|step| {
            if let DraftKind::ReviewAndAddress { line } = step.kind {
                Some(line)
            } else {
                None
            }
        }) {
            return Err(rule(
                path,
                line,
                "review-and-address",
                "review-and-address needs a pull-request worktree",
            ));
        }
        return Ok(());
    }
    ensure!(
        file.worktrees.len() == 1,
        "{}: a pull-request Process needs exactly one pull-request worktree",
        path.display()
    );
    let worktree = &file.worktrees[0].name;
    let mut reviewed = false;
    for (index, step) in file.steps.iter().enumerate() {
        let reason = if step.worktree.as_ref().map(|(name, _)| name) != Some(worktree)
            || step.optional
            || step.parallel.is_some()
            || step.process.is_some()
        {
            Some(
                "pull-request Steps must use the pull-request worktree, be required and sequential, and cannot dispatch a child Process",
            )
        } else {
            match step.kind {
                DraftKind::ReviewAndAddress { .. } if !reviewed => {
                    reviewed = true;
                    None
                }
                DraftKind::SecurityReview { .. }
                    if reviewed
                        && file.steps[index + 1..].iter().all(|later| {
                            matches!(
                                later.kind,
                                DraftKind::SecurityReview { .. }
                                    | DraftKind::Delivery { .. }
                                    | DraftKind::SelfMerge { .. }
                            )
                        }) =>
                {
                    None
                }
                DraftKind::Skill { .. } | DraftKind::Command { .. } => None,
                DraftKind::Delivery { .. }
                    if reviewed
                        && (index + 1 == file.steps.len()
                            || (index + 2 == file.steps.len()
                                && matches!(
                                    file.steps[index + 1].kind,
                                    DraftKind::SelfMerge { .. }
                                ))) =>
                {
                    None
                }
                DraftKind::SelfMerge { .. }
                    if index > 0
                        && index + 1 == file.steps.len()
                        && matches!(file.steps[index - 1].kind, DraftKind::Delivery { .. }) =>
                {
                    None
                }
                DraftKind::ReviewAndAddress { .. }
                | DraftKind::Delivery { .. }
                | DraftKind::Implement { .. }
                | DraftKind::ArchitectureReview { .. }
                | DraftKind::SpecReview { .. }
                | DraftKind::SecurityReview { .. }
                | DraftKind::SecurityAudit { .. }
                | DraftKind::ReproduceFindings { .. }
                | DraftKind::SelfMerge { .. }
                | DraftKind::RunPublishedIssue { .. }
                | DraftKind::LandTickets { .. }
                | DraftKind::FixFindings { .. }
                | DraftKind::CloseFindings { .. } => Some(
                    "pull-request Processes support skill, command, one review-and-address, security-review after the editing Steps, and delivery after a review, optionally followed by self-merge",
                ),
            }
        };
        if let Some(reason) = reason {
            return Err(rule(path, step.name_line, "pull-request", reason));
        }
    }
    Ok(())
}
