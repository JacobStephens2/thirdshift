# Grilling: #2501, the Console browser suite loses its fixture Consoles

Issue: https://github.com/JacobStephens2/thirdshift/issues/2501
Research: the Triage run's investigation on the issue (2026-12-15), and the 2026-12-15 retro's Session traces

## Round 1 (answered)

**Q1.1 - Fix first or diagnose first.** Nobody knows what took the fixture Consoles away in the nine recorded runs. The options:
- (a) Make the fixtures robust and able to report what happened, in one Ticket. It closes #2501. If it happens again, the report names the cause and gets its own issue.
- (b) Reproduce it on the eight-core host first, then fix the proven cause.

*Recommended:* (a). The old logs are gone, and Triage could not reproduce it with one or seven workers.

*Answer:* agreed

**Q1.2 - Protecting fixtures from a rebuild.** A Console re-executes when its binary changes. With `port = 0`, a build that replaces a fixture's executable can move that fixture to a different port while its tests still use the old address. The options:
- (a) Each suite run copies the binary once, and every fixture starts from that copy.
- (b) A setting turns the re-execution off in tests.
- (c) Fixtures follow the Console to its new port.

*Recommended:* (a). It tests the real binary with no test-only switch. The cost is one copy of the debug binary per suite run.

*Answer:* agreed

**Q1.3 - When a fixture still goes away.** The options:
- (a) Report it once, with the exit status or new address and the last lines of stderr. Skip the rest of that file's tests that need it. The suite still fails.
- (b) Start the fixture again and carry on, with a warning.

*Recommended:* (a). A restart could hide a real Console crash.

*Answer:* agreed

**Q1.4 - Fewer workers for local runs.** Some sessions got past it by lowering concurrency. The options:
- (a) Leave the worker count alone until a report points to load.
- (b) Cap local runs at half the cores now, with CI unchanged.

*Recommended:* (a). There is no evidence that load is the cause, and a cap makes every run slower.

*Answer:* agreed

**Q1.5 - How many test files change.** About 25 test files each start their own Console. The options:
- (a) One shared helper that starts, watches and stops a fixture, used by all of them. A test that checks restarting on purpose keeps its own copy of the binary.
- (b) Only the files seen failing.

*Recommended:* (a). Otherwise the unprotected files can still fail the same way.

*Answer:* agreed

## Settled by earlier answers (shout if any is wrong)

- Close #2501 with one Ticket that makes the fixtures robust and adds diagnostics. If a fixture disappears again, use the reported cause to open a follow-up issue (Q1.1).
- Copy the real binary once per suite run and start the fixtures from that copy (Q1.2).
- Report a lost fixture once, with its exit status or new address and the last lines of stderr. Skip the remaining tests in that file that need the fixture and fail the suite (Q1.3).
- Keep the worker count until the diagnostics point to load (Q1.4).
- Use one shared helper to start, watch and stop fixtures across all test files that start a Console. Tests that intentionally restart the Console use their own binary copy (Q1.5).
- `scripts/affected-tests` runs the Console suite only when `console/` or its sources change (#1522, 2026-12-15 retro grill).

## Research results (2026-12-15)

- Replacing the executable makes a fixture Console keep its PID and answer on a new port, after which requests to the old port are refused, confirmed by the Triage run's test.
- A failed locator wait leaves the fixture reachable, confirmed by the same test.
- Whether a rebuild caused the recorded runs is not established. In the one run whose trace could be matched closely (#2278), no `cargo` command from that session overlapped the failures. Other sessions in the same worktree were not checked.

## Waiting on research

- Nothing.

## Outcome (2026-12-15)

- Agent Brief posted on #2501, labelled `ready-for-agent`. No decisions are left.
