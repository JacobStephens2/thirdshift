# Grilling: #2364, make something like `thirdshift merge-latest` which can keep pull requests updated with the latest from master

Issue: https://github.com/JacobStephens2/thirdshift/issues/2364
Research: GLOSSARY.md (**Fix run**, **Repair loop**, **Merge conflict**)

## Round 1 (answered)

**Q1.1 - A new command, or the Fix Pass.** A **Fix run** already does the work: each round of its **Repair loop** merges the **Base branch** in, pushes, watches CI, and starts a **Repair** only on a conflict or red CI. What it lacks is a reason to pick a PR that is green and only behind: the Fix Pass skips "green or absent CI without a Merge conflict". The options:
- (a) A Fix Pass word, `behind <n>`, that also makes a PR eligible when it is at least `n` commits behind its Base branch.
- (b) A new command, `thirdshift merge-latest`, that merges the Base branch into every eligible PR mechanically, with no sessions, and leaves conflicts to the Fix Pass.

*Recommended:* (a). It reuses eligibility, reservation, Trusted-account checks and Repair. (b) duplicates them and needs Repair anyway once a merge conflicts.

*Answer:* agree

**Q1.2 - The threshold.** Each update re-runs CI on that PR, so merging on every commit to main multiplies CI across the open PRs. The options:
- (a) `n` is required, with no default. You pick it per cron line, e.g. `behind 25`.
- (b) A default such as 25 commits.
- (c) Any PR behind at all.

*Recommended:* (a). The right number depends on the repository's CI cost, and a cron line states it plainly.

*Answer:* agree, and this should alternatively be settable in User config

**Q1.3 - Which PRs.** The Fix Pass's existing eligibility: open, non-draft, same-repository PRs by Trusted accounts, `--author` to narrow it, release bump PRs skipped. Fix runs push merge commits to the PR branches of people's own PRs as well as the factory's.

*Recommended:* Yes, the same eligibility. If you'd rather it touch only factory branches (`issue-<n>`), say so.

*Answer:* agree

**Q1.4 - Order.** When a Pass has several eligible PRs, the ones with conflicts or red CI go first, then the furthest behind. Today's order is lowest number first.

*Recommended:* Yes. Broken PRs matter more than stale ones.

*Answer:* agree

**Q1.5 - Readiness.** Once settled, does this go straight to `ready-for-agent` as one Ticket?

*Recommended:* Yes. It is one eligibility rule and one ordering rule, plus guide text.

*Answer:* agree

## Round 2 (answered)

**Q2.1 - The User config setting.** Q1.2 adds a User config setting next to the cron word. Proposed, following the maps keyed by repository that `email.to_by_repo` uses: `[fix] behind = { "owner/repo" = 25 }`. Every Fix Pass on that repository on that machine (the User config is per machine) then also takes PRs at least that far behind. A `behind <n>` cron word overrides it for one Pass, and `behind 0` turns it off for that Pass.

*Recommended:* Yes.

*Answer:* agree

## Settled by earlier answers (shout if any is wrong)

- A Fix Pass also takes a PR that is at least `n` commits behind its Base branch, through the usual Repair loop. It merges the Base branch in with a merge commit, and a session starts only on a conflict or red CI.
- `n` has no built-in default: without the word or the setting, the Fix Pass works as today.
- The eligibility is otherwise unchanged: non-draft, same-repository PRs by Trusted accounts, `--author` to narrow, release bump PRs skipped. People's own PRs are included.
- Order: conflicts and red CI first, then the furthest behind.
- `[fix] behind = { "owner/repo" = n }` in the User config, per machine. A `behind <n>` cron word overrides it for one Pass, and `behind 0` turns it off for that Pass (Q2.1).
- Done: one Ticket, labelled `ready-for-agent`.

## Research results (2026-12-01)

- The Fix Pass picks only PRs with a Merge conflict or CI red. The Repair loop merges the Base branch in each round, with a merge commit, not a rebase. Confirmed by GLOSSARY.md (**Fix run**, **Repair loop**).

## Waiting on research

- None.
