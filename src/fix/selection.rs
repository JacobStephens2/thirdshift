//! Choose and reserve an eligible pull request for a Fix Pass.

use std::{cmp::Reverse, num::NonZeroU64, path::Path};

use anyhow::{Context, Result, ensure};

use crate::claim::IN_PROGRESS;
use crate::config::SignOffHold;
use crate::github::review::{ListedPullRequest, RestPullRequest};
use crate::github::{GitHub, Mergeable, PrState};
use crate::issue::Repo;
use crate::launch::Launch;
use crate::pull_request::settled_hold_snapshot;
use crate::review::{PullRequestUrl, Reservation};
use crate::{ci, progress};

mod adapter;
#[cfg(test)]
mod tests;

use adapter::{Adapter, Live};

pub(super) fn take(
    launch: &Launch,
    github: &GitHub,
    author: Option<&str>,
    behind: Option<NonZeroU64>,
    sign_off_hold: Option<&SignOffHold>,
    hold_logs: Option<&Path>,
    passed_over: &mut Vec<String>,
) -> Result<Option<(ListedPullRequest, Reservation)>> {
    let adapter = Live {
        git: launch.directory.git(),
        github,
    };
    Pass {
        adapter: &adapter,
        repo: &launch.repo,
        base: launch.base.name(),
        author,
        behind,
        sign_off_hold,
        hold_logs,
    }
    .take(passed_over)
}

struct Pass<'a, A> {
    adapter: &'a A,
    repo: &'a Repo,
    base: &'a str,
    author: Option<&'a str>,
    behind: Option<NonZeroU64>,
    sign_off_hold: Option<&'a SignOffHold>,
    hold_logs: Option<&'a Path>,
}

struct Candidate {
    branch: String,
    needs_repair: bool,
    head: String,
    base_commit: Option<String>,
}

enum Recheck<R> {
    Held(R),
    Recovered(Candidate),
    Unavailable,
}

impl<A: Adapter> Pass<'_, A> {
    fn take(
        &self,
        passed_over: &mut Vec<String>,
    ) -> Result<Option<(ListedPullRequest, A::Reservation)>> {
        let holds = self.read_holds()?;
        let mut without_repairs = Vec::new();
        for listed in self.list_candidates()? {
            let pr = &listed.pr;
            let held = holds.as_ref().is_some_and(|holds| holds(&pr.url));
            let Some(candidate) = self.observe(pr, false, held)? else {
                continue;
            };
            if candidate.needs_repair {
                match self.reserve(pr, &candidate.branch, None, passed_over)? {
                    Recheck::Held(held) => return Ok(Some((listed, held))),
                    Recheck::Recovered(current) if self.behind.is_some() => {
                        without_repairs.push((listed, current));
                    }
                    Recheck::Recovered(_) | Recheck::Unavailable => {}
                }
            } else if self.behind.is_some()
                && self.checkout_is_free(pr, &candidate.branch, passed_over)?
            {
                without_repairs.push((listed, candidate));
            }
        }

        let Some(behind) = self.behind else {
            return Ok(None);
        };
        let mut further_behind = Vec::new();
        for (listed, candidate) in without_repairs {
            let distance = self.commits_behind(&listed.pr, &candidate)?;
            if distance >= behind.get() {
                further_behind.push((distance, listed, candidate.branch));
            }
        }
        further_behind
            .sort_by_key(|(distance, listed, _)| (Reverse(*distance), listed.pr.issue.number));
        for (_, listed, branch) in further_behind {
            if let Recheck::Held(held) =
                self.reserve(&listed.pr, &branch, Some(behind), passed_over)?
            {
                return Ok(Some((listed, held)));
            }
        }
        Ok(None)
    }

    fn list_candidates(&self) -> Result<Vec<ListedPullRequest>> {
        if let Some(author) = self.author {
            ensure!(
                self.adapter.trusted_login(self.repo, author)?,
                "{author} is not a Trusted account on {}",
                self.repo.slug()
            );
        }
        let mut listed = Vec::new();
        for rest in self.adapter.open_pull_requests(self.repo)? {
            let pr = rest.url()?;
            if self.eligible(&pr, &rest, false)? {
                listed.push(ListedPullRequest {
                    pr,
                    body: rest.body().into(),
                });
            }
        }
        listed.sort_by_key(|listed| listed.pr.issue.number);
        Ok(listed)
    }

    fn eligible(
        &self,
        pr: &PullRequestUrl,
        rest: &RestPullRequest,
        reserved: bool,
    ) -> Result<bool> {
        Ok(rest.is_open()
            && rest.base() == Some(self.base)
            && !rest.is_release_bump()
            && self.author.is_none_or(|author| {
                rest.author()
                    .is_some_and(|login| login.eq_ignore_ascii_case(author))
            })
            && self.adapter.ensure_reviewable(pr, rest).is_ok()
            && (reserved || !rest.labels()?.has(IN_PROGRESS)))
    }

    fn read_holds(&self) -> Result<Option<impl Fn(&str) -> bool + '_>> {
        self.hold_logs
            .map(|path| self.adapter.self_merge_check_holds(path, self.repo))
            .transpose()
    }

    fn observe(
        &self,
        pr: &PullRequestUrl,
        reserved: bool,
        self_merge_check_held: bool,
    ) -> Result<Option<Candidate>> {
        let rest = self.adapter.rest_pull_request(pr)?;
        if !self.eligible(pr, &rest, reserved)? {
            return Ok(None);
        }
        let observe = |label| {
            Ok(self.adapter.snapshot(pr, label)?.filter(|snapshot| {
                snapshot.pr.state == PrState::Open
                    && !snapshot.pr.is_draft
                    && !snapshot.from_fork
                    && snapshot.pr.base == self.base
                    && Some(snapshot.head_commit.as_str()) == rest.head_commit()
            }))
        };
        let Some(snapshot) = observe(None)? else {
            return Ok(None);
        };
        let mut needs_repair = if snapshot.mergeable == Mergeable::No {
            true
        } else {
            let checks = self.adapter.checks_on(pr, &snapshot.head_commit)?;
            let listing = ci::Listing::new(&checks);
            if let Some(hold) = self
                .sign_off_hold
                .filter(|hold| listing.only_sign_off_is_red(hold))
            {
                // Confirm the label after reading CI. A conflict still needs Repair.
                let current = settled_hold_snapshot(&snapshot.head_commit, || {
                    observe(Some(hold.label.as_str()))
                })?;
                if current.is_none_or(|current| {
                    current.has_required_label && current.mergeable != Mergeable::No
                }) {
                    return Ok(None);
                }
            }
            listing.state() == ci::State::Red
        };
        if self_merge_check_held && !needs_repair {
            // A recorded hold rules out behind-only work. Unknown mergeability
            // can still settle as a conflict.
            needs_repair = snapshot.mergeable == Mergeable::Unknown
                && settled_hold_snapshot(&snapshot.head_commit, || observe(None))?
                    .is_some_and(|current| current.mergeable == Mergeable::No);
            if !needs_repair {
                return Ok(None);
            }
        }
        Ok(Some(Candidate {
            branch: snapshot.pr.head,
            needs_repair,
            head: snapshot.head_commit,
            base_commit: rest.base_commit().map(String::from),
        }))
    }

    fn commits_behind(&self, pr: &PullRequestUrl, candidate: &Candidate) -> Result<u64> {
        let base = candidate
            .base_commit
            .as_deref()
            .context("pull request has no Base branch commit")?;
        self.adapter
            .commits_behind(pr, &candidate.head, base)
            .with_context(|| format!("cannot compare the head and Base branch of {}", pr.url))
    }

    fn closing_issue_is_claimed(&self, pr: &PullRequestUrl) -> Result<bool> {
        for issue in self.adapter.closing_issues(pr)? {
            if self.adapter.issue_labels(&issue)?.has(IN_PROGRESS) {
                progress::step(format_args!(
                    "skipping #{} ({}): closing issue #{} ({}) has an in-progress Claim from a live Command",
                    pr.issue.number, pr.url, issue.number, issue.url
                ));
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn checkout_is_free(
        &self,
        pr: &PullRequestUrl,
        branch: &str,
        passed_over: &mut Vec<String>,
    ) -> Result<bool> {
        let Some(path) = self.adapter.occupying_checkout(branch)? else {
            return Ok(true);
        };
        let reason = format!(
            "passed over {}: head branch {} is checked out at {}",
            pr.url,
            branch,
            path.display()
        );
        progress::step(&reason);
        passed_over.push(reason);
        Ok(false)
    }

    fn reserve(
        &self,
        pr: &PullRequestUrl,
        branch: &str,
        behind: Option<NonZeroU64>,
        passed_over: &mut Vec<String>,
    ) -> Result<Recheck<A::Reservation>> {
        if self.closing_issue_is_claimed(pr)? || !self.checkout_is_free(pr, branch, passed_over)? {
            return Ok(Recheck::Unavailable);
        }
        let Some(held) = self.adapter.reserve(pr)? else {
            return Ok(Recheck::Unavailable);
        };
        let holds = self.read_holds()?;
        let self_merge_check_held = holds.as_ref().is_some_and(|holds| holds(&pr.url));
        let Some(current) = self.observe(pr, true, self_merge_check_held)? else {
            return Ok(Recheck::Unavailable);
        };
        if current.branch != branch {
            return Ok(Recheck::Unavailable);
        }
        if !current.needs_repair {
            let Some(behind) = behind else {
                // Its CI or mergeability changed since we decided which tier to try.
                return Ok(Recheck::Recovered(current));
            };
            if self.commits_behind(pr, &current)? < behind.get() {
                return Ok(Recheck::Unavailable);
            }
        }
        if self.closing_issue_is_claimed(pr)? {
            return Ok(Recheck::Unavailable);
        }
        Ok(Recheck::Held(held))
    }
}
