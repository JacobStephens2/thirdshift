# Grilling: #2365, Let a Pass trust named bot accounts, such as a team's own intake App

Issue: https://github.com/JacobStephens2/thirdshift/issues/2365
Research: triage comment on the issue (src/triage/pass.rs:79, src/trust.rs:134, src/sandbox/triage.rs:140), #1725 (open, ready-for-human: a Triage session can label its own issue with the user's gh login), GLOSSARY.md (**Trusted account**)

## Round 1 (open)

**Q1.1 - Automate, or keep the manual route.** The triage recommends keeping intake issues manual until a Triage session that reads user-submitted text can't use host secrets or GitHub write credentials. The options:
- (a) Automate in two ordered Tickets: first isolate the session (read-only repository access, with publishing left to thirdshift), then add the author exception.
- (b) Keep it manual: document `thirdshift triage <Issue URL>` and re-filing, and close this issue.
- (c) Add the exception now, with no isolation.

*Recommended:* (a). Tourbot intake is steady, and (c) hands strangers' text to a session that holds your `gh` login, which is #1725's hole made wider.

*Answer:* 

**Q1.2 - Relation to #1725.** #1725 is the same boundary seen from the other side: today's Triage session can label its own issue with your login. The options:
- (a) The isolation Ticket here closes #1725 too, so #1725 folds into this Spec.
- (b) Keep them separate.

*Recommended:* (a), if the isolated session is also the one every Triage run uses, not only bot-authored ones.

*Answer:* 

**Q1.3 - Which Passes.** Is the exception for Triage Passes only, with Pickup, Spec runs and Issue URL runs keeping the fixed rule?

*Recommended:* Yes, Triage only.

*Answer:* 

**Q1.4 - What a Triage run may do with such an issue.** Limit it to `ready-for-human`, even with automatic readiness on: no `ready-for-agent`, no `needs-info` (the bot can't answer), no `wontfix`.

*Recommended:* Yes, `ready-for-human` only, with its triage comment.

*Answer:* 

**Q1.5 - Shape and matching.** `trust-author <login>` is a repeatable cron word on the Triage Pass with no User config setting, as `skip-author` is. It matches the whole login case-insensitively, keeping `[bot]` as part of the login. The Pass applies it at every trust recheck, and the Activity log records the issue and the login whenever the word was needed.

*Recommended:* Yes, all of it.

*Answer:* 

**Q1.6 - Readiness.** Once settled, does this go to `/to-spec` and then `/to-tickets`?

*Recommended:* Yes. There are two ordered Tickets, and the isolation one is security-sensitive.

*Answer:* 

## Settled by earlier answers (shout if any is wrong)

- None yet.

## Research results (2026-12-01)

- The Triage Pass checks trust at selection, after reservation, before the session and before publishing, so only an exception honored at every one of those checks would work. Confirmed by the triage investigation's source references.
- #1725 is open and labelled `ready-for-human`. Confirmed by `gh issue view 1725`.

## Waiting on research

- None.
