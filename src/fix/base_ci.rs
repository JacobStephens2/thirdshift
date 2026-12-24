//! Base branch maintenance precedes the unscoped Fix Pass's PR search.
use anyhow::{Result, ensure};
use chrono::Utc;

use super::*;
use crate::ci;
use crate::github::base_ci::Repair;
use crate::run::{Goal, Resolution};

pub(super) use crate::github::base_ci::RepairOutcome as Outcome;

pub(super) fn run(
    launch: &crate::launch::Launch,
    command: &FixArgs,
    config: &UserConfig,
    harness: &mut Choice,
    started: &mut crate::command::Started,
) -> Result<Outcome> {
    GitHub::new().repair_base_ci(launch, |repair| {
        deliver(launch, command, config, harness, started, repair)
    })
}

fn deliver(
    launch: &crate::launch::Launch,
    command: &FixArgs,
    config: &UserConfig,
    harness: &mut Choice,
    started: &mut crate::command::Started,
    Repair {
        branch,
        unchanged,
        failed,
        repository,
    }: Repair,
) -> Result<Ended> {
    let repo = &launch.repo;
    let base = launch.base.name();
    let tip = launch.base.origin_commit();
    harness.check()?;
    logs::started(Work::FixRun(repo), harness);
    logs::base_branch(base);
    logs::issue_branch(Some(&branch));
    let title = format!("Fix CI on {base}: {}", ci::title_check_names(&failed));
    logs::issue_title(Some(title.clone()));
    let mut asks = Asks::of_run(repository, &command.flags, config);
    if command.merge_base_fix {
        asks.goal = Goal::Merged;
    }
    asks.harness = harness.clone();
    let child_asks = ChildAsks::of(&asks);
    let mut repair_base = BaseFix::new(
        Some(&crate::child_run::Kind::BaseFix {
            base: base.into(),
            spec_pr: None,
        }),
        BaseFixAsk::Forbid,
    );
    let worktree = Worktree::create_fresh(launch.directory.git(), &repo.name, &branch, base)?;
    ensure!(
        worktree.head()? == tip,
        "Base branch moved before repair acquisition; retry the Fix Pass"
    );
    let logs = Logs::of_fix_run(repo);
    let mut target = PullRequest::new(repository, &branch, base, GitHub::new());
    let outcome = Delivery {
        security_review: false,
        scope: crate::prompt::TicketScope::Standard,
        child_asks: &child_asks,
        issue: crate::trust::IssueAuthor::repository(repository),
        base,
        goal: asks.goal,
        merge_label: None,
        base_fix: &mut repair_base,
        logs: &logs,
        started: Utc::now() - crate::run::STARTED_MARGIN,
        repair_cap: asks.delivery_limits.repair_cap,
        protected_paths: &asks.delivery_limits.protected_paths,
    }
    .base_ci_fix(worktree, &mut target, &title, &failed)
    .and_then(|reached| {
        if matches!(reached.resolution, Resolution::BaseCiUnchanged { .. }) {
            launch
                .directory
                .git()
                .run(&["update-ref", unchanged, tip])?;
        }
        Ok(reached)
    })
    .map_err(|mut failed| {
        if let Some(recovery) = &mut failed.recovery
            && let Some(pr) = target.info()
        {
            recovery.add_command_context(
                Continuation {
                    command: args::fix_retry(&pr.url, &command.flags),
                    launch: std::env::current_dir().unwrap_or_default(),
                    base: base.into(),
                    branch: branch.clone(),
                },
                true,
            );
            recovery.for_fix_run();
        }
        failed
    });
    if let Some(info) = target.info()
        && let Ok(pr) = crate::review::PullRequestUrl::parse(&info.url)
    {
        started.pull_request(&pr, &title);
    }
    if let Ok(reached) = &outcome
        && let Resolution::PullRequest {
            url,
            goal: Goal::Merged,
        } = &reached.resolution
        && let Err(error) = GitHub::new()
            .completion()
            .close_base_ci_issues(repo, base, url)
    {
        crate::progress::warn(
            &error,
            format_args!("could not close CI-red issues on {base}"),
        );
    }
    Ok(Ended {
        outcome,
        base_fix: None,
        advice: Vec::new(),
    })
}
