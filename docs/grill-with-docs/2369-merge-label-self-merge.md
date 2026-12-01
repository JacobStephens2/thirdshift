# Grilling: #2369, make it so if an issue has the "merge" label it can be self-merged by tourbot

Issue: https://github.com/JacobStephens2/thirdshift/issues/2369
Research: GLOSSARY.md (**Self-merge**, **Trusted account**, **Claim**), docs/guide.md:1209 (`--merge`), fleet cron notes (tourbot Pickups and Fix run with no merge)

## Round 1 (answered)

**Q1.1 - What "self-merged by tourbot" means.** As I read it: a Pickup run on the tourbot repository whose **Ready issue** carries a `merge` label Self-merges, as if its command said `merge`. The feature would be thirdshift's, for any repository, and not specific to tourbot.

*Recommended:* Yes, a general thirdshift feature that you switch on for tourbot.

*Answer:* agree

**Q1.2 - Who may grant it.** The options:
- (a) Any **Trusted account**: the most recent `merge` labelling must be by one.
- (b) A list of logins for each repository in the **User config**, e.g. `[repos."owner/repo"] merge_label_from = ["JacobStephens2"]`. The labelling must be by one of them. An empty or missing list means the label does nothing.
- (c) Both: listed logins that are also Trusted accounts.

*Recommended:* (b). On tourbot, Trusted accounts include collaborators whose labels should not merge to production unreviewed. A list that is off by default makes the feature opt-in for each repository.

*Answer:* agree

**Q1.3 - Against `no-merge`.** Tourbot's Pickup and Fix lines run without merging. The options:
- (a) The label overrides a config default of `merge = false`. An explicit `no-merge` word on the command line still wins, so you'd drop `no-merge` from the tourbot Pickup lines to use it.
- (b) The label overrides `no-merge` too.

*Recommended:* (a). An explicit word on a command line should never lose to a label anyone in the list can add.

*Answer:* agree

**Q1.4 - Where the label counts.** The options:
- (a) Issues only. On a Spec, the Spec's label covers its whole Spec PR.
- (b) Issues and pull requests, so Review runs and Fix runs on PRs labelled `merge` merge them too, such as the `review --author hlieberman-bit` crons.

*Recommended:* (a) for now. That is what the issue asks, and pull-request runs already have `merge` in config. (b) can follow if you want it.

*Answer:* agree

**Q1.5 - When it is checked.** The labelling must be at the Claim and still on the issue immediately before the **Self-merge**, re-read then, as the Trusted-account edit check is. Taking the label off mid-run turns the end into ready for review. A title or body edit by an account that is not a Trusted account, after the labelling, cancels it.

*Recommended:* Yes, all three.

*Answer:* agree

**Q1.6 - Readiness.** Once settled, does this go straight to `ready-for-agent` as one Ticket?

*Recommended:* Yes. It is one decision point at Dispatch and one re-check before the Self-merge.

*Answer:* agree

## Settled by earlier answers (shout if any is wrong)

- A `merge` label on an issue makes its Run Self-merge, as if its command said `merge`. It is a general feature, switched on for each repository.
- Only logins in the repository's User config list count: `[merge] label_from = { "owner/repo" = [...] }`, a map keyed by repository like `email.to_by_repo`. The User config is per machine, so each Pickup host needs the entry. With no list, the label does nothing. The labelling that counts is the most recent one.
- An explicit `no-merge` word or flag beats the label, and the label beats a config default of `merge = false`. To use it on tourbot, drop `no-merge` from its Pickup lines.
- Issues only. A Spec's label covers its Spec PR. Labels on pull requests do nothing for now.
- The label is checked at the Claim and re-read immediately before the Self-merge. Removing it mid-run ends the Run ready for review. A title or body edit by an account that isn't a Trusted account, after the labelling, cancels it.
- Every other Self-merge guard still applies: a merge hold, a protected path, an unaddressed Security finding, and a review required.
- Done: one Ticket, labelled `ready-for-agent`.

## Research results (2026-12-01)

- No label-driven merge exists today. Merging comes from the `merge` word or flag, or `[review] merge` / `merge.always` in the User config. Confirmed by docs/guide.md and GLOSSARY.md.

## Waiting on research

- None.
