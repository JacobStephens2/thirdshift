//! GitHub reads for the Scoring sample: one requested page of merged factory
//! PRs for candidate search, and each drawn candidate's eligibility.
use anyhow::{Context, Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;

use super::{GitHub, check_read::ReadFailure, named, quota};
use crate::branch::issue_of_branch;
use crate::issue::{IssueUrl, Repo};
use crate::labels::Labels;
use crate::progress;
use crate::scoring::PullRequest;
use crate::scoring::search::{Attribution, PageReader, PageRequest, ReadKind, Row, SearchPage};
use crate::security::fixing::SECURITY_FIX;

pub(crate) mod origins;
mod packet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergedPullRequest {
    #[serde(flatten)]
    identity: CandidateIdentity,
    url: String,
    body: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CandidateIdentity {
    number: u64,
    merged_at: DateTime<Utc>,
    repository: Repository,
}

impl CandidateIdentity {
    fn row(self, attribution: Option<Attribution>) -> Row {
        Row {
            repository: self.repository.name_with_owner,
            number: self.number,
            merged_at: self.merged_at,
            attribution,
        }
    }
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
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchResult {
    issue_count: usize,
    page_info: PageInfo,
    nodes: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct LinkedIssue {
    url: Option<String>,
    labels: Connection<Label>,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

impl Connection<LinkedIssue> {
    fn has_security_fix(&self, pr: &PullRequest) -> Result<bool> {
        if self.page_info.has_next_page
            || self
                .nodes
                .iter()
                .any(|issue| issue.labels.page_info.has_next_page)
        {
            bail!(
                "Scoring cannot verify all linked issue labels for {}",
                pr.url
            );
        }
        Ok(self.nodes.iter().any(|issue| {
            issue
                .labels
                .nodes
                .iter()
                .any(|label| SECURITY_FIX.is_named(&label.name))
        }))
    }
}

enum BranchEligibility {
    Eligible(Option<IssueUrl>),
    SecurityFix,
    MissingIssue(IssueUrl),
    UnreadableIssue(IssueUrl, anyhow::Error),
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

// A split or restart can overlap completed pages. Identify their nodes
// without fetching candidate bodies on pages we already have.
const SEARCH_IDENTITIES: &str = r#"query ScoringCandidateIdentities($partition: String!, $after: String) {
  search(query: $partition, type: ISSUE, first: 50, after: $after) {
    issueCount pageInfo { hasNextPage endCursor }
    nodes { ... on PullRequest { number mergedAt repository { nameWithOwner } } }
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
            quota_policy: quota::Policy::Scoring,
            ..Self::new()
        }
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
        if links.has_security_fix(pr)? {
            return Ok(false);
        }
        let has_linked_issue = !links.nodes.is_empty();
        match self.scoring_branch_eligibility(
            &identity,
            &details.head_ref_name,
            has_linked_issue,
        )? {
            BranchEligibility::Eligible(issue) => Ok(has_linked_issue || issue.is_some()),
            BranchEligibility::SecurityFix => Ok(false),
            BranchEligibility::MissingIssue(issue) => {
                progress::step(format_args!(
                    "skipping Scoring candidate {}: no originating issue at {}",
                    pr.url, issue.url
                ));
                Ok(false)
            }
            BranchEligibility::UnreadableIssue(issue, error) => {
                progress::step(format_args!(
                    "skipping Scoring candidate {}: can't verify branch issue {}: {error:#}",
                    pr.url, issue.url
                ));
                Ok(false)
            }
        }
    }

    // A canonical Issue branch can supply the originating issue when GitHub
    // supplies no closing link. A loosely named branch can only exclude a PR.
    fn scoring_branch_eligibility(
        &self,
        identity: &IssueUrl,
        branch: &str,
        has_linked_issue: bool,
    ) -> Result<BranchEligibility> {
        let (issue, canonical) = match issue_of_branch(&identity.repo(), branch) {
            Some(issue) => (Some(issue), true),
            None if has_linked_issue => (loosely_named_issue(&identity.repo_slug(), branch), false),
            None => (None, false),
        };
        let Some(issue) = issue else {
            return Ok(BranchEligibility::Eligible(None));
        };
        match self.scoring_branch_labels(&issue) {
            Ok(Some(labels)) if labels.has(SECURITY_FIX) => Ok(BranchEligibility::SecurityFix),
            Ok(None) if canonical => Ok(BranchEligibility::MissingIssue(issue)),
            Ok(_) => Ok(BranchEligibility::Eligible(canonical.then_some(issue))),
            Err(error) if canonical || error.is::<quota::wait::WaitCapExceeded>() => Err(error),
            Err(error) => Ok(BranchEligibility::UnreadableIssue(issue, error)),
        }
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

impl PageReader for GitHub {
    fn read_page(&self, request: &PageRequest) -> Result<SearchPage> {
        let (query, range_arg) = match request.read {
            ReadKind::Identities => (SEARCH_IDENTITIES, "partition"),
            ReadKind::Attribution => (SEARCH, "search"),
        };
        let search = format!(
            "is:pr is:merged user:{} in:body \"thirdshift:built-with\" merged:{}..{}",
            request.owner,
            request.start.to_rfc3339_opts(SecondsFormat::Secs, true),
            request.end.to_rfc3339_opts(SecondsFormat::Secs, true)
        );
        let query_arg = format!("query={query}");
        let search_arg = format!("{range_arg}={search}");
        let mut args = vec!["api", "graphql", "-f", &query_arg, "-f", &search_arg];
        let cursor_arg;
        if let Some(after) = request.after {
            cursor_arg = format!("after={after}");
            args.extend(["-f", &cursor_arg]);
        }
        let mut value = self.gh_json(&args)?;
        if value.get("errors").is_some() {
            bail!("Scoring search returned GraphQL errors");
        }
        let found = value
            .pointer_mut("/data/search")
            .context("Scoring search has no result")?;
        let found: SearchResult =
            serde_json::from_value(found.take()).context("invalid Scoring search result")?;
        let read = request.read;
        Ok(SearchPage {
            issue_count: found.issue_count,
            has_next_page: found.page_info.has_next_page,
            end_cursor: found.page_info.end_cursor,
            rows: found
                .nodes
                .into_iter()
                .map(|node| row(node, read))
                .collect(),
        })
    }
}

fn row(node: serde_json::Value, read: ReadKind) -> Result<Row> {
    Ok(match read {
        ReadKind::Identities => serde_json::from_value::<CandidateIdentity>(node)
            .context("invalid Scoring pull request identity")?
            .row(None),
        ReadKind::Attribution => {
            let pr: MergedPullRequest =
                serde_json::from_value(node).context("invalid Scoring pull request")?;
            pr.identity.row(Some(Attribution {
                url: pr.url,
                body: pr.body,
            }))
        }
    })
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
