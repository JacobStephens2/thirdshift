//! Pull request eligibility and the evidence handed to a Review session.

use anyhow::{Context, Result, ensure};

use super::GitHub;
use crate::issue::IssueUrl;
use crate::labels::Labels;
use crate::review::PullRequestUrl;

#[derive(Clone)]
pub(crate) struct ReviewPullRequest {
    pub title: String,
    pub body: String,
    pub head: String,
    pub branch: String,
    pub base: String,
    pub base_head: String,
}

pub(crate) struct ReviewInput {
    pub markdown: String,
    pub body_alone: bool,
    /// Closing issues whose title and body were copied into `markdown`.
    pub closing_issues: Vec<crate::issue::IssueUrl>,
}

/// The pull request and its body when a Pass first lists it.
pub(crate) struct ListedPullRequest {
    pub pr: PullRequestUrl,
    pub body: String,
}

/// REST metadata shared by the pull request listing and detail endpoints.
pub(crate) struct RestPullRequest(serde_json::Value);

impl RestPullRequest {
    #[cfg(test)]
    pub(crate) fn open_fixture(
        url: &str,
        body: &str,
        author: &str,
        (head_branch, head_commit): (&str, &str),
        (base_branch, base_commit): (&str, &str),
        labels: &[&str],
    ) -> Self {
        let labels: Vec<_> = labels
            .iter()
            .map(|label| serde_json::json!({"name": label}))
            .collect();
        Self(serde_json::json!({
            "html_url": url, "state": "open", "body": body,
            "user": {"login": author},
            "head": {"ref": head_branch, "sha": head_commit},
            "base": {"ref": base_branch, "sha": base_commit},
            "labels": labels,
        }))
    }

    pub(crate) fn url(&self) -> Result<PullRequestUrl> {
        PullRequestUrl::parse(
            self.0["html_url"]
                .as_str()
                .context("pull request has no URL")?,
        )
    }

    pub(crate) fn body(&self) -> &str {
        self.0["body"].as_str().unwrap_or_default()
    }

    pub(crate) fn is_open(&self) -> bool {
        self.0["state"].as_str() == Some("open")
    }

    pub(crate) fn base(&self) -> Option<&str> {
        self.0["base"]["ref"].as_str()
    }

    pub(crate) fn author(&self) -> Option<&str> {
        self.0["user"]["login"].as_str()
    }

    pub(crate) fn head_commit(&self) -> Option<&str> {
        self.0["head"]["sha"].as_str()
    }

    pub(crate) fn base_commit(&self) -> Option<&str> {
        self.0["base"]["sha"].as_str()
    }

    pub(crate) fn labels(&self) -> Result<Labels> {
        super::labels_of(&self.0)
    }

    /// Background Passes leave version-only release branches to the Release run.
    pub(crate) fn is_release_bump(&self) -> bool {
        self.base() == Some("main")
            && self.0["head"]["ref"]
                .as_str()
                .is_some_and(|branch| branch.starts_with("release-"))
    }
}

#[derive(serde::Deserialize)]
struct ReviewMarker {
    reviewed_head: Option<String>,
    pushed_head: Option<String>,
    authored_head: Option<String>,
}

impl ReviewMarker {
    fn reviewed(&self, head: &str) -> bool {
        self.reviewed_head.as_deref() == Some(head) || self.pushed_head.as_deref() == Some(head)
    }
}

impl GitHub {
    /// Page the repository, including pull requests a capped search may miss.
    pub(crate) fn open_pull_requests(&self, repo: &str) -> Result<Vec<RestPullRequest>> {
        Ok(self
            .gh_api_items(&format!("repos/{repo}/pulls?state=open&per_page=100"), "")?
            .into_iter()
            .map(RestPullRequest)
            .collect())
    }

    pub(crate) fn rest_pull_request(&self, pr: &PullRequestUrl) -> Result<RestPullRequest> {
        Ok(RestPullRequest(self.gh_json(&[
            "api",
            &format!("repos/{}/pulls/{}", pr.issue.repo_slug(), pr.issue.number),
        ])?))
    }

    pub fn review_labels(&self, pr: &PullRequestUrl) -> Result<crate::labels::Labels> {
        let labels = self.gh_api_items(
            &format!(
                "repos/{}/issues/{}/labels?per_page=100",
                pr.issue.repo_slug(),
                pr.issue.number
            ),
            "",
        )?;
        Ok(super::named(&labels))
    }

    /// Page the repository rather than a capped search, then select by author
    /// and issue number locally so every waiting pull request is considered.
    pub fn waiting_review_pull_requests(
        &self,
        repo: &crate::issue::Repo,
        author: &str,
        reserved: Option<u64>,
    ) -> Result<Vec<ListedPullRequest>> {
        let nodes = self.open_pull_requests(&repo.slug())?;
        let mut candidates = Vec::new();
        for node in &nodes {
            if node.is_release_bump()
                || node
                    .author()
                    .is_none_or(|login| !login.eq_ignore_ascii_case(author))
                || (!(reserved.is_some() && reserved == node.0["number"].as_u64())
                    && node.labels()?.has(crate::claim::IN_PROGRESS))
            {
                continue;
            }
            let pr = node.url()?;
            if self.ensure_reviewable(&pr, node).is_err() {
                continue;
            }
            if self.reviewed_head(&pr, node.head_commit().context("pull request has no head")?)? {
                continue;
            }
            let mut base_waiting = false;
            for base_pr in nodes.iter().filter(|base| {
                base.0["head"]["ref"] == node.0["base"]["ref"]
                    && base.0["head"]["repo"]["full_name"] == node.0["base"]["repo"]["full_name"]
            }) {
                let base = PullRequestUrl::parse(
                    base_pr.0["html_url"]
                        .as_str()
                        .context("base pull request has no URL")?,
                )?;
                if !self.reviewed_head(
                    &base,
                    base_pr
                        .head_commit()
                        .context("base pull request has no head")?,
                )? {
                    base_waiting = true;
                    break;
                }
            }
            if base_waiting {
                continue;
            }
            candidates.push(ListedPullRequest {
                pr,
                body: node.body().into(),
            });
        }
        candidates.sort_by_key(|candidate| candidate.pr.issue.number);
        Ok(candidates)
    }

    pub(crate) fn reviewed_head(&self, pr: &PullRequestUrl, head: &str) -> Result<bool> {
        Ok(self
            .review_markers(pr)?
            .iter()
            .any(|marker| marker.reviewed(head)))
    }

    /// Authored Delivery evidence permits Fix Self-merge without claiming that
    /// a Review run has already reviewed the pull request.
    pub(crate) fn authored_or_reviewed_head(
        &self,
        pr: &PullRequestUrl,
        head: &str,
    ) -> Result<bool> {
        Ok(self
            .review_markers(pr)?
            .iter()
            .any(|marker| marker.reviewed(head) || marker.authored_head.as_deref() == Some(head)))
    }

    /// A Review Self-merge cannot land one PR into another still-open PR.
    pub(crate) fn review_base_is_open_pr(&self, issue: &IssueUrl, base: &str) -> Result<bool> {
        let nodes = self.open_pull_requests(&issue.repo_slug())?;
        Ok(nodes.iter().any(|node| {
            node.0["head"]["ref"].as_str() == Some(base)
                && node.0["head"]["repo"]["full_name"]
                    .as_str()
                    .is_some_and(|repo| repo.eq_ignore_ascii_case(&issue.repo_slug()))
        }))
    }

    /// Fix commits delivered to the open pull request that owns this base.
    pub fn review_base_fixes(
        &self,
        pr: &PullRequestUrl,
        snapshot: &ReviewPullRequest,
    ) -> Result<Vec<String>> {
        let nodes = self.gh_api_items(
            &format!(
                "repos/{}/pulls?state=open&per_page=100",
                pr.issue.repo_slug()
            ),
            "",
        )?;
        let mut fixes = Vec::new();
        for node in nodes {
            if node["head"]["ref"].as_str() != Some(&snapshot.base)
                || node["head"]["repo"]["full_name"]
                    .as_str()
                    .is_none_or(|repo| !repo.eq_ignore_ascii_case(&pr.issue.repo_slug()))
            {
                continue;
            }
            let base = PullRequestUrl::parse(
                node["html_url"]
                    .as_str()
                    .context("base pull request has no URL")?,
            )?;
            for marker in self.review_markers(&base)? {
                if let (Some(reviewed), Some(pushed)) = (marker.reviewed_head, marker.pushed_head)
                    && reviewed != pushed
                {
                    fixes.push(pushed);
                }
            }
        }
        Ok(fixes)
    }

    fn review_markers(&self, pr: &PullRequestUrl) -> Result<Vec<ReviewMarker>> {
        // A GitHub App's installation token cannot read `/user` (#2553), so
        // the actor may be GraphQL's `<app>` while comments name `<app>[bot]`.
        // An unconfirmed acting login does not count a bare comment author:
        // that person can hold the App's bare name.
        let actor = self.acting_account()?;
        let comments = self.issue_comment_items(&pr.issue.repo_slug(), pr.issue.number)?;
        let mut markers = Vec::new();
        for comment in comments {
            let ours = comment["user"]["login"].as_str().is_some_and(|login| {
                if actor.confirmed {
                    super::trust::same_account(login, &actor.login)
                } else {
                    login.to_ascii_lowercase().ends_with("[bot]")
                        && login.eq_ignore_ascii_case(&actor.login)
                }
            });
            if !ours {
                continue;
            }
            // Delivery appends one marker after the session report. The report
            // is attacker-influenced text, so an earlier marker is not a record.
            if let Some(marker) = trailing_review_marker(comment["body"].as_str().unwrap_or("")) {
                markers.push(marker);
            }
        }
        Ok(markers)
    }

    /// Fail closed on missing metadata, before creating a worktree or session.
    pub fn review_pull_request(&self, pr: &PullRequestUrl) -> Result<ReviewPullRequest> {
        self.pull_request_for_work(pr, false)
    }

    /// Fix runs also accept drafts, sharing every other eligibility check.
    pub fn fix_pull_request(&self, pr: &PullRequestUrl) -> Result<ReviewPullRequest> {
        self.pull_request_for_work(pr, true)
    }

    fn pull_request_for_work(
        &self,
        pr: &PullRequestUrl,
        allow_draft: bool,
    ) -> Result<ReviewPullRequest> {
        let node = self.rest_pull_request(pr)?;
        let text = |value: Option<&str>| -> Result<String> {
            value
                .map(str::to_owned)
                .context("pull request metadata is missing text")
        };
        ensure!(
            !node.0["merged"]
                .as_bool()
                .context("pull request has no merged state")?,
            "pull request {} is merged",
            pr.url
        );
        ensure!(node.is_open(), "pull request {} is closed", pr.url);
        if allow_draft {
            node.0["draft"]
                .as_bool()
                .context("pull request has no draft state")?;
            self.ensure_owned_and_trusted(pr, &node)?;
        } else {
            self.ensure_reviewable(pr, &node)?;
        }
        Ok(ReviewPullRequest {
            title: text(node.0["title"].as_str())?,
            body: node.body().into(),
            head: text(node.head_commit())?,
            branch: text(node.0["head"]["ref"].as_str())?,
            base: text(node.base())?,
            base_head: text(node.base_commit())?,
        })
    }

    pub fn comment_review(&self, pr: &PullRequestUrl, text: &str) -> Result<()> {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(text.as_bytes())?;
        self.gh(&[
            "pr",
            "comment",
            &pr.url,
            "--body-file",
            file.path().to_str().context("comment path is not UTF-8")?,
        ])
    }

    /// Read every closing issue without fetching its contents or PR comments.
    /// An incomplete observation must not authorize Review or Fix Pass admission.
    pub fn closing_issues(&self, pr: &PullRequestUrl) -> Result<Vec<crate::issue::IssueUrl>> {
        let mut after = None;
        let mut issues = std::collections::BTreeSet::new();
        let mut closing_issues = Vec::new();
        loop {
            let json = self.issue_query(&pr.issue, CLOSING_ISSUES, after.as_deref())?;
            let page = &json["data"]["repository"]["pullRequest"]["closingIssuesReferences"];
            for node in page["nodes"]
                .as_array()
                .context("closing issues have no nodes")?
            {
                let url = node["url"].as_str().context("closing issue has no URL")?;
                let issue = crate::issue::IssueUrl::parse(url)?;
                if issues.insert(issue.identity()) {
                    closing_issues.push(issue);
                }
            }
            let info = &page["pageInfo"];
            if !info["hasNextPage"]
                .as_bool()
                .context("closing issues have no hasNextPage")?
            {
                break;
            }
            let next = info["endCursor"]
                .as_str()
                .context("closing issues have no endCursor")?;
            ensure!(
                after.as_deref() != Some(next),
                "closing issues cursor did not advance"
            );
            after = Some(next.to_owned());
        }
        Ok(closing_issues)
    }

    /// Closing issues are paged independently of comments. Never silently
    /// fall back to the body when GitHub failed to supply the issue links.
    /// Fails with [`crate::trust::UnusableClosingIssue`] before reading a
    /// linked closing issue whose author is not a Trusted account, or whose
    /// title or body an account that is not one has edited.
    pub fn review_input(
        &self,
        pr: &PullRequestUrl,
        snapshot: &ReviewPullRequest,
    ) -> Result<ReviewInput> {
        let mut markdown = format!(
            "# {}\n\n{}\n\n## Pull request body\n\n{}\n",
            snapshot.title, pr.url, snapshot.body
        );
        let closing_issues = self.closing_issues(pr)?;
        for issue in &closing_issues {
            if let Some(why) = crate::trust::closing_issue_trust(self, issue)? {
                return Err(crate::trust::UnusableClosingIssue::new(issue, why).into());
            }
        }
        for issue in &closing_issues {
            markdown.push_str("\n## Linked closing issue (Spec)\n\n");
            markdown.push_str(&self.issue_for_session(issue)?);
        }
        for (kind, suffix) in [
            ("issues", "comments"),
            ("pulls", "reviews"),
            ("pulls", "comments"),
        ] {
            let comments = self.gh_api_items(
                &format!(
                    "repos/{}/{kind}/{}/{suffix}?per_page=100",
                    pr.issue.repo_slug(),
                    pr.issue.number
                ),
                "",
            )?;
            for comment in comments {
                let association = comment["author_association"]
                    .as_str()
                    .context("PR comment has no author association")?;
                let login = comment["user"]["login"].as_str();
                let trusted = self.trusted_commenter(association, login)?;
                if let Some(login) = login.filter(|_| trusted) {
                    markdown.push_str(&format!(
                        "\n### Comment by @{login}\n\n{}\n",
                        comment["body"].as_str().unwrap_or("")
                    ));
                } else {
                    markdown.push_str("\n_A comment from an account that is not a Trusted account was left out._\n");
                }
            }
        }
        Ok(ReviewInput {
            markdown,
            body_alone: closing_issues.is_empty(),
            closing_issues,
        })
    }
}

/// The marker thirdshift appends is the comment's suffix. A marker earlier
/// in the session report must not decide which head was reviewed.
fn trailing_review_marker(body: &str) -> Option<ReviewMarker> {
    let body = body.trim_end();
    let start = body.rfind("<!-- thirdshift-review ")?;
    let after = &body[start + "<!-- thirdshift-review ".len()..];
    let (json, rest) = after.split_once("-->")?;
    if !rest.trim().is_empty() {
        return None;
    }
    serde_json::from_str(json.trim()).ok()
}

impl GitHub {
    /// Shared by explicit runs (which explain refusal) and author selection
    /// (which passes over ineligible pull requests).
    pub(crate) fn ensure_reviewable(
        &self,
        pr: &PullRequestUrl,
        node: &RestPullRequest,
    ) -> Result<()> {
        ensure!(
            !node.0["draft"]
                .as_bool()
                .context("pull request has no draft state")?,
            "pull request {} is a draft",
            pr.url
        );
        self.ensure_owned_and_trusted(pr, node)
    }

    fn ensure_owned_and_trusted(&self, pr: &PullRequestUrl, node: &RestPullRequest) -> Result<()> {
        fn text(value: &serde_json::Value) -> Result<&str> {
            value
                .as_str()
                .context("pull request metadata is missing text")
        }
        let head_repo = text(&node.0["head"]["repo"]["full_name"])?;
        let base_repo = text(&node.0["base"]["repo"]["full_name"])?;
        ensure!(
            head_repo.eq_ignore_ascii_case(base_repo)
                && base_repo.eq_ignore_ascii_case(&pr.issue.repo_slug()),
            "pull request {} is from a fork",
            pr.url
        );
        ensure!(
            self.trusted_commenter(text(&node.0["author_association"])?, node.author())?,
            "pull request {} author is not a Trusted account",
            pr.url
        );
        Ok(())
    }
}

const CLOSING_ISSUES: &str =
    "query ReviewClosingIssues($owner: String!, $repo: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      closingIssuesReferences(first: 100, after: $after) {
        nodes { url }
        pageInfo { hasNextPage endCursor }
      }
    }
  }
}";
