//! The GitHub reads behind `thirdshift steward --check`: the quota and the
//! open `agent-failed` issues of each configured owner.
//!
//! These calls go straight to `gh`: a check changes nothing, so a failed
//! read records no Quota wait and waits for no reset. A search over its own
//! limit must not mark the REST quota exhausted for this machine's Passes.

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use super::GitHub;
use crate::issue::IssueUrl;

/// GitHub's search answers at most this many results for one query.
const SEARCH_LIMIT: u64 = 1000;
const PAGE: u64 = 100;

/// One GitHub quota, as `gh api rate_limit` reports it.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct Quota {
    pub remaining: u64,
    pub limit: Option<u64>,
    pub reset_at: DateTime<Utc>,
}

/// The REST and GraphQL quotas of the account `gh` acts as.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct Quotas {
    pub rest: Quota,
    pub graphql: Quota,
}

/// An open issue labelled `agent-failed`.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct FailedIssue {
    /// `owner/repo`.
    pub repository: String,
    pub number: u64,
    pub title: String,
    pub labels: Vec<String>,
    pub url: String,
}

impl GitHub {
    pub(crate) fn steward_quotas(&self) -> Result<Quotas> {
        let json = self.steward_json(&["api", "rate_limit"])?;
        let quota = |name: &str| -> Result<Quota> {
            let resource = &json["resources"][name];
            let reset = resource["reset"]
                .as_i64()
                .with_context(|| format!("gh api rate_limit has no {name} reset"))?;
            Ok(Quota {
                remaining: resource["remaining"]
                    .as_u64()
                    .with_context(|| format!("gh api rate_limit has no {name} remaining"))?,
                limit: resource["limit"].as_u64(),
                reset_at: DateTime::from_timestamp(reset, 0)
                    .with_context(|| format!("gh api rate_limit has an invalid {name} reset"))?,
            })
        };
        Ok(Quotas {
            rest: quota("core")?,
            graphql: quota("graphql")?,
        })
    }

    /// Every open `agent-failed` issue in `owner`'s repositories, through
    /// the search API, page by page.
    pub(crate) fn open_agent_failed(&self, owner: &str) -> Result<Vec<FailedIssue>> {
        let query = format!(
            "q=label:{} state:open is:issue user:{owner}",
            crate::claim::AGENT_FAILED
        );
        let per_page = format!("per_page={PAGE}");
        let mut issues = Vec::new();
        for page in 1.. {
            let page_field = format!("page={page}");
            let json = self.steward_json(&[
                "api",
                "search/issues",
                "-X",
                "GET",
                "-f",
                &query,
                "-f",
                &per_page,
                "-f",
                &page_field,
            ])?;
            let total = json["total_count"]
                .as_u64()
                .context("GitHub search answered no total_count")?;
            ensure!(
                json["incomplete_results"] != Value::Bool(true),
                "GitHub search for {owner}'s agent-failed issues was incomplete"
            );
            ensure!(
                total <= SEARCH_LIMIT,
                "{owner} has {total} open agent-failed issues, more than GitHub search lists"
            );
            let items = json["items"]
                .as_array()
                .context("GitHub search answered no items")?;
            for item in items {
                issues.push(failed_issue(item)?);
            }
            if items.len() < PAGE as usize
                || issues.len() as u64 >= total
                || page * PAGE >= SEARCH_LIMIT
            {
                break;
            }
        }
        Ok(issues)
    }

    /// The URL of an open issue in `repo`, an `owner/repo`, titled exactly
    /// `title`, if there is one: a steward files no second issue for it.
    pub(crate) fn open_issue_titled(&self, repo: &str, title: &str) -> Result<Option<String>> {
        let json = self.steward_json(&[
            "issue",
            "list",
            "--repo",
            repo,
            "--state",
            "open",
            "--json",
            "title,url",
            "--limit",
            "1000",
        ])?;
        let issues = json
            .as_array()
            .context("gh issue list did not return a list")?;
        Ok(issues
            .iter()
            .find(|issue| issue["title"].as_str() == Some(title))
            .and_then(|issue| issue["url"].as_str())
            .map(str::to_owned))
    }

    /// Whether `issue` already has a comment whose body is exactly `body`:
    /// the Day shift has posted a comment a tick held for it.
    pub(crate) fn has_comment(&self, issue: &IssueUrl, body: &str) -> Result<bool> {
        let comments = self.gh_api_items(
            &format!(
                "repos/{}/issues/{}/comments?per_page=100",
                issue.repo_slug(),
                issue.number
            ),
            "",
        )?;
        Ok(comments
            .iter()
            .any(|comment| comment["body"].as_str().map(str::trim) == Some(body.trim())))
    }

    fn steward_json(&self, args: &[&str]) -> Result<Value> {
        let output = self.raw_output_with_input(args, None)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("gh {} failed: {}", args[..2].join(" "), stderr.trim());
        }
        serde_json::from_slice(&output.stdout)
            .with_context(|| format!("gh {} answered invalid JSON", args[..2].join(" ")))
    }
}

fn failed_issue(item: &Value) -> Result<FailedIssue> {
    let repository = item["repository_url"]
        .as_str()
        .and_then(|url| url.split_once("/repos/"))
        .map(|(_, repository)| repository.to_owned())
        .context("GitHub search answered an issue without its repository")?;
    Ok(FailedIssue {
        repository,
        number: item["number"]
            .as_u64()
            .context("GitHub search answered an issue without its number")?,
        title: item["title"].as_str().unwrap_or_default().to_owned(),
        labels: item["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|label| label["name"].as_str().map(str::to_owned))
            .collect(),
        url: item["html_url"].as_str().unwrap_or_default().to_owned(),
    })
}
