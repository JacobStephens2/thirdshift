//! Issue routes for a Spec and the Tickets it starts.

use anyhow::{Context, Result, bail};

use crate::asks::{Asks, Flags};
use crate::child_run::ChildAsks;
use crate::config::UserConfig;
use crate::github::GitHub;
use crate::harness::{Asked, Choice, ChosenBy};
use crate::issue::IssueUrl;
use crate::issue_route::Selection;
use crate::labels::Labels;
use crate::{interrupt, plan_usage, progress};

pub(crate) fn select_spec_route(github: &GitHub, issue: &IssueUrl, asks: &mut Asks) -> Result<()> {
    if fully_pinned(&asks.harness_flags) {
        return Ok(());
    }
    let config = UserConfig::load()?;
    let labels = github.issue_labels(issue)?;
    match config.issue_routes.select(
        github,
        issue,
        &labels,
        &asks.harness_flags,
        &config.harness,
    )? {
        Selection::Normal => {}
        Selection::Named { label, choice } => {
            progress::step(format!("#{} uses {label}: {choice}", issue.number));
            asks.harness = choice;
        }
        Selection::Skip(reason) => {
            progress::step(format!(
                "#{}: {reason}; using {}",
                issue.number, asks.harness
            ));
        }
    }
    Ok(())
}

pub(super) fn ticket(issue: &IssueUrl, config: &UserConfig, asks: &ChildAsks) -> Result<Choice> {
    let spec = &asks.harness;
    if fully_pinned(&asks.harness_flags) || spec.chosen_by == ChosenBy::Step {
        return Ok(spec.clone());
    }
    let github = GitHub::new();
    let labels = github.issue_labels(issue)?;
    let reason = match config.issue_routes.select(
        &github,
        issue,
        &labels,
        &asks.harness_flags,
        &config.harness,
    )? {
        Selection::Normal => return default_ticket_choice(config, &labels, asks),
        Selection::Named { label, mut choice } => {
            choice.chosen_by = ChosenBy::Ticket;
            match check(config, &mut choice) {
                Ok(()) => {
                    progress::step(format!("#{} uses {label}: {choice}", issue.number));
                    return Ok(choice);
                }
                Err(error) => {
                    interrupt::check()?;
                    let reason = format!("{error:#}");
                    let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
                    format!("{label} cannot run: {reason}")
                }
            }
        }
        Selection::Skip(reason) => reason,
    };
    progress::step(format!(
        "#{}: {reason}; using the Spec run's route: {spec}",
        issue.number
    ));
    Ok(spec.clone())
}

fn fully_pinned(asked: &Asked) -> bool {
    asked.harness.is_some()
        && asked.model_and_effort.model.is_some()
        && asked.model_and_effort.effort.is_some()
}

fn check(config: &UserConfig, choice: &mut Choice) -> Result<()> {
    if let Some(reason) = plan_usage::pass_exhaustion(config, choice, false) {
        bail!("{reason}");
    }
    let model = choice.model.clone();
    choice.check().context("checking the Ticket route")?;
    if choice.model != model
        && let Some(reason) = plan_usage::pass_exhaustion(config, choice, false)
    {
        bail!("{reason}");
    }
    Ok(())
}

/// An unlabelled Ticket ordinarily uses the Spec run's route. A Security fix
/// or finding keeps its existing Security route when the command left the
/// choice open and the Spec has no Issue route.
fn default_ticket_choice(config: &UserConfig, labels: &Labels, asks: &ChildAsks) -> Result<Choice> {
    let spec = &asks.harness;
    if asks.harness_flags != Asked::default()
        || !matches!(
            spec.chosen_by,
            ChosenBy::Routes | ChosenBy::UserConfig | ChosenBy::Default
        )
        || (config.security_harness.is_none() && config.routing.security_routes.is_empty())
        || !crate::asks::issue_uses_security_routes(labels)
    {
        return Ok(spec.clone());
    }
    let flags = Flags::default();
    let mut choice = flags.security_fix_harness(config, flags.security_harness(config));
    if !choice.runs_as(spec) {
        choice.check()?;
    }
    Ok(choice)
}
