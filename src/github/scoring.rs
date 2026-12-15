//! GitHub's merged factory PR search for the Scoring sample.
use anyhow::{Context, Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;

use super::{GitHub, check_read::ReadFailure, named, quota::wait::WaitCapExceeded};
use crate::branch::issue_of_branch;
use crate::issue::{IssueUrl, Repo};
use crate::labels::Labels;
use crate::progress;
use crate::scoring::PullRequest;
use crate::security::fixing::SECURITY_FIX;

pub(crate) mod origins;
mod packet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergedPullRequest {
    number: u64,
    url: String,
    body: String,
    merged_at: DateTime<Utc>,
    repository: Repository,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Eligibility {
    head_ref_name: String,
    closing_issues_references: Connection<LinkedIssue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name_with_owner: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection<T> {
    nodes: Vec<T>,
    page_info: PageInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
}

#[derive(Deserialize)]
struct LinkedIssue {
    labels: Connection<Label>,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

const SEARCH: &str = r#"query ScoringPullRequests($search: String!, $after: String) {
  search(query: $search, type: ISSUE, first: 50, after: $after) {
    issueCount pageInfo { hasNextPage endCursor }
    nodes { ... on PullRequest {
      number url body mergedAt repository { nameWithOwner }
    } }
  }
}"#;

const ELIGIBILITY: &str = r#"query ScoringEligibility($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      headRefName
      closingIssuesReferences(first: 50) {
        pageInfo { hasNextPage }
        nodes { labels(first: 100) { nodes { name } pageInfo { hasNextPage } } }
      }
    }
  }
}"#;

const BRANCH_LABELS: &str = r#"query ScoringBranchIssue($owner: String!, $repo: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $repo) {
    issue(number: $number) {
      labels(first: 100, after: $after) {
        nodes { name } pageInfo { hasNextPage endCursor }
      }
    }
  }
}"#;

impl GitHub {
    pub(crate) fn for_scoring() -> Self {
        Self {
            protect_graphql_reserve: true,
            ..Self::new()
        }
    }

    pub fn scoring_pull_requests(
        &self,
        owners: &[String],
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<PullRequest>> {
        let mut prs = Vec::new();
        for owner in owners {
            let search = format!(
                "is:pr is:merged user:{owner} in:body \"thirdshift:built-with\" merged:{}..{}",
                start.to_rfc3339_opts(SecondsFormat::Secs, true),
                end.to_rfc3339_opts(SecondsFormat::Secs, true)
            );
            let mut after = None;
            loop {
                let query_arg = format!("query={SEARCH}");
                let search_arg = format!("search={search}");
                let cursor_arg = format!("after={}", after.as_deref().unwrap_or(""));
                let mut args = vec!["api", "graphql", "-f", &query_arg, "-f", &search_arg];
                if after.is_some() {
                    args.extend(["-f", &cursor_arg]);
                }
                let value = self.gh_json(&args)?;
                if value.get("errors").is_some() {
                    bail!("Scoring search returned GraphQL errors");
                }
                let found = &value["data"]["search"];
                if found["issueCount"]
                    .as_u64()
                    .context("Scoring search has no issueCount")?
                    > 1000
                {
                    // Historical calibration spans years. Partition before
                    // paging so GitHub's search cap never truncates the draw.
                    let seconds = (end - start).num_seconds();
                    if seconds <= 1 {
                        bail!(
                            "Scoring search exceeds GitHub's 1000-result limit within one second; window was not advanced"
                        );
                    }
                    let middle = start + chrono::TimeDelta::seconds(seconds / 2);
                    prs.extend(self.scoring_pull_requests(
                        std::slice::from_ref(owner),
                        start,
                        middle,
                    )?);
                    prs.extend(self.scoring_pull_requests(
                        std::slice::from_ref(owner),
                        middle,
                        end,
                    )?);
                    break;
                }
                for value in found["nodes"]
                    .as_array()
                    .context("Scoring search has no nodes")?
                {
                    let pr: MergedPullRequest = serde_json::from_value(value.clone())
                        .context("invalid Scoring pull request")?;
                    if pr.merged_at < start || pr.merged_at >= end {
                        continue;
                    }
                    if let Some(pr) = PullRequest::from_body(
                        pr.repository.name_with_owner,
                        pr.number,
                        pr.url,
                        pr.merged_at,
                        &pr.body,
                    ) {
                        prs.push(pr);
                    }
                }
                if !found["pageInfo"]["hasNextPage"]
                    .as_bool()
                    .context("Scoring search has no pageInfo")?
                {
                    break;
                }
                let cursor = found["pageInfo"]["endCursor"]
                    .as_str()
                    .context("Scoring search has no cursor")?;
                if after.as_deref() == Some(cursor) {
                    bail!("Scoring search cursor did not advance");
                }
                after = Some(cursor.to_string());
            }
        }
        Ok(prs)
    }

    pub(crate) fn scoring_eligible(&self, pr: &PullRequest) -> Result<bool> {
        let identity = scoring_identity(pr)?;
        let json = self.issue_query(&identity, ELIGIBILITY, None)?;
        if json.get("errors").is_some() {
            bail!("Scoring eligibility returned GraphQL errors for {}", pr.url);
        }
        let details: Eligibility =
            serde_json::from_value(json["data"]["repository"]["pullRequest"].clone())
                .with_context(|| format!("invalid Scoring eligibility for {}", pr.url))?;
        let links = details.closing_issues_references;
        if links.page_info.has_next_page
            || links
                .nodes
                .iter()
                .any(|issue| issue.labels.page_info.has_next_page)
        {
            bail!(
                "Scoring cannot verify all linked issue labels for {}; window was not advanced",
                pr.url
            );
        }
        if links.nodes.iter().any(|issue| {
            issue
                .labels
                .nodes
                .iter()
                .any(|label| SECURITY_FIX.is_named(&label.name))
        }) {
            return Ok(false);
        }
        // GitHub does not infer closing links for every non-default Base branch.
        if let Some(issue) = issue_of_branch(&identity.repo(), &details.head_ref_name) {
            return match self.scoring_branch_labels(&issue)? {
                Some(labels) => Ok(!labels.has(SECURITY_FIX)),
                None => {
                    progress::step(format_args!(
                        "skipping Scoring candidate {}: no originating issue at {}",
                        pr.url, issue.url
                    ));
                    Ok(false)
                }
            };
        }
        if links.nodes.is_empty() {
            return Ok(false);
        }
        // A noncanonical branch can only exclude work whose branch names a
        // Security fix or whose loosely named issue cannot be verified.
        if let Some(issue) = loosely_named_issue(&pr.repository, &details.head_ref_name) {
            return match self.scoring_branch_labels(&issue) {
                Ok(labels) => Ok(!labels.is_some_and(|labels| labels.has(SECURITY_FIX))),
                Err(error) if error.is::<WaitCapExceeded>() => Err(error),
                Err(error) => {
                    progress::step(format_args!(
                        "skipping Scoring candidate {}: can't verify branch issue {}: {error:#}",
                        pr.url, issue.url
                    ));
                    Ok(false)
                }
            };
        }
        Ok(true)
    }

    fn scoring_branch_labels(&self, issue: &IssueUrl) -> Result<Option<Labels>> {
        // GitHub CLI's `issue view` can also resolve a pull request number.
        let missing = format!(
            "gh: Could not resolve to an Issue with the number of {}.",
            issue.number
        );
        match self.paged_nodes(
            issue,
            BRANCH_LABELS,
            "labels",
            "Scoring branch issue labels",
        ) {
            Ok((_, labels)) => Ok(Some(named(&labels))),
            Err(error)
                if error
                    .downcast_ref::<ReadFailure>()
                    .is_some_and(|failure| failure.stderr == missing) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

/// The issue a branch names under the pre-canonical reading, for exclusion
/// only: `issue-<n>` with any `-branch-` suffix. It never supplies an
/// originating issue for inclusion or for a packet.
fn loosely_named_issue(repository: &str, branch: &str) -> Option<IssueUrl> {
    let number = branch.strip_prefix("issue-")?.split("-branch-").next()?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    IssueUrl::parse(&format!("https://github.com/{repository}/issues/{number}")).ok()
}

fn scoring_identity(pr: &PullRequest) -> Result<IssueUrl> {
    IssueUrl::parse(&format!(
        "https://github.com/{}/issues/{}",
        pr.repository, pr.number
    ))
}

/// GitHub does not always supply closing links for a non-default Base branch.
fn issue_branch(repository: &str, branch: &str) -> Result<Option<IssueUrl>> {
    let (owner, name) = repository
        .split_once('/')
        .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .with_context(|| format!("invalid Scoring repository: {repository}"))?;
    Ok(issue_of_branch(
        &Repo {
            owner: owner.into(),
            name: name.into(),
        },
        branch,
    ))
}
