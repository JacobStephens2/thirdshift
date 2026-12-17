# Every Harness runs unattended and fully trusted in the worktree

Sessions run with no human to answer an approval prompt or a trust question. Their commits and pushes write to the main repository's shared `.git`, outside the worktree. So every **Harness** runs its sessions, and every Resume of one, with approvals off, its sandbox off, and the worktree trusted. Each Harness carries the flags and environment that do this. They are fixed, and no user setting changes them:

| Harness | Flags and environment |
|---|---|
| Claude Code | `--permission-mode auto` |
| Codex | `--dangerously-bypass-approvals-and-sandbox` |
| agy | `--dangerously-skip-permissions`, never `--sandbox` |
| Grok Build | `--always-approve`, `GROK_FOLDER_TRUST=0` |
| Muse Code | `--yolo` |
| OpenCode | `--auto`, `--standalone` |
| Kimi Code | `-p`, whose print mode approves every action (`--yolo` and `--auto` are refused beside it), `KIMI_CODE_TRUST_WORKSPACE=1` |

The worktree is the only boundary. This generalises the Codex part of ADR 0012. Sources: `docs/research/harness-candidates.md`, `docs/research/codex-headless-harness.md`.

Exception (#1711, #2385, #2386, #2387): Triage wraps the ordinary Harness invocation in Bubblewrap. The worktree and private Command scratch are writable. `--read-machine`, or the User config's `triage.read_machine`, adds a read-only host mount that masks the GitHub CLI config, SSH directory, Git credential stores, fleet App directory, configured token files and Credentials file. Triage drops inherited GitHub tokens and the SSH agent socket and gives GitHub CLI an empty config directory. Each launch can get `GH_TOKEN` from a verified read-only GitHub App installation token file configured in `triage.read_token_file`. Unix-domain sockets are refused and TCP stays available. If Bubblewrap or Linux user namespaces are unavailable, Triage passes over issues whose trust depends on a named-author exception. Reports and issues trusted by repository membership can continue with a warning and without filesystem isolation. Harness approval and trust flags stay fixed.

Exception (#653): a Release run's summary and bump-selection Session reads untrusted pull-request text, so it runs tool-less inside the fresh-home Bubblewrap sandbox, with no host filesystem read access: only the Harness binary and credentials and an empty temporary directory are bound, and traffic goes through the provider-allowlisting proxy. Its Session trace is recorded under the Release run. A sandbox startup failure, as on stock Ubuntu, is a warning: the release continues with a `patch` bump when the bump was automatic, and GitHub's generated notes outside the empty summary markers.

Exception (#2511): a steward tick (`thirdshift steward`) reads text other people can write and runs unattended, so its Session runs in Triage's Bubblewrap sandbox with the read-only host mount and its credential masks, configured read token files included, and gets no GitHub token or SSH agent. Its only writable paths are its own workspace and scratch; thirdshift checks what the Session returns and writes the fleet's memory itself. Where Bubblewrap can't start, the tick refuses to run rather than run unconfined. See ADR 0038.

## Considered Options

- **Each CLI's own sandbox.** Rejected. On stock Ubuntu (`kernel.apparmor_restrict_unprivileged_userns = 1`), bubblewrap can't start, so every sandboxed command fails under Codex and Muse. The sandboxes of agy and Grok make the main checkout's `.git` read-only, which blocks commits. A sandboxed mode for machines where it works would be a separate issue.
- **A one-time `grok --trust` in each repository's main checkout**, done or documented by Setup. Rejected. A repository nobody had trusted would run its sessions without `AGENTS.md` or the Factory skills, and nothing would fail. A scheduled Pickup run is exactly the case where nobody would notice.
- **Using the CLI's settings for approval and trust**, such as a user config that already sets always-approve. Rejected. A session would then behave differently on every machine. Passing the flags each time makes them explicit.
- **OpenCode through the user's shared background service** (its default). Rejected. A SIGTERM leaves the turn and its shell command running in the service, and thirdshift doesn't control that service's version or environment. `--standalone` keeps the server in the session's process group, and costs 2–3 s per session.

## Consequences

- A Harness's self-update is turned off in each session's environment too (`MUSE_NO_AUTO_UPDATE=1`, `GROK_DISABLE_AUTOUPDATER=1`, `AGY_CLI_DISABLE_AUTO_UPDATE=true`, `OPENCODE_DISABLE_AUTOUPDATE=1`, `KIMI_CODE_NO_AUTO_UPDATE=1`). An update in the middle of a Run could replace the binary a Resume needs. agy ignores `=1`; only `=true` works.
- Each Harness reads its own instruction file and falls back to the other. thirdshift adds the fallback where a CLI lacks one: a `GEMINI.md` link for agy, and an `AGENTS.md` link for OpenCode and Kimi Code, each to `CLAUDE.md` at the worktree root and kept out of git. Grok reads both files when both exist, and thirdshift leaves that as it is.
- Instructions in the user's `~/.claude/` reach only the Harnesses that read them: Claude, Grok and Muse. They don't reach Codex, agy, OpenCode or Kimi Code.
