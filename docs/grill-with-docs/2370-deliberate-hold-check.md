# Grilling: #2370, A deliberately red hold check ends a Pickup run as agent-failed and trips the Failure limit

Issue: https://github.com/JacobStephens2/thirdshift/issues/2370
Research: triage comment on the issue (src/ci.rs:151, src/delivery/repair_loop.rs:415, src/claim.rs:519, src/github/review.rs:103), ADR 0008, GLOSSARY.md (**Failure limit**, **Self-merge**)

## Round 1 (open)

**Q1.1 - How a hold is declared.** The options:
- (a) Repository-scoped **User config**, naming the hold check and its hold label, e.g. `[repos."owner/repo".hold] check = "sign-off", label = "hold"`. A red check counts as a hold only when the open PR carries the label on its current head.
- (b) A cron word, `hold-check <name>`, for each Pass.
- (c) A general rule: a Repair that changes nothing and leaves only checks that ran no tests ends ready for review.

*Recommended:* (a). A hold belongs to the repository, not to the Pass, and every Run on that repository must agree on it, including Ticket runs started on an Issue URL. (c) would hide real failures, as the triage notes.

*Answer:* 

**Q1.2 - Identifying the check.** The options:
- (a) Check name plus label. Nothing else.
- (b) Check name, label and the producing App (default `github-actions`), so a check of the same name from another source can't stand in for the hold.

*Recommended:* (a). Only a Trusted account can add the label, and a forged hold can only stop the factory, never merge anything. The App adds config for little gain.

*Answer:* 

**Q1.3 - The name and the outcome.** I propose a Glossary term, **Sign-off hold**. Write access is needed to add its label, and the factory leaves it in place. When the Sign-off hold accounts for every red check and the rest are green, the Run ends **ready for review, waiting on sign-off**:
- the Claim comes off with nothing put back, as for a ready PR;
- no `agent-failed`;
- no Repair, Check re-run or Self-merge for that check;
- a Self-merge asked for is held with the PR ready, as a merge hold is today.

The Inbox shows it under Ready for review, with the hold named.

*Recommended:* Yes, with this name and outcome. It is "merge hold" with a different trigger, so the vocabulary stays small. Say if "Sign-off hold" clashes with how you talk about it.

*Answer:* 

**Q1.4 - A Sign-off hold inside a Spec run.** A Spec run's Spec PR has to merge to reach its goal. The options:
- (a) A Spec PR held only by a Sign-off hold ends as a Spec run that is only waiting on a person: `ready-for-agent` goes back on the Spec, without `agent-failed`, and the next Pickup picks it up again after sign-off.
- (b) The Spec run ends ready for review on its Spec PR, like a Ticket run.

*Recommended:* (b). A Spec PR waiting only on sign-off is finished work, so the Spec doesn't keep coming back to Pickup. A Ticket PR that merges into the Issue branch inside the Spec run runs that repository's CI only when the hold label is on it, and the factory never adds the label, so a held Ticket can't happen there.

*Answer:* 

**Q1.5 - The Fix Pass.** Should a Fix Pass skip a PR whose only red check is a Sign-off hold, and keep PRs with real failures or conflicts eligible, using the same decision (the triage's second Ticket)?

*Recommended:* Yes. Otherwise every Fix Pass takes the held PR first and fails on it.

*Answer:* 

**Q1.6 - Readiness.** Once settled, does this go to `/to-spec` and then `/to-tickets` (Delivery and Claim, then Fix Pass eligibility)?

*Recommended:* Yes. There are two ordered pieces and an ADR 0008 exception to record. I'd write that exception as a short ADR: it is surprising without context, it was a real trade-off, and it is hard to walk back once repositories rely on it.

*Answer:* 

## Settled by earlier answers (shout if any is wrong)

- None yet.

## Research results (2026-12-01)

- Delivery treats any red check as CI red and starts a CI-fix Repair. A Repair that leaves the head unchanged is a Declined CI fix, so the Claim fails with `agent-failed`. Confirmed by the triage investigation's source references.

## Waiting on research

- None.
