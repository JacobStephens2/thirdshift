//! Issue routes for a Spec and the Tickets it starts.

use anyhow::Result;

use crate::asks::{Asks, Flags};
use crate::child_run::ChildAsks;
use crate::config::UserConfig;
use crate::github::GitHub;
use crate::harness::{Asked, Choice, ChosenBy};
use crate::issue::IssueUrl;
use crate::issue_route::{self, Selection};
use crate::labels::Labels;
use crate::progress;

/// Resolve the Spec label for entry points other than Pickup, which checks
/// its selected issue before dispatch. True when the route was checked.
pub(crate) fn check_spec_route(github: &GitHub, issue: &IssueUrl, asks: &mut Asks) -> Result<bool> {
    if !asks.has_issue_routes || fully_pinned(&asks.harness_flags) {
        return Ok(false);
    }
    let config = UserConfig::load()?;
    let labels = github.issue_labels(issue)?;
    let reason = match config.issue_routes.select(
        github,
        issue,
        &labels,
        &asks.harness_flags,
        &config.harness,
    )? {
        Selection::Normal => return Ok(false),
        Selection::Named { label, mut choice } => {
            let mut review = asks.security_review_harness.clone().or_else(|| {
                if asks.security_review {
                    crate::asks::security_review_choice(&config, &choice)
                } else {
                    None
                }
            });
            let mut review_default = asks.security_review_default.clone();
            match issue_route::check_named(&config, label, &mut choice, |choice| {
                choice.check_with_security_review(&mut review, review_default.as_mut())
            })? {
                Ok(()) => {
                    progress::step(format!("#{} uses {label}: {choice}", issue.number));
                    asks.harness = choice;
                    asks.security_review_harness = review;
                    asks.security_review_default = review_default;
                    return Ok(true);
                }
                Err(reason) => reason,
            }
        }
        Selection::Skip(reason) => reason,
    };
    progress::step(format!(
        "#{}: {reason}; using {}",
        issue.number, asks.harness
    ));
    Ok(false)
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
            match issue_route::check_named(config, label, &mut choice, Choice::check)? {
                Ok(()) => {
                    progress::step(format!("#{} uses {label}: {choice}", issue.number));
                    return Ok(choice);
                }
                Err(reason) => reason,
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

/// Custom land-tickets keeps the Step's resolved route, including the
/// existing Security fix routing for an unpinned Step.
pub(super) fn inherited(issue: &IssueUrl, config: &UserConfig, asks: &ChildAsks) -> Result<Choice> {
    if (config.security_harness.is_none() && config.routing.security_routes.is_empty())
        || !matches!(
            asks.harness.chosen_by,
            ChosenBy::Routes | ChosenBy::UserConfig | ChosenBy::Default
        )
    {
        return Ok(asks.harness.clone());
    }
    let labels = GitHub::new().issue_labels(issue)?;
    default_ticket_choice(config, &labels, asks)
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
