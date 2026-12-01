# Grilling: #2365, Let a Pass trust named bot accounts, such as a team's own intake App

Issue: https://github.com/JacobStephens2/thirdshift/issues/2365
Research: triage comment on the issue (src/triage/pass.rs:79, src/trust.rs:134, src/sandbox/triage.rs:140), #1725 (open, ready-for-human: a Triage session can label its own issue with the user's gh login), GLOSSARY.md (**Trusted account**)

## Round 1 (answered)

**Q1.1 - Automate, or keep the manual route.** The triage recommends keeping intake issues manual until a Triage session that reads user-submitted text can't use host secrets or GitHub write credentials. The options:
- (a) Automate in two ordered Tickets: first isolate the session (read-only repository access, with publishing left to thirdshift), then add the author exception.
- (b) Keep it manual: document `thirdshift triage <Issue URL>` and re-filing, and close this issue.
- (c) Add the exception now, with no isolation.

*Recommended:* (a). Tourbot intake is steady, and (c) hands strangers' text to a session that holds your `gh` login, which is #1725's hole made wider.

*Answer:* agree

**Q1.2 - Relation to #1725.** #1725 is the same boundary seen from the other side: today's Triage session can label its own issue with your login. The options:
- (a) The isolation Ticket here closes #1725 too, so #1725 folds into this Spec.
- (b) Keep them separate.

*Recommended:* (a), if the isolated session is also the one every Triage run uses, not only bot-authored ones.

*Answer:* agree

**Q1.3 - Which Passes.** Is the exception for Triage Passes only, with Pickup, Spec runs and Issue URL runs keeping the fixed rule?

*Recommended:* Yes, Triage only.

*Answer:* the exception should apply to Triage Passes, Pickup runs, Spec runs, and Issue URL runs

**Q1.4 - What a Triage run may do with such an issue.** Limit it to `ready-for-human`, even with automatic readiness on: no `ready-for-agent`, no `needs-info` (the bot can't answer), no `wontfix`.

*Recommended:* Yes, `ready-for-human` only, with its triage comment.

*Answer:* There should be a flag and or User Config setting that lets triage runs from this kind of issue get to ready-for-agent, needs-info, ready-for-human, or wontfix

**Q1.5 - Shape and matching.** `trust-author <login>` is a repeatable cron word on the Triage Pass with no User config setting, as `skip-author` is. It matches the whole login case-insensitively, keeping `[bot]` as part of the login. The Pass applies it at every trust recheck, and the Activity log records the issue and the login whenever the word was needed.

*Recommended:* Yes, all of it.

*Answer:* agree

**Q1.6 - Readiness.** Once settled, does this go to `/to-spec` and then `/to-tickets`?

*Recommended:* Yes. There are two ordered Tickets, and the isolation one is security-sensitive.

*Answer:* agree

## Round 2 (answered)

**Q2.1 - Implementation sessions on intake text.** Q1.3 extends the exception to Pickup runs, Spec runs and Issue URL runs, and Q1.4 lets Triage reach `ready-for-agent`. Together they make an unattended path: someone types into Tourbot Help, the intake App files the issue, Triage labels it `ready-for-agent`, and a Pickup run implements it. An implement session runs as your OS account with sudo, your `gh` login and open network, and it pushes and opens its pull request itself (see Research results). The Triage isolation from Q1.1 doesn't cover that session. #1486 (run isolation, its grill still on Round 1) is where per-Run tokens and sandboxes for implement sessions are being shaped. The options:
- (a) Ship it all now. Each repository's config opts in, and nothing Self-merges unattended (Q2.2) to limit the damage.
- (b) Ship Triage and Issue URL runs now: an Issue URL run is you starting it after reading the issue. Pickup runs and Spec runs on these issues, and Triage's `ready-for-agent` for them, wait on #1486's per-Run token and sandbox. That would be a third Ticket in this Spec, blocked by #1486.
- (c) Ship it all now, but a Pickup run or Spec run takes such an issue only when a person made its `ready-for-agent` labelling, not a Triage run. Triage's `ready-for-agent` is then advice for you to confirm.

*Recommended:* (b). It gives you triage of every intake issue and implementation whenever you choose. The unattended route to code waits for the boundary that makes it safe. (c) is the fallback if you need Pickup sooner. Who can type into Tourbot Help matters here: if it is only signed-in ETA staff, (a) is more defensible.

*Answer:* a, the context in which I would have this get to ready-for-agent and picked up is probably generally where I don't have self merge turned on for spec and pickup runs, so a human in engineering may first see the report with a PR, which could be useful for speed, but still also have that opportunity to human review

**Q2.2 - No unattended Self-merge.** A Run on an issue whose author is trusted only through this exception never Self-merges from `merge`, `[review] merge` or `merge.always`. A #2369 `merge` label from a listed login still counts, because a person put it there after reading the issue.

*Recommended:* Yes.

*Answer:* It should be up to the user config and cronjob flag etc definition whether or not the user wants to allow self-merge fully through this process - they may want to for velocity, so let's allow that behavior / configuration

**Q2.3 - Config shape.** Q1.5 agreed a cron word with no User config setting. Q1.4 now wants User config. Proposed, following the maps keyed by repository that `email.to_by_repo` and `[triage] read_machine` use:
- `[trust] authors = { "owner/repo" = ["tourbot-help-intake[bot]"] }` trusts those logins in every Run kind that Q2.1 allows, on that repository, on that machine;
- `[trust] author_triage_roles = { "owner/repo" = ["ready-for-human", "needs-info", "wontfix", "ready-for-agent"] }` sets the roles a Triage run may give such an issue, defaulting to `["ready-for-human"]`; `ready-for-agent` also needs `triage.allow_ready_for_agent`, as today;
- `trust-author <login>` (cron word) and `--trust-author <login>` (flag on an Issue URL run) add a login for that one command, with the default roles.

*Recommended:* Yes. The roles live only in config, because they are a standing decision about a repository, not about one run.

*Answer:* agreed

**Q2.4 - The bot's edits and comments.** A trusted bot's own title and body edits count as edits by a Trusted account. Its comments go into the session's issue text, as a Trusted account's do.

*Recommended:* Yes. Its body is already trusted, and its comments are the same relayed text.

*Answer:* agree

## Settled by earlier answers (shout if any is wrong)

- Triage sessions that read issue text get read-only repository access and no host secrets. thirdshift does the publishing. This applies to every Triage run, which closes #1725 (Q1.1, Q1.2).
- Named trusted authors count as Trusted accounts as authors in Triage Passes, Pickup runs, Spec runs and Issue URL runs. Every existing check still applies: the `ready-for-agent` labelling by a Trusted account, and the edit checks (Q1.3, Q2.1).
- Implementation sessions on these issues are not isolated in this Spec. They run with the same permissions as any other Ticket run. That gap is #1486's (Q2.1).
- No special Self-merge rule. A Run on such an issue Self-merges exactly as the command and User config ask (`merge`, `[review] merge`, `merge.always`, a #2369 `merge` label). The guide warns that combining this exception with `ready-for-agent` and Self-merge lets intake text reach the Base branch with no person reading it (Q2.2).
- Config: `[trust] authors = { "owner/repo" = [logins] }`, `[trust] author_triage_roles = { "owner/repo" = [roles] }` defaulting to `["ready-for-human"]`, where `ready-for-agent` also needs `triage.allow_ready_for_agent`. The `trust-author <login>` cron word and the `--trust-author` flag add a login for one command, with the default roles (Q2.3).
- A trusted bot's title and body edits count as a Trusted account's, and its comments go into the session's issue text (Q2.4).
- Trust matches the whole login, case-insensitively, keeping `[bot]`. It applies at every trust recheck, and the Activity log records the issue and the login whenever the exception was needed (Q1.5).
- Next: `/to-spec` then `/to-tickets`, with two ordered Tickets: (1) Triage session isolation, closing #1725; (2) the trusted-author exception, the roles config, logging and guide text. The Spec's docs update the **Trusted account** Glossary entry, which says today that "the rule is fixed, with no User config setting" (Q1.6).

## Research results (2026-12-01)

- The Triage Pass checks trust at selection, after reservation, before the session and before publishing, so only an exception honored at every one of those checks would work. Confirmed by the triage investigation's source references.
- #1725 is open and labelled `ready-for-human`. Confirmed by `gh issue view 1725`.

- Implement, Spec, Repair, review and ordinary Triage sessions all run as the operator's OS account: inherited environment (`GH_TOKEN`, `~/.config/gh`, `~/.ssh`), open network, sudo. Only Security publishing sessions have their GitHub credentials removed (src/session.rs:1159). Triage `--read-machine` mounts `/` read-only but links `~/.config/gh` and keeps TCP, so it can still write to GitHub (src/sandbox/triage.rs:17, :140). Implement and Repair sessions push and run `gh pr create` themselves (prompts/fresh.md:12). Confirmed by source.
- The User config is per machine. Settings for one repository are maps keyed by quoted `owner/repo` inside a section (`email.to_by_repo`, `[triage] read_machine`), with no table for each repository. Confirmed by docs/guide.md.

## Waiting on research

- None.
