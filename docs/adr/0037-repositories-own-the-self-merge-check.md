# Repositories own the Self-merge check

A repository can configure one command to run immediately before a Self-merge
into its Base branch. A successful exit allows the merge request. A nonzero
exit, start failure or timeout leaves the pull request ready for review. The
check receives the current and first-observed pull request bodies so the
repository can apply its own policy and recognize a changed declaration.

The checkout for an Issue branch can change during a Run. Read a repository
command directly from the tip of the Base branch on origin, and execute the
copy in Command scratch. An operator can also name an absolute host path
outside worktrees and share it across repositories. The last readiness
observation binds the check to the head and body being considered. GitHub
guards the head at the merge request. A body edit detected in the final
observation holds the PR, and GitHub offers no atomic expected-body guard
after that observation.

[ADR 0035](0035-a-sign-off-hold-is-ready-for-review-past-one-named-red-check.md)
still governs Sign-off holds. The Self-merge check runs once CI and the other
merge checks have cleared. Tickets landing in a Spec branch bypass it. The
Spec PR runs it before landing in the Base branch.

## Considered options

- Teach `thirdshift-pr` to write Release Lanes and thirdshift to parse them.
  Repositories own what their declarations mean and how their rules evolve.
- Ship a built-in Door-only hold. Wait until several repositories run the same
  check before promoting a lane or Door rule into thirdshift.
- Run the command from the Issue branch. That would let a Run change the
  policy deciding whether its own branch may merge.
- Use a Custom process `command` Step. Delivery and Self-merge share a Repair
  loop, and the catalogue puts no command Step between them. Built-in
  processes also need the same check.
