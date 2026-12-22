//! The route a Trusted account selects on a Ticket or Spec before the Claim.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use toml::Value;

use crate::github::{GitHub, ListedIssue};
use crate::harness::{Asked, Choice, ChosenBy, Harness, ModelAndEffort, Settings};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct IssueRoutes(BTreeMap<String, Choice>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredRoute {
    harness: String,
    model: String,
    effort: Option<String>,
}

pub(crate) enum Selection<'a> {
    Normal,
    Named { label: &'a str, choice: Choice },
    Skip(String),
}

impl IssueRoutes {
    pub(crate) fn parse(value: &Value) -> Result<Self> {
        let configured: BTreeMap<String, ConfiguredRoute> = value.clone().try_into()?;
        let mut routes = BTreeMap::new();
        for (name, route) in configured {
            ensure!(
                !name.is_empty() && name.trim() == name,
                "invalid route name {name:?}"
            );
            let harness = Harness::named(route.harness.trim()).with_context(|| {
                format!(
                    "route {name:?} needs a Harness named {}",
                    crate::harness::names()
                )
            })?;
            ensure!(
                !route.model.trim().is_empty(),
                "route {name:?} needs a Model"
            );
            let choice = Choice {
                harness,
                model: Some(route.model.trim().to_owned()),
                effort: route
                    .effort
                    .map(|effort| effort.trim().to_owned())
                    .filter(|effort| !effort.is_empty()),
                chosen_by: ChosenBy::IssueLabel,
            };
            if routes.insert(name.to_ascii_lowercase(), choice).is_some() {
                bail!("more than one issue route named {name:?}");
            }
        }
        Ok(Self(routes))
    }

    /// Whether Pickup needs to check Plan usage against the reserved issue.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Use the current application of each route label. A label applied by an
    /// account outside the Trusted account rule does not participate.
    pub(crate) fn select<'a>(
        &self,
        github: &GitHub,
        issue: &'a ListedIssue,
        asked: &Asked,
        settings: &Settings,
    ) -> Result<Selection<'a>> {
        let labels: Vec<_> = issue
            .labels
            .names()
            .filter(|label| name(label).is_some())
            .collect();
        let trusted = github.trusted_labellings(&issue.issue, &labels)?;
        let label = match trusted.as_slice() {
            [] => return Ok(Selection::Normal),
            [label] => *label,
            _ => {
                return Ok(Selection::Skip(format!(
                    "conflicting route labels {}",
                    trusted.join(", ")
                )));
            }
        };
        let name = name(label).expect("the route label has a name");
        let Some(route) = self.0.get(&name.to_ascii_lowercase()) else {
            return Ok(Selection::Skip(format!(
                "{label} has no entry in harness.issue_routes"
            )));
        };
        let harness = asked.harness.unwrap_or(route.harness);
        // Model and Effort describe the route's own Harness. A command that
        // chooses a different Harness uses that Harness's settings instead.
        let route = (harness == route.harness).then_some(route);
        let asked = Asked {
            harness: Some(harness),
            model_and_effort: ModelAndEffort {
                model: asked
                    .model_and_effort
                    .model
                    .clone()
                    .or_else(|| route.and_then(|route| route.model.clone())),
                effort: asked
                    .model_and_effort
                    .effort
                    .clone()
                    .or_else(|| route.and_then(|route| route.effort.clone())),
            },
        };
        let choice = Choice {
            chosen_by: ChosenBy::IssueLabel,
            ..Choice::of(&asked, settings)
        };
        Ok(Selection::Named { label, choice })
    }
}

fn name(label: &str) -> Option<&str> {
    let (prefix, name) = label.split_once(':')?;
    prefix.eq_ignore_ascii_case("route").then_some(name)
}
