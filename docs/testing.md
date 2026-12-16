# Local test selection

Run `scripts/affected-tests main` from anywhere in this checkout. It requires
Python 3.11 or later and Git, compares the working tree with the merge-base of
the supplied ref and `HEAD`, and includes staged, unstaged and untracked
non-ignored files. Python 3.11 is the minimum for the tests and the release
generator, which import `tomllib`; on an older `python3` the selector, the
release generator and the Bug origin regressions helper that the Rust tests
start exit at once with one line naming the version found, the version needed
and the interpreter's path.
Renames include both paths. An invalid ref fails before running checks; an empty
diff prints that no tests are affected. Before each selected command starts,
the script prints its full-output log path. After it finishes, one summary line
shows the command, `PASS` or `FAIL`, wall time in seconds and the log path. Raw
check output stays in the log. The summary ends with `CI runs the full suite.`
Failures also print failing Rust test names and
panic messages, or failing `node --test` cases for the browser suites with
their error messages (up to 15 lines each, without stack frames or other
diagnostic keys), so the summary is enough to start investigating. Any failed
command fails the entry point and stops the remaining checks.

Logs live in `.affected-tests/` at the checkout root, which Git ignores. Each
command gets a separate log named after the command with a unique suffix;
subsequent runs keep earlier logs. Both stdout and stderr are saved in full.
Run the script in the foreground and read its summary; open the printed log
when more context is needed. Logs may be deleted when no longer needed.

```text
+ cargo test --bin thirdshift (log: /checkout/.affected-tests/cargo-test---bin-thirdshift-abc123.log)
PASS cargo test --bin thirdshift (42.15s; log: /checkout/.affected-tests/cargo-test---bin-thirdshift-abc123.log)
CI runs the full suite.
```

Focused Rust checks run `cargo test --bin thirdshift` and
`cargo test --test <name>` for each changed `tests/<name>.rs`. Changes to
split test modules under `tests/<name>/` select the same target. An integration
target runs only while its entry point exists. The selector prints a note when
CI covers the integration tests that use changed support, fakes and fixtures
under `tests/`, including when it runs the `fakes` target locally.

| Changed paths | Checks |
| --- | --- |
| `prototype/go/**` only | `go test ./...` from `prototype/go/`; no Rust suite |
| `prototypes/typescript/**` | `bun run --cwd prototypes/typescript typecheck` (`tsc --noEmit`), then `bun test --cwd prototypes/typescript`; requires Python 3.11 and `bun install --frozen-lockfile` in that directory first; Chromium setup is in the prototype README |
| `prototypes/console-split/**` | `python3 -m unittest discover -s prototypes/console-split -p 'test_*.py'` and focused Rust checks |
| `docs/research/console-core-split.md` | The Console/core prototype's Python tests |
| `site/**`, `docs/guide.md` | `npm test --prefix site`, `cargo test --test share_card --test site_deploy` and `cargo test --bin thirdshift prompts_page` |
| `docs/**/*.md`, `GLOSSARY.md`, `CODING_STANDARDS.md` | No checks for ordinary Markdown. The selector prints `No checks for docs-only '<path>'.` The guide and glossary select site checks. `docs/research/console-core-split.md` selects the prototype's Python tests. `docs/experiment-results.md` selects focused Rust checks and `cargo test --test experiments`. `docs/adr/0026-each-console-serves-an-api-that-can-do-what-the-cli-can.md`, `docs/research/go-vs-rust-prototype.md` and non-Markdown files under `docs/` select focused Rust checks. |
| `console/**`: the Console browser tests, their fixtures and packages | Console browser tests: `cargo build --locked`, then `npm test --prefix console` |
| `src/console.rs`, `src/console/**` (including templates and served assets), `src/config/console.rs`, `src/config/console/**`, and the shared fixtures the Console browser tests read: `tests/console/scoring_fixture.py`, `tests/fixtures/waterfall-{logs,spans}.jsonl` | Console browser tests and focused Rust checks |
| `scripts/release*`, `scripts/generate-release.py`, `scripts/test_generate_release.py` | `cargo test --test release`; `python3 -m unittest discover -s scripts -p test_generate_release.py` |
| Everything else, including other `src/**` paths, `tests/<name>.rs`, shared test support and fakes, Cargo files and CI configuration | Focused Rust checks |
| Several of the Rust, site, Console and release areas together | Focused Rust checks plus all selected site, Console and release checks. Each Rust target runs once. |

The Go and TypeScript prototypes are isolated: changes confined to either or
both prototype directories run no Rust checks, and changes outside a prototype's
directory do not select its checks. Mixed changes add each prototype's checks
independently, without broadening the existing areas' Rust selection. See the
[Go README](../prototype/go/README.md) and
[TypeScript README](../prototypes/typescript/README.md).

Docs without consumers add no checks when mixed with other areas. The selector's
`DOC_CHECKS` list assigns Markdown inputs to their check areas. Site tests read
the manual and glossary. Rust tests read the experiment result format and
Console API ADR. The prototype tests read the Go and Console/core comparisons.
`scripts/test_affected_tests.py` scans repository code for literal references to
existing Markdown inputs and fails with the referencing file and doc path when
an exception is missing. Add new inputs to `DOC_CHECKS` with their checks. The
guard ignores URLs, comment-only lines, target-repository paths that don't exist
here, and the selector/test inventories themselves. Constructed paths still need
review when adding a consumer.

Unknown paths print the reason for selecting Rust checks, and Console
paths print the reason for selecting the Console browser tests. The mappings
are deliberately narrow: adding a new area cannot silently opt it out. When a
Console browser test starts reading another file outside `console/`, add that
file to the Console source paths in `scripts/affected-tests`. For changes to
the selector or other Python tooling, also run
`python3 -m unittest discover -s scripts -p 'test_*.py'`, as CI does.

Use `scripts/affected-tests main --full` to restore the full Rust suite wherever
the table selects focused Rust checks. The full suite covers the Rust targets
selected by mixed site and release changes. Selections confined to a single
site, Console or release area keep their targeted checks.

The full Rust suite uses `cargo nextest run` when `cargo nextest --version`
succeeds, otherwise it prints a fallback note and uses `cargo test`. Nextest is
optional; install it with `cargo install cargo-nextest --locked`. Both runners
cover the binary's unit tests and integration tests; this crate has no library
target or doctests. For a focused iteration, use
`cargo test --bin thirdshift <module>::tests` or `cargo test --test <file>`
(the file name without `.rs`).

Every Release run test in `cargo test --test release` starts its summary
Session in a real sandbox. Install
`bubblewrap` and `socat` before running the Rust suite. On Ubuntu 24.04,
AppArmor must also permit `/usr/bin/bwrap` to create unprivileged user
namespaces. The Rust CI workflow installs these dependencies, loads a profile
granting that permission to `bwrap`, and probes sandbox startup before tests.
It refreshes the Ubuntu package indexes through `scripts/ci-retry`, because a
mirror mid-sync can serve an index that does not match its Release file
([#2559](https://github.com/JacobStephens2/thirdshift/issues/2559)).

Some tests give a Trial, grader or Harness a deadline of a second or less, and
that deadline covers setup as well as the fake agent. On a busy many-core host,
running every test at once can use up the deadline before the fake agent starts.
This was observed on an 18-core host (#1472). CI runs on Linux; a local run on
a busy host can still hit the same deadlines. If timeout tests fail locally but
pass alone, rerun with fewer threads, for example `cargo test -- --test-threads=3` or
`cargo nextest run --test-threads 3`.

Set up browser dependencies following [the site instructions](../site/tests/README.md)
before selecting site checks, and [the Console instructions](../console/README.md)
before selecting Console checks. A missing Node, npm or Playwright dependency
fails visibly rather than dropping that check. Site generation checks remain
part of `npm test`; regenerate prompt changes as described in
[AGENTS.md](../AGENTS.md#generated-prompts).

## Local work and CI

During implementation, run typechecking and focused tests. For final local
validation, run `scripts/affected-tests <base>`, then push and open or update
the PR as the Session prompt directs. Green CI for the exact head satisfies
local validation. Changes after that head need validation again. CI runs the
full suite. End the Session after publication and leave CI watch to thirdshift.

Local selection shortens feedback; CI retains its broader checks on every PR,
including Python tooling, formatting, clippy, site and Console browser tests,
and the Linux Rust suite. CI uses only Linux runners: x86_64 on every PR and
aarch64 on `main` pushes, nightly and manual runs, plus PRs into `main` labelled
`test:linux-arm`. See [CI performance](ci-performance.md). This script selects
Rust, site, Console browser and release checks; it does not replace CI's
coverage of both Linux architectures. The isolated Go prototype has its own
path-filtered CI workflow; ordinary Rust changes require no Go toolchain.
See [its README](../prototype/go/README.md) for setup and static builds.
Run local checks in Linux, including
an ARM Linux VM when contributing from an Apple Silicon Mac.

Non-nightly CI retains per-test nextest JUnit timings and JSON selection
inventories as artifacts for 14 days. Each architecture's stable gate requires
all its partitions and an exact coverage check; partition counts are configured
in `.github/workflows/ci.yml`. Summaries show per-binary work, slow tests and
partition balance. The nightly `cargo test` path and the local selector above
remain the contributor validation paths. See the CI performance guide for the
opt-in same-revision one/two/four-partition benchmark and its runner-minute
accounting.

Measure local full-suite time with `/usr/bin/time -p cargo nextest run` (or
`/usr/bin/time -p cargo test` for the fallback), recording the command, result,
wall time and whether compilation was included in the PR's evidence. Timings
depend on host load and build cache; compare them with CI execution time rather
than CI queue delay.

## Console session expiry

For the Linux Console session-expiry regression, first build the binary, then run
`python3 tests/console/session-expiry.py --binary target/debug/thirdshift --settle-seconds 65`.
It needs Python 3 and a C compiler. Its child-only clock shim advances the Console's
wall clock by 30 days while leaving the host clock and monotonic timers unchanged.
After one recovery interval, open Inbox and log streams must close and receive no
new Command notices or log lines. The script cleans up its private Console and compiled shim.

## Setup PTY child lifetime

`Scenario::run_terminal` kills and reaps its immediate child when it returns or
unwinds, and bounds prompt and exit waits. Both PTY descriptors are close-on-exec;
the child gets a new session and controlling terminal so interruption and
terminal-restoration tests exercise normal terminal behavior.

On Linux the fixture also arms `PR_SET_PDEATHSIG` with SIGKILL before exec, and
checks the parent PID after arming it to close the parent-exit race. The child
ends when its spawning test thread dies, including SIGKILL of the test process,
even if another process retains a PTY master. This covers the immediate terminal
child, not descendants it may start. Production commands are unchanged. See
the [Linux parent-death signal contract](https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html).

`cargo test --test setup_lifetime` runs real setup children in separate fixture
processes for successful completion, assertion unwinding, an exit timeout,
SIGKILL, and SIGKILL with an inherited PTY master held open. The supervisor uses
Linux's [subreaper facility](https://man7.org/linux/man-pages/man2/PR_SET_CHILD_SUBREAPER.2const.html)
to adopt and reap exact recorded orphan PIDs. It owns the fixtures' temporary
subtrees and cleans up its recorded children even on a failed assertion.

## Release fixture child lifetime

Linux Release commands started through `tests/release.rs`'s `Release` fixture,
and the release-notes helper tests, use `FixtureChild` from the same
child-lifetime helper. Each such command has a 120-second wait bound, with
stdout and stderr included in a timeout panic; the cases in
`tests/release/native.rs` run the binary through the same helper. Cases whose
Release run carries a release Experiment's Trials and Graders use the
Experiment's 300-second bound instead. File-backed input and output keep
inherited descriptors and large input from blocking that wait.

A dedicated guardian process acts as a Linux subreaper for each command. Normal
completion, timeout and assertion unwinding kill and reap its owned descendants,
including release-summary Harnesses that start new process groups. If SIGKILL
ends the fixture harness, EOF on the guardian's private, close-on-exec stdin pipe
requests the same cleanup before the guardian exits. The immediate command also
uses the setup helper's Linux parent-death signal. Cleanup names only unreaped
children of that guardian; git maintenance remains disabled in these fixtures.

`cargo test --test release lifetime::` runs the compiled `thirdshift release`
with an isolated bare origin and fake `gh` and Harness executables. Missing and
pending runs at both CI and release-workflow waits trigger
a 500ms fixture deadline; an outer supervisor allows five seconds for the fixture
to fail with captured diagnostics. Separate cases cover successful completion,
assertion unwinding and SIGKILL of the fixture harness. The supervisor adopts and
reaps recorded Command, guardian and descendant PIDs. A hung sandboxed summary Harness is
also covered on timeout and SIGKILL. Fixture setup and its
supervisor handshake use the shared 120-second readiness bound.

Release tests run on Linux. These deadlines belong to tests;
production release polling still has no overall timeout and resumes on rerun.

## Scenario Run lifetime

Every thirdshift process a `Scenario` starts through `run`, `run_with_input`,
`run_from`, `run_with_env`, `run_until`, `run_from_until`, `run_and_signal`,
`run_and_signal_with_env`, `read_to_file` and `run_copy_replaced_midway` belongs
to that scenario, as does everything it starts. A Linux guardian from the shared
child-lifetime helper (`OwnedRuns`) starts each Run. It is a subreaper in a
process group of its own that ignores INT, TERM, HUP and QUIT, so it adopts
descendants that start new process groups or sessions, such as fake Harnesses,
held `git` and `gh` wrappers and detached commands.

The guardian is forked without exec, so before forking it closes the harness's
inherited close-on-exec descriptors; otherwise an executable another test is
writing could fail to start with ETXTBSY. It keeps a Run unreaped until the
test has read its status, as a `Child` does, so `HeldRun::signal` never reaches
a reused process id.

Descendants outlive their Run as they do in production, until the `Scenario` is
dropped by normal completion or assertion unwinding. Dropping it closes the
lease every guardian polls. Each guardian then SIGKILLs and reaps what it owns,
including commands that trap INT and TERM, and the drop waits up to the shared
120-second bound for them before waiting for directory cleanup. The lease also closes
when the harness dies by any signal. So after SIGKILL of the harness alone, or of
its whole process group, the Run and its descendants end within milliseconds.

Each Scenario also starts an exec'd directory guardian in a separate process
group, before constructing the fixture. It captures only that Scenario's exact
canonical root and reads a private close-on-exec pipe. The harness and every
Run guardian hold writers; EOF means the harness has released ownership and
every Run guardian has finished reaping its descendants. Only then does the
directory guardian remove the root. This also works after harness-only or
process-group SIGKILL, when `TempDir` cannot run its destructor. Normal completion
and assertion unwinding wait up to the same 120-second bound for this guardian
to finish. Concurrent Scenarios
have separate pipes and roots; no temporary-directory scanning or historical
cleanup is performed.
The directory guardian retries transient nonempty-directory and disappearing-entry
errors within that bound, so final filesystem activity from commands outside
`OwnedRuns` does not make a partial removal count as success.

Terminal Runs (`run_terminal`, `run_terminal_bounded`, `run_on_terminal`) follow
the [Setup PTY child lifetime](#setup-pty-child-lifetime) contract instead.
Commands the tests build with `Scenario::command` themselves, such as the
Console's, are not covered.

`cargo test --test scenario_lifetime` holds a Run on a fake agent, with a
detached command that ignores INT and TERM, and on a held fake `git`. It kills
the fixture harness alone and with its process group, and also covers normal
completion and assertion unwinding. A subreaping supervisor waits five seconds
for each recorded process to be gone and names any survivor.
It also reaps the directory guardian and asserts that the captured Scenario
root is absent before its outer emergency-cleanup TempDir is dropped. A separate
case keeps two Scenarios alive together and drops one while the other keeps
running, checking that completed Runs retain their roots and each drop removes
only its own root.
