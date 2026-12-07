//! Observations and effects used by Fix Pass selection.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::git::Git;
use crate::github::review::RestPullRequest;
use crate::github::{Check, GitHub, PrSnapshot};
use crate::issue::{IssueUrl, Repo};
use crate::labels::Labels;
use crate::review::{PullRequestUrl, Reservation};
use crate::worktree::Worktree;

pub(super) trait Adapter {
    type Reservation;

    fn trusted_login(&self, repo: &Repo, login: &str) -> Result<bool>;
    fn open_pull_requests(&self, repo: &Repo) -> Result<Vec<RestPullRequest>>;
    fn rest_pull_request(&self, pr: &PullRequestUrl) -> Result<RestPullRequest>;
    fn ensure_reviewable(&self, pr: &PullRequestUrl, rest: &RestPullRequest) -> Result<()>;
    fn snapshot(&self, pr: &PullRequestUrl, label: Option<&str>) -> Result<Option<PrSnapshot>>;
    fn checks_on(&self, pr: &PullRequestUrl, head: &str) -> Result<Vec<Check>>;
    fn commits_behind(&self, pr: &PullRequestUrl, head: &str, base: &str) -> Result<u64>;
    fn closing_issues(&self, pr: &PullRequestUrl) -> Result<Vec<IssueUrl>>;
    fn issue_labels(&self, issue: &IssueUrl) -> Result<Labels>;
    fn self_merge_check_holds(&self, path: &Path, repo: &Repo) -> Result<impl Fn(&str) -> bool>;
    fn occupying_checkout(&self, branch: &str) -> Result<Option<PathBuf>>;
    fn reserve(&self, pr: &PullRequestUrl) -> Result<Option<Self::Reservation>>;
}

pub(super) struct Live<'a> {
    pub(super) git: &'a Git,
    pub(super) github: &'a GitHub,
}

impl Adapter for Live<'_> {
    type Reservation = Reservation;

    fn trusted_login(&self, repo: &Repo, login: &str) -> Result<bool> {
        self.github.trusted_login(repo, login)
    }

    fn open_pull_requests(&self, repo: &Repo) -> Result<Vec<RestPullRequest>> {
        self.github.open_pull_requests(&repo.slug())
    }

    fn rest_pull_request(&self, pr: &PullRequestUrl) -> Result<RestPullRequest> {
        self.github.rest_pull_request(pr)
    }

    fn ensure_reviewable(&self, pr: &PullRequestUrl, rest: &RestPullRequest) -> Result<()> {
        self.github.ensure_reviewable(pr, rest)
    }

    fn snapshot(&self, pr: &PullRequestUrl, label: Option<&str>) -> Result<Option<PrSnapshot>> {
        self.github
            .pr_snapshot_requiring_label(&pr.issue, &pr.issue.number.to_string(), label)
    }

    fn checks_on(&self, pr: &PullRequestUrl, head: &str) -> Result<Vec<Check>> {
        self.github.checks_on(&pr.issue, head)
    }

    fn commits_behind(&self, pr: &PullRequestUrl, head: &str, base: &str) -> Result<u64> {
        self.github
            .commits_behind(&pr.issue.repo_slug(), head, base)
    }

    fn closing_issues(&self, pr: &PullRequestUrl) -> Result<Vec<IssueUrl>> {
        self.github.closing_issues(pr)
    }

    fn issue_labels(&self, issue: &IssueUrl) -> Result<Labels> {
        self.github.issue_labels(issue)
    }

    fn self_merge_check_holds(&self, path: &Path, repo: &Repo) -> Result<impl Fn(&str) -> bool> {
        let holds = crate::logs::self_merge_check_holds(path, repo)?;
        Ok(move |url: &str| holds.reason(url).is_some())
    }

    fn occupying_checkout(&self, branch: &str) -> Result<Option<PathBuf>> {
        Worktree::occupying_checkout(self.git, branch)
    }

    fn reserve(&self, pr: &PullRequestUrl) -> Result<Option<Reservation>> {
        Reservation::take(self.git, self.github, pr)
    }
}
