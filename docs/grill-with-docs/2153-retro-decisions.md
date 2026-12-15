# Grilling: #2153, #2502 and #1522, decisions from the 2026-12-15 retro

Issues: https://github.com/JacobStephens2/thirdshift/issues/2153, https://github.com/JacobStephens2/thirdshift/issues/2502, https://github.com/JacobStephens2/thirdshift/issues/1522
Research: run data from two hosts, 2026-11-10 to 12-15 (see "Research results")

## Round 1 (answered)

**Q1.1 - Reroute after a safeguard refusal (#2153).** When a Harness refuses a session on cybersecurity grounds, the Run fails, and the next Pickup run goes back to the same Harness. ADR 0021 and ADR 0031 both say a refusal never routes. The options:
- (a) A refusal starts the Step again on the next route, as a Harness error already does, for every kind of session including the Security review. If every route refuses, the Run fails as it does today. An explicitly chosen Harness stays pinned.
- (b) The same, except for the Security review, where a refusal still ends the review and holds Self-merge.
- (c) No rerouting. Only finish option 1: issues labelled `security-finding` use the Security routes.

*Recommended:* (a). It is the only option that covers refusals on issues with no security label. A review finished by another Harness is better evidence than no review. It needs an addendum to ADR 0031.

*Answer:* agreed

**Q1.2 - What counts as hung (#2502).** Nothing ends a hung session today. Silent only marks it, and Silent can't tell a hung command from a long quiet one. The options:
- (a) Build #2247 first, so that a session whose processes use CPU writes a working line and never becomes Silent. Then thirdshift ends a session that stays Silent past a second, much longer limit.
- (b) Log silence alone past a long limit, without waiting for #2247.
- (c) A limit on a session's total time, whatever it is doing.
- (d) Never end one automatically. Alert a person sooner instead.

*Recommended:* (a). Silence with no CPU use is what both recorded hangs looked like. (c) would also end slow but healthy work.

*Answer:* agreed

**Q1.3 - How much to run locally (#1522).** Only 20% of `scripts/affected-tests` runs over 30 seconds passed, and almost any Rust change selects the full suite. The options:
- (a) Lean on CI. Locally, a session runs the tests it added or changed, the unit tests of the modules it touched, and the Console suite when `console/` changed. It then pushes, and CI is the full run. `scripts/affected-tests` selects that smaller set by default, with a flag for the full suite.
- (b) Keep the full suite, run once as the last step before the first push.
- (c) Leave it as it is.

*Recommended:* (a). In the November retro, CI went red about as often after a local pass (5 of 41 sessions) as after a local run that never passed (4 of 47). The cost is that a break outside the selected tests shows up in CI, and each such Repair takes a session.

*Answer:* agreed

## Round 2 (open)

**Q2.1 - Where a security-labelled issue starts (#2153).** Rerouting (Q1.1) now catches a refusal. On 2026-11-17 the Day shift also asked for `security-finding` and `security-fix` issues to run on the Security Harness from the start. The options:
- (a) Start them on the Security routes, as a fix that a Security run dispatches already does.
- (b) Start them on the ordinary routes and rely on rerouting.

*Recommended:* (a). 7 of the 9 issues refused in one week carried the label, and a refusal in the middle of a session loses its uncommitted work. The cost is that this work runs on the Security routes' Models, not on the first ordinary route.

*Answer:* 

**Q2.2 - When every route refuses (#2153).** A Failed ticket run that leaves nothing on `origin` can be taken again by the next Pickup run (#1906). That is how one issue was refused 18 times in three hours. The options:
- (a) Label it `agent-failed` and don't put `ready-for-agent` back, even with nothing on `origin`. It waits for the Day shift and counts toward the Failure limit.
- (b) The same, but it doesn't count toward the Failure limit.
- (c) Put it back in line, as now.

*Recommended:* (a). The Failure limit counts issues that wait on the Day shift, and this is one. Rerouting should make it rare.

*Answer:* 

**Q2.3 - How long before a session is ended (#2502).** The limit is counted in Silent time, after #2247 has made CPU use count as work. The options:
- (a) 2 hours, set in the User config, with 0 turning it off.
- (b) 1 hour.
- (c) 4 hours.

*Recommended:* (a). The longest healthy quiet command in the data took 90 minutes, and a Claude session can sleep on a `ScheduleWakeup` for up to an hour with no CPU use. (b) would end some of those.

*Answer:* 

**Q2.4 - What ending it does (#2502).** The options:
- (a) End the session and treat it as a Harness error: keep its commits, discard uncommitted edits, start the Step again on the next route. With no route left, the Command fails with its usual Recovery.
- (b) First kill only the command that is stuck, so the session can carry on. Do (a) if it goes Silent again.
- (c) End the Command and leave it to the Day shift.

*Recommended:* (a). It reuses a path that exists. (b) saved the session in one of the two recorded hangs, but thirdshift would have to pick the right process in a tree the Harness owns.

*Answer:* 

## Settled by earlier answers (shout if any is wrong)

- Issues labelled `security-finding` or `security-fix` should run every session on the Security Harness. The Day shift asked for this on #2153 on 2026-11-17. It is built only for a fix that a Security run dispatches itself.
- A refusal reroutes in every kind of session, the Security review included. An explicitly chosen Harness stays pinned. This gets an addendum to ADR 0031, and ADR 0021's note that refusals receive no fallback is updated (Q1.1).
- #2247 is adopted as written and built first. #1499 narrows to a bare `ScheduleWakeup` with nothing running, and #1500 is probably unnecessary (Q1.2).
- The hang limit covers every session of every Command, not only Ticket runs: the 64-hour hang was in a Security run. The code already marks any live Command Silent, so the glossary's "a live Ticket run" is corrected (Q1.2).
- `scripts/affected-tests` runs the binary's unit tests, the changed `tests/*.rs` files and, when `console/` or its sources changed, the Console suite. A flag selects the full suite. The site, docs and release selections stay as they are (Q1.3).
- `cargo-nextest` stays optional, because the full suite is no longer the default (Q1.3).

## Research results (2026-12-15)

- Safeguard refusals ended 50 of 141 failed Ticket runs, confirmed by Command records.
- 7 of the 9 issues refused in the week of 2026-12-07 carry `security-finding`, confirmed by their labels.
- A refusal is kept out of routing by one condition in the route loop of `src/session.rs`, confirmed by source.
- The longest single command on Codex took 90 minutes and passed, and on Claude 40 minutes, confirmed by Session traces. The two recorded hangs lasted 64 hours and 4.5 hours.
- `scripts/affected-tests` over 30 seconds on Codex: 45 passed, 114 failed, 66 interrupted and 3 other, of 228, confirmed by Session traces.

## Waiting on research

- Nothing.
