//! Fix Pass ordering and adoption under the pull request reservation.

use std::{cmp::Reverse, num::NonZeroU64};

use anyhow::Result;

use crate::github::GitHub;
use crate::launch::Launch;
use crate::review::{PullRequestUrl, Reservation};
use crate::worktree::Worktree;

pub(super) fn take(
    launch: &Launch,
    github: &GitHub,
    author: Option<&str>,
    behind: Option<NonZeroU64>,
    passed_over: &mut Vec<String>,
) -> Result<Option<(PullRequestUrl, Reservation)>> {
    let base = launch.base.name();
    let mut reserve = |pr: &PullRequestUrl, branch: &str, behind: Option<NonZeroU64>| {
        if github.fix_has_claimed_issue(pr)? {
            return Ok(None);
        }
        let git = launch.directory.git();
        if let Some(path) = Worktree::occupying_checkout(git, branch)? {
            let reason = format!(
                "passed over {}: head branch {} is checked out at {}",
                pr.url,
                branch,
                path.display()
            );
            crate::progress::step(&reason);
            passed_over.push(reason);
            return Ok(None);
        }
        let Some(held) = Reservation::take(git, github, pr)? else {
            return Ok(None);
        };
        let Some(current) = github.observe_fix_candidate(pr, base, author, true)? else {
            return Ok(None);
        };
        if current.branch != branch {
            return Ok(None);
        }
        if !current.needs_repair {
            let Some(behind) = behind else {
                return Ok(None);
            };
            if github.fix_commits_behind(pr, &current)? < behind.get() {
                return Ok(None);
            }
        }
        if github.fix_has_claimed_issue(pr)? {
            return Ok(None);
        }
        Ok::<_, anyhow::Error>(Some(held))
    };

    let mut without_repairs = Vec::new();
    for pr in github.fix_candidates(&launch.repo, base, author)? {
        let Some(candidate) = github.observe_fix_candidate(&pr, base, author, false)? else {
            continue;
        };
        if candidate.needs_repair {
            if let Some(held) = reserve(&pr, &candidate.branch, None)? {
                return Ok(Some((pr, held)));
            }
        } else if behind.is_some() {
            without_repairs.push((pr, candidate));
        }
    }

    let Some(behind) = behind else {
        return Ok(None);
    };
    let mut further_behind = Vec::new();
    for (pr, candidate) in without_repairs {
        let distance = github.fix_commits_behind(&pr, &candidate)?;
        if distance >= behind.get() {
            further_behind.push((distance, pr, candidate.branch));
        }
    }
    further_behind.sort_by_key(|(distance, pr, _)| (Reverse(*distance), pr.issue.number));
    for (_, pr, branch) in further_behind {
        if let Some(held) = reserve(&pr, &branch, Some(behind))? {
            return Ok(Some((pr, held)));
        }
    }
    Ok(None)
}
