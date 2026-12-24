//! The GitHub adapter's reads for the Trusted account rule in
//! [`crate::trust`]: the queries, their paging and parsing, and the reading
//! of membership endpoints.

use std::borrow::Cow;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{CommandFailure, GitHub, quota, trusted_apps};
use crate::issue::IssueUrl;
use crate::labels::READY_FOR_AGENT;
use crate::merge_label::{MERGE, MergeLabel};
use crate::trust::{Action, Author, IssueText, Reads, trusted_association};

impl GitHub {
    /// The issue author's login, or none for a deleted account.
    pub fn issue_author(&self, issue: &IssueUrl) -> Result<Option<String>> {
        let json = self.gh_json(&[
            "api",
            &format!("repos/{}/issues/{}", issue.repo_slug(), issue.number),
        ])?;
        if json["user"].is_null() {
            return Ok(None);
        }
        Ok(Some(
            json["user"]["login"]
                .as_str()
                .context("gh api output has no issue author login")?
                .to_string(),
        ))
    }

    /// Return the current merge labelling, including its event identity so
    /// a removal and reapplication cannot revive the authorization.
    pub(crate) fn merge_labelling(&self, issue: &IssueUrl) -> Result<Option<MergeLabel>> {
        if !self.issue_labels(issue)?.has(MERGE) {
            return Ok(None);
        }
        let events = self.issue_events(issue)?;
        let Some(event) = current_labelling(&events, MERGE.name()) else {
            return Ok(None);
        };
        let Action { actor, at } = action(event, "created_at")?;
        let Some(actor) = actor else {
            return Ok(None);
        };
        let id = event["id"]
            .as_u64()
            .context("merge labelling has no event ID")?;
        Ok(Some(MergeLabel { id, actor, at }))
    }

    /// Which of the issue's current labels were last applied by a Trusted
    /// account. Read the whole event history once for all named labels.
    pub(crate) fn trusted_labellings<'a>(
        &self,
        issue: &IssueUrl,
        labels: &[&'a str],
    ) -> Result<Vec<&'a str>> {
        if labels.is_empty() {
            return Ok(Vec::new());
        }
        let events = self.issue_events(issue)?;
        let repo = issue.repo();
        let mut trusted = Vec::new();
        for &label in labels {
            let actor = current_labelling(&events, label)
                .and_then(|event| event["actor"]["login"].as_str());
            if let Some(actor) = actor
                && self.trusted_login(&repo, actor)?
            {
                trusted.push(label);
            }
        }
        Ok(trusted)
    }

    /// Whether the latest Claim matches the last removal of `ready-for-agent`
    /// in time and actor. GitHub timestamps alone can match independent edits.
    pub(crate) fn claim_took_ready_label(&self, issue: &IssueUrl) -> Result<bool> {
        let events = self.issue_events(issue)?;
        let label = |event: &Value, label: crate::labels::Label| {
            event["label"]["name"]
                .as_str()
                .is_some_and(|name| label.is_named(name))
        };
        let claim = events
            .iter()
            .rev()
            .find(|event| event["event"] == "labeled" && label(event, crate::claim::IN_PROGRESS));
        let ready = events.iter().rev().find(|event| {
            matches!(event["event"].as_str(), Some("labeled" | "unlabeled"))
                && label(event, READY_FOR_AGENT)
        });
        let (Some(claim), Some(ready)) = (claim, ready) else {
            return Ok(false);
        };
        if ready["event"] != "unlabeled" {
            return Ok(false);
        }
        let claim = action(claim, "created_at")?;
        let ready = action(ready, "created_at")?;
        Ok(claim.at == ready.at
            && claim
                .actor
                .zip(ready.actor)
                .is_some_and(|(claim, ready)| claim.eq_ignore_ascii_case(&ready)))
    }

    fn issue_events(&self, issue: &IssueUrl) -> Result<Vec<Value>> {
        self.gh_api_items(
            &format!(
                "repos/{}/issues/{}/events?per_page=100",
                issue.repo_slug(),
                issue.number
            ),
            "",
        )
    }
}

/// Use timeline order, including removals, to identify the current application.
fn current_labelling<'a>(events: &'a [Value], label: &str) -> Option<&'a Value> {
    events
        .iter()
        .rev()
        .find(|event| {
            matches!(event["event"].as_str(), Some("labeled" | "unlabeled"))
                && event["label"]["name"]
                    .as_str()
                    .is_some_and(|name| label.eq_ignore_ascii_case(name))
        })
        .filter(|event| event["event"] == "labeled")
}

impl Reads for GitHub {
    fn author(&self, issue: &IssueUrl) -> Result<Author> {
        let json = self.gh_json(&[
            "api",
            &format!("repos/{}/issues/{}", issue.repo_slug(), issue.number),
        ])?;
        Ok(Author {
            association: json["author_association"]
                .as_str()
                .context("gh api output has no author_association")?
                .to_string(),
            login: json["user"]["login"].as_str().map(str::to_string),
        })
    }

    /// A Claim removes the label, but its historical event still matters.
    /// Every page is read: a later reapplication supersedes an earlier one.
    fn ready_labellings(&self, issue: &IssueUrl) -> Result<Vec<Action>> {
        let events = self.issue_events(issue)?;
        events
            .iter()
            .filter(|event| {
                event["event"] == "labeled"
                    && event["label"]["name"]
                        .as_str()
                        .is_some_and(|name| READY_FOR_AGENT.is_named(name))
            })
            .map(|event| action(event, "created_at"))
            .collect()
    }

    /// Its `edits` connection is read page by page so that no edit is missed.
    /// Each edit is parsed only when the rule reaches it.
    fn edits(
        &self,
        issue: &IssueUrl,
        text: IssueText,
    ) -> Result<impl Iterator<Item = Result<Action>>> {
        let (query, field) = match text {
            IssueText::Body => (BODY_EDITS_QUERY, "editedAt"),
            IssueText::Title => (TITLE_EDITS_QUERY, "createdAt"),
        };
        let nodes = self.paged_nodes(issue, query, "edits", "edit history")?.1;
        Ok(nodes.into_iter().map(move |node| action(&node, field)))
    }

    /// Public read access alone does not make an actor a repository
    /// collaborator: this checks actual membership.
    fn is_member(&self, issue: &IssueUrl, login: &str) -> Result<bool> {
        self.trusted_login(&issue.repo(), login)
    }
}

impl GitHub {
    /// Author filters need membership checked even when no PR is waiting.
    pub(crate) fn trusted_login(
        &self,
        repository: &crate::issue::Repo,
        login: &str,
    ) -> Result<bool> {
        if login.eq_ignore_ascii_case(&repository.owner) {
            return Ok(true);
        }
        if self.membership(&format!(
            "repos/{}/collaborators/{login}",
            repository.slug()
        ))? {
            return Ok(true);
        }
        let repo = self.gh_json(&["api", &format!("repos/{}", repository.slug())])?;
        if repo["owner"]["type"] == "Organization"
            && self.membership(&format!("orgs/{}/members/{login}", repository.owner))?
        {
            return Ok(true);
        }
        self.is_self(Some(login))
    }

    /// Whether an author with `association` and `login` is a Trusted account,
    /// where a membership read for each author would cost too much: a trusted
    /// association, or one of thirdshift's own accounts.
    pub(crate) fn trusted_commenter(&self, association: &str, login: Option<&str>) -> Result<bool> {
        Ok(trusted_association(association) || self.is_self(login)?)
    }

    /// Whether thirdshift acts as this account now or remembers it as an App.
    /// The acting login counts only once the account is confirmed as a person
    /// or as a GitHub App. While it is not, a bare login is a different
    /// account: a person can hold the App's bare name.
    fn is_self(&self, login: Option<&str>) -> Result<bool> {
        let Some(login) = login else {
            return Ok(false);
        };
        let remembered = match trusted_apps::contains(&quota::default_host(), login) {
            Ok(remembered) => remembered,
            Err(error) => {
                crate::progress::step(format_args!("warning: {error:#}"));
                false
            }
        };
        if remembered {
            return Ok(true);
        }
        let acting = self.acting_account()?;
        if !acting.confirmed && !login.to_ascii_lowercase().ends_with("[bot]") {
            return Ok(false);
        }
        Ok(login.eq_ignore_ascii_case(&acting.login))
    }
}

impl GitHub {
    /// Membership endpoints return 204 for a member and 404 otherwise.
    /// Other failures must stop unattended selection instead of granting trust.
    fn membership(&self, path: &str) -> Result<bool> {
        let output = self.output(&["api", "--include", path])?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let status = stdout
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1));
        match status {
            Some("204") if output.status.success() => Ok(true),
            Some("404") => Ok(false),
            _ => bail!(
                "could not check Trusted account membership: gh api {path}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }
    }
}

/// Whether two logins name one account. REST spells a GitHub App's bot
/// `<app>[bot]`, and GraphQL spells it `<app>`.
pub(super) fn same_account(a: &str, b: &str) -> bool {
    fn bare(login: &str) -> &str {
        login.strip_suffix("[bot]").unwrap_or(login)
    }
    bare(&a.to_ascii_lowercase()).eq(bare(&b.to_ascii_lowercase()))
}

/// GraphQL's `Bot` actor carries the bare App name. Preserve a User's full
/// login so an identically named person cannot match a remembered App.
pub(super) fn actor_login(actor: &Value) -> Option<Cow<'_, str>> {
    let login = actor["login"].as_str()?;
    if actor["__typename"] == "Bot" && !login.ends_with("[bot]") {
        return Some(Cow::Owned(format!("{login}[bot]")));
    }
    Some(Cow::Borrowed(login))
}

/// The account that made the event or edit `node`, if GitHub still knows it,
/// and when, from its `field`.
fn action(node: &Value, field: &str) -> Result<Action> {
    Ok(Action {
        actor: actor_login(&node["actor"]).map(Cow::into_owned),
        at: time_at(node, field)?,
    })
}

/// The time in `node`'s `field`, when an event or edit was made.
fn time_at(node: &Value, field: &str) -> Result<DateTime<Utc>> {
    let at = node[field].as_str().with_context(|| {
        CommandFailure::InvalidResponse(format!("issue history has an entry with no {field}"))
    })?;
    Ok(DateTime::parse_from_rfc3339(at)
        .with_context(|| {
            CommandFailure::InvalidResponse(format!("issue history has an unreadable {field} {at}"))
        })?
        .to_utc())
}

/// The edits to an issue's body, each with the account that made it as
/// `actor`. GitHub keeps the first revision here too, by its author.
const BODY_EDITS_QUERY: &str = "\
query($owner: String!, $repo: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $repo) {
    issue(number: $number) {
      edits: userContentEdits(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes { editedAt actor: editor { __typename login } }
      }
    }
  }
}";

/// The edits to an issue's title: its `RenamedTitleEvent`s.
const TITLE_EDITS_QUERY: &str = "\
query($owner: String!, $repo: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $repo) {
    issue(number: $number) {
      edits: timelineItems(first: 100, after: $after, itemTypes: [RENAMED_TITLE_EVENT]) {
        pageInfo { hasNextPage endCursor }
        nodes { ... on RenamedTitleEvent { createdAt actor { __typename login } } }
      }
    }
  }
}";

#[cfg(test)]
mod tests {
    use super::same_account;

    #[test]
    fn a_bot_is_the_same_account_with_or_without_its_rest_suffix() {
        assert!(same_account("thirdshift-fleet[bot]", "Thirdshift-Fleet"));
        assert!(same_account("thirdshift-fleet", "thirdshift-fleet[bot]"));
        assert!(same_account("runner", "RUNNER"));
        assert!(!same_account("thirdshift-fleet[bot]", "outsider"));
    }
}
