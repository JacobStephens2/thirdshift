//! GitHub's merged factory PR search for the Scoring sample.
use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use super::{GitHub, check_read::ReadFailure, named};
use crate::branch::issue_of_branch;
use crate::issue::{IssueUrl, Repo};
use crate::labels::Labels;
use crate::progress;
use crate::scoring::{PullRequest, PullRequestKey};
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
    head_ref_name: String,
    closing_issues_references: Connection<LinkedIssue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CandidateIdentity {
    number: u64,
    merged_at: DateTime<Utc>,
    repository: Repository,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct ScreenedCandidate {
    key: PullRequestKey,
    merged_at: DateTime<Utc>,
}

impl CandidateIdentity {
    fn screened(&self) -> ScreenedCandidate {
        ScreenedCandidate {
            key: PullRequestKey::new(&self.repository.name_with_owner, self.number),
            merged_at: self.merged_at,
        }
    }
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
    labels: Connection<Label>,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

/// A depth-first search over the configured owners and date partitions.
/// Advancing one page leaves the remaining requests and eligible candidates
/// together so an interrupted calibration can resume at the next request.
#[derive(Serialize, Deserialize)]
pub(crate) struct CandidateSearch {
    pending: Vec<Partition>,
    candidates: Vec<PullRequest>,
}

#[derive(Serialize, Deserialize)]
struct Partition {
    owner: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    after: Option<String>,
    screened: BTreeSet<ScreenedCandidate>,
    // Previously screened by an ancestor range and not yet seen in this one.
    overlap: BTreeSet<ScreenedCandidate>,
}

impl Partition {
    fn includes(&self, merged_at: DateTime<Utc>) -> bool {
        self.start <= merged_at && merged_at < self.end
    }

    fn has_screened(&self, candidate: &ScreenedCandidate) -> bool {
        self.screened.contains(candidate) || self.overlap.contains(candidate)
    }
}

enum Page {
    SplitAt(DateTime<Utc>),
    Candidates {
        candidates: Vec<PullRequest>,
        after: Option<String>,
        screened: Vec<ScreenedCandidate>,
    },
}

impl CandidateSearch {
    pub(crate) fn new(owners: &[String], start: DateTime<Utc>, end: DateTime<Utc>) -> Self {
        Self {
            pending: owners
                .iter()
                .rev()
                .map(|owner| Partition {
                    owner: owner.clone(),
                    start,
                    end,
                    after: None,
                    screened: BTreeSet::new(),
                    overlap: BTreeSet::new(),
                })
                .collect(),
            candidates: Vec::new(),
        }
    }

    /// Complete each search in order, checkpointing each successful request.
    pub(crate) fn fetch_all<const N: usize>(
        github: &GitHub,
        mut searches: [Self; N],
        mut checkpoint: impl FnMut(&[Self; N]) -> Result<()>,
    ) -> Result<[Vec<PullRequest>; N]> {
        for index in 0..N {
            while searches[index].fetch_next(github)? {
                checkpoint(&searches)?;
            }
        }
        Ok(searches.map(|search| search.candidates))
    }

    fn fetch_next(&mut self, github: &GitHub) -> Result<bool> {
        let Some(partition) = self.pending.last_mut() else {
            return Ok(false);
        };
        match github.scoring_page(partition)? {
            Page::SplitAt(middle) => {
                // A count can grow past the cap mid-search. Both child ranges
                // keep the screening decisions from the parent's saved pages.
                let (earlier_overlap, later_overlap) = std::mem::take(&mut partition.screened)
                    .into_iter()
                    .chain(std::mem::take(&mut partition.overlap))
                    .partition(|candidate| candidate.merged_at < middle);
                let earlier = Partition {
                    owner: partition.owner.clone(),
                    start: partition.start,
                    end: middle,
                    after: None,
                    screened: BTreeSet::new(),
                    overlap: earlier_overlap,
                };
                partition.start = middle;
                partition.after = None;
                partition.overlap = later_overlap;
                self.pending.push(earlier);
            }
            Page::Candidates {
                candidates,
                after,
                screened,
            } => {
                self.candidates.extend(candidates);
                if after.is_some() {
                    partition.after = after;
                    for candidate in &screened {
                        partition.overlap.remove(candidate);
                    }
                    partition.screened.extend(screened);
                } else {
                    self.pending.pop();
                }
            }
        }
        Ok(true)
    }
}

const SEARCH: &str = r#"query ScoringPullRequests($search: String!, $after: String) {
  search(query: $search, type: ISSUE, first: 50, after: $after) {
    issueCount pageInfo { hasNextPage endCursor }
    nodes { ... on PullRequest {
      number url body mergedAt headRefName repository { nameWithOwner }
      closingIssuesReferences(first: 50) {
        pageInfo { hasNextPage }
        nodes { url labels(first: 100) { nodes { name } pageInfo { hasNextPage } } }
      }
    } }
  }
}"#;

// A split can overlap previously completed pages. Identify their nodes
// without fetching the candidate bodies and linked issues a second time.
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
    pub fn scoring_pull_requests(
        &self,
        owners: &[String],
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<PullRequest>> {
        let [candidates] =
            CandidateSearch::fetch_all(self, [CandidateSearch::new(owners, start, end)], |_| {
                Ok(())
            })?;
        Ok(candidates)
    }

    fn scoring_page(&self, partition: &Partition) -> Result<Page> {
        let mut identities_only = !partition.overlap.is_empty();
        loop {
            let found = self.scoring_query(partition, identities_only)?;
            if found.issue_count > 1000 {
                let seconds = (partition.end - partition.start).num_seconds();
                if seconds <= 1 {
                    bail!(
                        "Scoring search exceeds GitHub's 1000-result limit within one second; window was not advanced"
                    );
                }
                return Ok(Page::SplitAt(
                    partition.start + chrono::TimeDelta::seconds(seconds / 2),
                ));
            }
            let after = if found.page_info.has_next_page {
                let cursor = found
                    .page_info
                    .end_cursor
                    .context("Scoring search has no cursor")?;
                if partition.after.as_ref() == Some(&cursor) {
                    bail!("Scoring search cursor did not advance");
                }
                Some(cursor)
            } else {
                None
            };
            let mut candidates = Vec::new();
            let mut screened = Vec::new();
            if identities_only {
                for node in found.nodes {
                    let identity: CandidateIdentity = serde_json::from_value(node)
                        .context("invalid Scoring pull request identity")?;
                    if partition.includes(identity.merged_at) {
                        screened.push(identity.screened());
                    }
                }
                if !screened
                    .iter()
                    .all(|candidate| partition.has_screened(candidate))
                {
                    identities_only = false;
                    continue;
                }
            } else {
                for node in found.nodes {
                    let pr: MergedPullRequest =
                        serde_json::from_value(node).context("invalid Scoring pull request")?;
                    if !partition.includes(pr.identity.merged_at) {
                        continue;
                    }
                    let key = pr.identity.screened();
                    if !partition.has_screened(&key)
                        && let Some(pr) = self.scoring_candidate(pr)?
                    {
                        candidates.push(pr);
                    }
                    screened.push(key);
                }
            }
            return Ok(Page::Candidates {
                candidates,
                after,
                screened,
            });
        }
    }

    fn scoring_query(&self, partition: &Partition, identities_only: bool) -> Result<SearchResult> {
        let (query, range_arg) = if identities_only {
            (SEARCH_IDENTITIES, "partition")
        } else {
            (SEARCH, "search")
        };
        let owner = &partition.owner;
        let search = format!(
            "is:pr is:merged user:{owner} in:body \"thirdshift:built-with\" merged:{}..{}",
            partition.start.to_rfc3339_opts(SecondsFormat::Secs, true),
            partition.end.to_rfc3339_opts(SecondsFormat::Secs, true)
        );
        let query_arg = format!("query={query}");
        let search_arg = format!("{range_arg}={search}");
        let mut args = vec!["api", "graphql", "-f", &query_arg, "-f", &search_arg];
        let cursor_arg;
        if let Some(after) = &partition.after {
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
        serde_json::from_value(found.take()).context("invalid Scoring search result")
    }

    fn scoring_candidate(&self, pr: MergedPullRequest) -> Result<Option<PullRequest>> {
        if pr.closing_issues_references.page_info.has_next_page
            || pr
                .closing_issues_references
                .nodes
                .iter()
                .any(|issue| issue.labels.page_info.has_next_page)
        {
            bail!(
                "Scoring cannot verify all linked issue labels for {}; window was not advanced",
                pr.url
            );
        }
        if pr.closing_issues_references.nodes.iter().any(|issue| {
            issue
                .labels
                .nodes
                .iter()
                .any(|label| SECURITY_FIX.is_named(&label.name))
        }) {
            return Ok(None);
        }
        // GitHub does not infer closing links for every non-default
        // Base branch. A factory Issue branch still names its issue.
        let repository = &pr.identity.repository.name_with_owner;
        let branch_issue = issue_branch(repository, &pr.head_ref_name)?;
        if branch_issue.is_none() && pr.closing_issues_references.nodes.is_empty() {
            return Ok(None);
        }
        // A noncanonical branch supplies no originating issue, but
        // exclusion keeps the wider reading: work whose branch
        // still names a security-fix issue stays out of the sample,
        // as it did before branch inference required the canonical
        // shape. An issue named only this way that cannot be read
        // keeps its candidate out rather than failing the run.
        if branch_issue.is_none()
            && let Some(issue) = loosely_named_issue(repository, &pr.head_ref_name)
        {
            match self.scoring_branch_labels(&issue) {
                Ok(Some(labels)) if labels.has(SECURITY_FIX) => return Ok(None),
                Ok(_) => {}
                Err(error) => {
                    progress::step(format_args!(
                        "skipping Scoring candidate {}: can't verify branch issue {}: {error:#}",
                        pr.url, issue.url
                    ));
                    return Ok(None);
                }
            }
        }
        if let Some(issue) = branch_issue {
            match self.scoring_branch_labels(&issue)? {
                Some(labels) if labels.has(SECURITY_FIX) => return Ok(None),
                Some(_) => {}
                None => {
                    progress::step(format_args!(
                        "skipping Scoring candidate {}: no originating issue at {}",
                        pr.url, issue.url
                    ));
                    return Ok(None);
                }
            }
        }
        Ok(PullRequest::from_body(
            pr.identity.repository.name_with_owner,
            pr.identity.number,
            pr.url,
            pr.identity.merged_at,
            &pr.body,
        ))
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
