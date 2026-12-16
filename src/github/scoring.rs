//! GitHub's merged factory PR search for the Scoring sample.
use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use super::{GitHub, check_read::ReadFailure, named, quota};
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
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CandidateIdentity {
    number: u64,
    merged_at: DateTime<Utc>,
    repository: Repository,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct SeenCandidate {
    key: PullRequestKey,
    merged_at: DateTime<Utc>,
}

impl CandidateIdentity {
    fn seen(&self) -> SeenCandidate {
        SeenCandidate {
            key: PullRequestKey::new(&self.repository.name_with_owner, self.number),
            merged_at: self.merged_at,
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

/// A depth-first search over the configured owners and date partitions.
/// Advancing one page leaves the remaining requests and attributed candidates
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
    #[serde(default)]
    issue_count: Option<usize>,
    #[serde(rename = "screened")]
    seen: BTreeSet<SeenCandidate>,
    // Previously fetched in an earlier pass or an ancestor range.
    overlap: BTreeSet<SeenCandidate>,
}

impl Partition {
    fn includes(&self, merged_at: DateTime<Utc>) -> bool {
        self.start <= merged_at && merged_at < self.end
    }

    fn has_seen(&self, candidate: &SeenCandidate) -> bool {
        self.seen.contains(candidate) || self.overlap.contains(candidate)
    }
}

enum Page {
    SplitAt(DateTime<Utc>),
    Restart,
    Candidates {
        candidates: Vec<PullRequest>,
        after: Option<String>,
        issue_count: usize,
        seen: Vec<SeenCandidate>,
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
                    issue_count: None,
                    seen: BTreeSet::new(),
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
                // keep the identities from the parent's saved pages.
                let (earlier_overlap, later_overlap) = std::mem::take(&mut partition.seen)
                    .into_iter()
                    .chain(std::mem::take(&mut partition.overlap))
                    .partition(|candidate| candidate.merged_at < middle);
                let earlier = Partition {
                    owner: partition.owner.clone(),
                    start: partition.start,
                    end: middle,
                    after: None,
                    issue_count: None,
                    seen: BTreeSet::new(),
                    overlap: earlier_overlap,
                };
                partition.start = middle;
                partition.after = None;
                partition.issue_count = None;
                partition.overlap = later_overlap;
                self.pending.push(earlier);
            }
            Page::Restart => {
                partition.after = None;
                partition.issue_count = None;
                partition.overlap.append(&mut partition.seen);
            }
            Page::Candidates {
                candidates,
                after,
                issue_count,
                seen,
            } => {
                self.candidates.extend(candidates);
                if after.is_some() {
                    partition.after = after;
                    partition.issue_count = Some(issue_count);
                    for candidate in &seen {
                        partition.overlap.remove(candidate);
                    }
                    partition.seen.extend(seen);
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
            // A changed result count can shift unread candidates ahead of the
            // saved cursor. Reconcile against the saved identities from the start.
            if partition.after.is_some() && partition.issue_count != Some(found.issue_count) {
                return Ok(Page::Restart);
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
            let mut seen = Vec::new();
            if identities_only {
                for node in found.nodes {
                    let identity: CandidateIdentity = serde_json::from_value(node)
                        .context("invalid Scoring pull request identity")?;
                    if partition.includes(identity.merged_at) {
                        seen.push(identity.seen());
                    }
                }
                if !seen.iter().all(|candidate| partition.has_seen(candidate)) {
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
                    let key = pr.identity.seen();
                    if !partition.has_seen(&key)
                        && let Some(pr) = PullRequest::from_body(
                            pr.identity.repository.name_with_owner,
                            pr.identity.number,
                            pr.url,
                            pr.identity.merged_at,
                            &pr.body,
                        )
                    {
                        candidates.push(pr);
                    }
                    seen.push(key);
                }
            }
            return Ok(Page::Candidates {
                candidates,
                after,
                issue_count: found.issue_count,
                seen,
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
