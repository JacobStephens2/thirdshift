# A steward tick runs read-only

`thirdshift steward` runs one steward tick: thirdshift gathers the fleet check, starts one session with the `thirdshift-steward` skill, checks the JSON it returns, and writes the fleet's memory (`fleet.md`, `open.md`, `notes/<date>.md`, `last-tick`) itself (#2506, #2511). The session runs in the read-only whole-machine Bubblewrap sandbox a `--read-machine` Triage run uses: the host is mounted read-only with the GitHub CLI config, SSH directory, Git credential stores, fleet App directory, Credentials file and the token files `triage.read_token_file` names masked; inherited GitHub tokens and the SSH agent socket are dropped; Unix-domain sockets are refused. Only its workspace and private Command scratch are writable, so it can't write the fleet's files either. Where that sandbox can't start, the tick refuses and fails, rather than running unconfined as Triage may.

This departs from [ADR 0013](0013-every-harness-runs-unattended-and-fully-trusted.md), where every Harness runs fully trusted with the worktree as its only boundary. A tick is different in two ways:

- **It reads text other people write.** Issue titles in the fleet check, Command logs and Session traces carry text from issue authors and from agents that read issue authors. A sentence there can tell a session to run a command.
- **Its reach is the fleet's.** A steward's job is every machine and repository it tends, so a session talked into acting would act everywhere, unattended, by the hour.

So the session returns what it wants as data: its note, the new `open.md`, any change to `fleet.md`, its actions, each with an exact command, and its questions. thirdshift validates it strictly; output it can't check fails the tick and changes no fleet file. In this version every action is recorded as a proposal for the Day shift. Carrying out allowed actions (retry a failure, start a Recovery on another Harness, dismiss a resolved row, correct labels, file or comment with dated evidence) comes later and stays thirdshift's: it checks each action against that list before acting, and an action outside it stays a proposal.

## Considered Options

- **A fully trusted session, as every other Harness runs (ADR 0013).** Rejected for the reasons above: the fleet-wide reach of a tick makes an injected instruction far more costly than in one Run's worktree.
- **The interactive `fleet-steward` skill from cron with a bare Harness command.** Rejected: nothing would show a tick that hung, was refused or reached a plan limit, and it would run with the operator's ssh keys and GitHub credentials.
- **Running unconfined with a warning where Bubblewrap can't start, as Triage does.** Rejected: Triage's fallback covers issues trusted by repository membership, but a tick always reads untrusted text, so there is no trusted case to fall back for.

## Consequences

- A host where Bubblewrap or unprivileged user namespaces are unavailable, as on stock Ubuntu with `kernel.apparmor_restrict_unprivileged_userns = 1`, can't run ticks until they are enabled; each refused tick is a failed Command in Needs you, saying why.
- The session's `$HOME` is a private copy, so the prompt names the fleet directory, the logs and the User config by their real paths.
- A sandbox binds one Harness's files, so a tick that walks `[harness] routes` prepares a new sandbox for each route it moves to.
