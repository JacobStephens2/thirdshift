//! Fix Pass ordering and adoption under the pull request reservation.

use std::{cmp::Reverse, num::NonZeroU64, path::Path};

use anyhow::Result;

use crate::config::SignOffHold;
use crate::github::GitHub;
use crate::github::review::{FixCandidate, ListedPullRequest};
use crate::launch::Launch;
use crate::logs::{self, PullRequestAttribution};
use crate::review::{PullRequestUrl, Reservation};
use crate::worktree::Worktree;

pub(super) fn take(
    launch: &Launch,
    github: &GitHub,
    author: Option<&str>,
    behind: Option<NonZeroU64>,
    sign_off_hold: Option<&SignOffHold>,
    hold_logs: Option<&Path>,
    passed_over: &mut Vec<String>,
) -> Result<Option<(ListedPullRequest, Reservation)>> {
    let mut pass = Pass {
        launch,
        github,
        author,
        sign_off_hold,
        hold_logs,
        passed_over,
    };

    let holds = pass.read_holds()?;
    let mut without_repairs = Vec::new();
    let base = launch.base.name();
    for listed in github.fix_candidates(&launch.repo, base, author)? {
        let pr = &listed.pr;
        let Some(candidate) = pass.observe(pr, false, holds.as_ref())? else {
            continue;
        };
        if candidate.needs_repair {
            match pass.reserve(pr, &candidate.branch, None)? {
                Recheck::Held(held) => return Ok(Some((listed, held))),
                Recheck::Recovered(current) if behind.is_some() => {
                    without_repairs.push((listed, current));
                }
                Recheck::Recovered(_) | Recheck::Unavailable => {}
            }
        } else if behind.is_some() && pass.checkout_is_free(pr, &candidate.branch)? {
            without_repairs.push((listed, candidate));
        }
    }

    let Some(behind) = behind else {
        return Ok(None);
    };
    let mut further_behind = Vec::new();
    for (listed, candidate) in without_repairs {
        let distance = github.fix_commits_behind(&listed.pr, &candidate)?;
        if distance >= behind.get() {
            further_behind.push((distance, listed, candidate.branch));
        }
    }
    further_behind
        .sort_by_key(|(distance, listed, _)| (Reverse(*distance), listed.pr.issue.number));
    for (_, listed, branch) in further_behind {
        if let Recheck::Held(held) = pass.reserve(&listed.pr, &branch, Some(behind))? {
            return Ok(Some((listed, held)));
        }
    }
    Ok(None)
}

struct Pass<'a> {
    launch: &'a Launch,
    github: &'a GitHub,
    author: Option<&'a str>,
    sign_off_hold: Option<&'a SignOffHold>,
    hold_logs: Option<&'a Path>,
    passed_over: &'a mut Vec<String>,
}

enum Recheck {
    Held(Reservation),
    Recovered(FixCandidate),
    Unavailable,
}

impl Pass<'_> {
    fn read_holds(&self) -> Result<Option<PullRequestAttribution>> {
        self.hold_logs
            .map(|logs_dir| logs::self_merge_check_holds(logs_dir, &self.launch.repo))
            .transpose()
    }

    fn observe(
        &self,
        pr: &PullRequestUrl,
        reserved: bool,
        holds: Option<&PullRequestAttribution>,
    ) -> Result<Option<FixCandidate>> {
        self.github.observe_fix_candidate(
            pr,
            self.launch.base.name(),
            self.author,
            reserved,
            self.sign_off_hold,
            holds.is_some_and(|holds| holds.self_merge_check_held(&pr.url)),
        )
    }

    fn checkout_is_free(&mut self, pr: &PullRequestUrl, branch: &str) -> Result<bool> {
        let git = self.launch.directory.git();
        let Some(path) = Worktree::occupying_checkout(git, branch)? else {
            return Ok(true);
        };
        let reason = format!(
            "passed over {}: head branch {} is checked out at {}",
            pr.url,
            branch,
            path.display()
        );
        crate::progress::step(&reason);
        self.passed_over.push(reason);
        Ok(false)
    }

    fn reserve(
        &mut self,
        pr: &PullRequestUrl,
        branch: &str,
        behind: Option<NonZeroU64>,
    ) -> Result<Recheck> {
        if self.github.fix_has_claimed_issue(pr)? || !self.checkout_is_free(pr, branch)? {
            return Ok(Recheck::Unavailable);
        }
        let git = self.launch.directory.git();
        let Some(held) = Reservation::take(git, self.github, pr)? else {
            return Ok(Recheck::Unavailable);
        };
        let holds = self.read_holds()?;
        let Some(current) = self.observe(pr, true, holds.as_ref())? else {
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
            if self.github.fix_commits_behind(pr, &current)? < behind.get() {
                return Ok(Recheck::Unavailable);
            }
        }
        if self.github.fix_has_claimed_issue(pr)? {
            return Ok(Recheck::Unavailable);
        }
        Ok(Recheck::Held(held))
    }
}
