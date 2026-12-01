# A Sign-off hold is ready for review past one named red check

This ADR records the decision ahead of implementation in [Spec #2376](https://github.com/JacobStephens2/thirdshift/issues/2376).

Some repositories hold user-visible changes for sign-off with a required check. The check fails on purpose while a hold label is on the pull request, and goes green on the same head once a person removes the label. thirdshift read that deliberate failure as CI red. It started a CI-fix Repair that found nothing to fix and ended the Run as a Declined CI fix with `agent-failed`. Three of those reached the **Failure limit**, which blocks Pickup and Triage Passes on that repository (#2370). The fix is a **Sign-off hold**: for a repository the **User config** names, a check plus a label. A red check counts as a Sign-off hold only when it is that check, the open pull request carries that label on its current head, and every other check is green. The Run then ends ready for review, waiting on sign-off, with no Repair, no Check re-run, no `agent-failed` and no Self-merge. This is the one exception to [ADR 0008](0008-inherited-failures-fail-the-run.md)'s rule that no pull request is marked ready past red CI.

## Considered Options

- **A cron word on each Pass** (`hold-check <name>`). Rejected: a hold belongs to the repository, and every Run on it has to agree, Ticket runs started on an Issue URL included.
- **Any Repair that changes nothing, leaving only checks that ran no tests, ends ready for review.** Rejected: an unchanged Repair head also leaves genuine failures behind, so it would mark broken work ready.
- **Match the check's producing App as well as its name.** Rejected: only an account with write access can add the label, and a forged hold can only stop the factory, never merge anything.
- **Leave it to the repository** to make the gate pending or neutral. Rejected as the only answer: it is the repository's choice, and thirdshift cannot assume it.

## Consequences

- "Ready for review" still means the factory stands behind the code. Every check that tests the code is green, and the one red check is a person's decision, named in the Run's outcome and in the Inbox.
- A Sign-off hold with any other red check follows the usual CI handling. If the pull request has a Merge conflict, the usual conflict handling applies.
- A Spec run whose Spec PR is held only by a Sign-off hold ends ready for review. A Fix Pass passes over a pull request held only by one.
- The User config is per machine, so every host that runs on the repository needs the entry. A host without it behaves as before.
