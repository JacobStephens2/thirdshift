# A steward tick runs read-only

`thirdshift steward` runs one steward tick: thirdshift gathers the fleet check, starts one session with the `thirdshift-steward` skill, checks the JSON it returns, and writes the fleet's memory (`fleet.md`, `open.md`, `notes/<date>.md`, `last-tick`) itself (#2506, #2511). The session runs in the read-only whole-machine Bubblewrap sandbox a `--read-machine` Triage run uses: the host is mounted read-only with the GitHub CLI config, SSH directory, Git credential stores, fleet App directory, Credentials file and the token files `triage.read_token_file` names masked; inherited GitHub tokens and the SSH agent socket are dropped; Unix-domain sockets are refused. Only its workspace and private Command scratch are writable, so it can't write the fleet's files either. Where that sandbox can't start, the tick refuses and fails, rather than running unconfined as Triage may.

This departs from [ADR 0013](0013-every-harness-runs-unattended-and-fully-trusted.md), where every Harness runs fully trusted with the worktree as its only boundary. A tick is different in two ways:

- **It reads text other people write.** Issue titles in the fleet check, Command logs and Session traces carry text from issue authors and from agents that read issue authors. A sentence there can tell a session to run a command.
- **Its reach is the fleet's.** A steward's job is every machine and repository it tends, so a session talked into acting would act everywhere, unattended, by the hour.

So the session returns what it wants as data: its note, the new `open.md`, any change to `fleet.md`, its actions and its questions. thirdshift validates it strictly; output it can't check fails the tick and changes no fleet file.

Carrying out an action stays thirdshift's, outside the sandbox, on the machine that owns the row (#2512, #2513). It carries out only these, named by the action's `do`:

- `retry`: start a failed Command's Recovery command again, when it is a Ticket run, Spec run, Review run, Fix run, Security run or Custom process;
- `rerun`: start a failed Command's issue again on another Harness;
- `dismiss`: dismiss a Needs you row whose work is resolved;
- `label`: put `ready-for-agent` back on an issue, or take `agent-failed` off it.

A tick never publishes free text on its own. The session may still ask, with `file`, for an issue to be filed at `needs-triage`, or, with `comment`, for a comment on an issue, but thirdshift only proposes each: it records the exact `gh issue create` or `gh issue comment` command, the body on the same line as a Bash `$'…'` string marked as written by AI, in the tick's notes and Command log, and the Day shift runs it or not.

Every other action is a proposal too, with the exact command for the Day shift: a change to the User config or a crontab, a deletion, or ending a process. An action with a `do` that thirdshift doesn't recognise, or whose fields fail its checks, is not done and is shown as such with why; it fails neither the tick nor the tick's other actions. Each allowed action also passes checks that don't depend on the session:

- Its target is a Needs you row or an open `agent-failed` issue in this tick's Fleet check.
- A row whose issue still has `agent-failed` stays in Needs you. For a row that represents several failed Commands, thirdshift checks every linked issue before granting the Dismissal. A waiting Security finding stays too: a tick does not dismiss that kind, so dismissing the failure it came with leaves the finding for the Day shift.
- A tick's Dismissal of a Triage row from a Stop without requeue becomes a proposal while the issue is open and still labelled `needs-triage` (#2552). The owning machine checks the issue's current state for local and paired ticks. The row stays in Needs you, and the Day shift can still dismiss it from the CLI or Console.
- `ready-for-agent` goes back only where the issue's last Claim took it off, on an issue that still passes the Trusted account rules and is no Security finding or fix. The steward never adds it to any other issue.
- One failure, by its issue or else its Command, is retried at most twice in seven days, counted in the fleet directory's `retries.json`. Past that, the action becomes a Steward question.

A proposed issue or comment passes the same kind of checks, so the Day shift sees what is wrong with it before running it. It is flagged with why when its repository's owner isn't one `steward.owners` names, when this machine doesn't run that repository and the check doesn't name it, or when a comment's issue isn't in the check; it is skipped when an open issue already has its title, or the issue to comment on is closed. No proposal carries text from a private Security review report, a recorded finding or an advisory link. If private material appears in a proposed command, the result is `Not done:` with the explanation and the command withheld. If it appears in the proposal's reason, the result flags and withholds the reason. A Security finding or fix gets no proposed comment.

thirdshift reads the state again just before each action and skips one that no longer applies. An action that fails stops none of the others. A Command it starts runs detached, in a session of its own, from the repository's Launch directory, so it outlives the tick. The Activity log and the Console log name the steward, with its tick, as the one who asked, and the tick's Command log and notes show what came of each action. An action thirdshift refuses is a proposal, with its exact command where it has one that is safe to run: none where running it would publish private text, nor where thirdshift has no command for it, as for a Command with no Recovery. The private-text check runs first, against every repository's logs on the machine, so no proposed command carries the text.

What the session wrote stays on the machine. The Day shift decided on 2026-12-22 (#2551) that a tick's Run notification, which passes through Resend, carries only counts: how many questions, proposals and action failures are new and how many were seen before, with a pointer to Needs you and the Command log. No question text or id, proposal command or reason, or action failure reaches it, since the private-text check only matches known private material. A failed tick's email names a refusal of the session's output without why, since why can quote what the session wrote; the Command log keeps it. The fleet's notes, `open.md`, `fleet.md` and the Command log keep the steward's text in full, on the machine that already holds the private material, and the private-text checks on proposals and questions stay in place.

## Considered Options

- **A fully trusted session, as every other Harness runs (ADR 0013).** Rejected for the reasons above: the fleet-wide reach of a tick makes an injected instruction far more costly than in one Run's worktree.
- **The interactive `fleet-steward` skill from cron with a bare Harness command.** Rejected: nothing would show a tick that hung, was refused or reached a plan limit, and it would run with the operator's ssh keys and GitHub credentials.
- **Running unconfined with a warning where Bubblewrap can't start, as Triage does.** Rejected: Triage's fallback covers issues trusted by repository membership, but a tick always reads untrusted text, so there is no trusted case to fall back for.
- **Filing and commenting from the tick, behind the private-text check (#2512, as first built).** Rejected: the check matches a private finding's text, case, spacing and markup folded, but a session steered by what it read can reword or translate it beyond any match, and it would then be published unattended. Masking Security reports from the sandbox wouldn't close that either, since private text also sits in ordinary Command logs and Session traces. A person reading the exact command before it runs does close it, at the cost of one step for the Day shift.
- **Letting the session name actions as free-form commands that thirdshift parses.** Rejected: a command line to parse is a second format to keep strict, and filing or commenting needs a body no one-line command holds well. An allowed action is a typed object; thirdshift writes the exact command only where it shows one.

## Consequences

- A host where Bubblewrap or unprivileged user namespaces are unavailable, as on stock Ubuntu with `kernel.apparmor_restrict_unprivileged_userns = 1`, can't run ticks until they are enabled; each refused tick is a failed Command in Needs you, saying why.
- The session's `$HOME` is a private copy, so the prompt names the fleet directory, the logs and the User config by their real paths.
- A sandbox binds one Harness's files, so a tick that walks `[harness] routes` prepares a new sandbox for each route it moves to.
- The tick reads each paired machine through its owning Console API. A completed tick advances that machine's Activity boundary only when it read the Activity log successfully. The Console rechecks actions on its own machine under the caller's token scopes. Its Activity log names the tick and the originating machine. The stored tokens stay outside the sandbox.
- The interactive `fleet-steward` skill (#2516) uses `steward --check` in an open session with the Day shift. Its shell holds the same `tick.lock` while it reads the check, acts and updates the shared fleet facts, Open threads and notes. The scheduled Command continues to own the last-tick and peer Activity checkpoints.
