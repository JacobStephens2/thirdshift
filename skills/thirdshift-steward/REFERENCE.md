# Fleet reference

Consult this during an interactive or unattended tick. The fleet's standing facts and decisions are in `fleet.md`. The action rules below apply in both modes.

## Action rules

| Allowed action | When it applies |
|---|---|
| `retry` | Start the Recovery command for a failed Ticket run, Spec run, Review run, Fix run, Security run or Custom process. |
| `rerun` | Start a failed Command's issue again on another logged-in Harness. |
| `dismiss` | Dismiss a resolved Needs you row. Leave rows whose linked issues still carry `agent-failed` and waiting Security findings. |
| `label` | Take off `agent-failed` or put back `ready-for-agent` where the last Claim took it off, on an issue that still meets the Trusted account rules. Never put `ready-for-agent` on a Security finding or fix. |

After a Stop without requeue, leave a Triage row in Needs you while its
issue is open and labelled `needs-triage`. A local or paired tick's request
to dismiss it becomes a proposal. The Day shift can still dismiss it from
the CLI or Console.

Target a Needs you row or open `agent-failed` issue from the Fleet check on
the machine that owns it. Recheck state before doing anything. A failure,
identified by its issue or otherwise its Command, gets at most two retries
in seven days. After that ask the Day shift. On a paired Console use `read`
plus `run` for retry or rerun, and `read` plus `act` for dismiss or label.
Keep anything outside these rules as a proposal. Filing or commenting
always needs a person to approve the exact command: an unattended tick's
is held as a Steward question carrying it. Withhold anything that
would carry private Security text.

An unattended session asks thirdshift to check its actions and records
everything else as proposals. An interactive session can use the owning
Console's checked `POST /api/v1/steward/action` with an existing scoped
steward token for an eligible target. Supply `action` (the allowed action
object with a one-line `reason`), `tick` (a unique `steward-`-prefixed stamp)
and `origin` (the name of the machine doing the interactive tick). Set
`action.do` to the action name. For retry, rerun or dismiss set `row` to the
check's exact row selector. For rerun also set `harness`. For label set
`issue` to `owner/repo#N` and name the labels in the `add` and `remove`
arrays. Keep the token out of output and notes. If the Console is
unavailable or refuses the action, keep it as a proposal.

## Open threads

In `open.md`, keep what each thread is waiting on and what was tried. For a
question use a Markdown heading containing its stable id. Use 1–64 ASCII
characters, with a lowercase letter or digit first, followed by lowercase
letters, digits or hyphens. Keep the same id and wording on later ticks
while the facts stay the same. Put any proposed command before the final
`Answer:` line so the tick can tell an unanswered question from an answered
one.

```markdown
## pause-sandbox-crons

Pause the sandbox repository's crons? They failed on the last three ticks.

Answer:
```

The Day shift can answer on the same line after `Answer:` or on following
lines before the next heading. Preserve the answer until the scheduled
tick reads it and records the decision.

## Failure catalogue

Read the Command log tail first (`<owner>/<repo>/commands/<kind>/<stamp>.log` under the logs directory the Session prompt names, on the host that ran it). Its `Stopped at:`, `Preserved:` and `Recovery:` lines say where the run stopped and how to resume it.

| Symptom in the log | Class | Action |
|---|---|---|
| Rate limit, HTTP 5xx, `503 UNAVAILABLE`, timeout, host overload, a harness plan limit already routed elsewhere | transient | Retry: `retry` the row, or `label` the issue to take off `agent-failed` **and** put back `ready-for-agent` (the Claim removed it). Dismiss a resolved row. |
| `This content was flagged for possible cybersecurity risk` (Codex implementing a `security-finding` or `security-fix` Ticket) | refusal | `rerun` the row on another logged-in Harness on the owning machine. If an eligible rerun isn't available, propose `thirdshift <issue URL> harness <other>` with the run's own Pass words. Dismiss a resolved row. |
| `Security review refused: Codex's cybersecurity safeguard` | refusal | Propose pointing that machine's `[security] harness` at another logged-in Harness, with a backup. After the Day shift approves and the change is made, use the logged Recovery command. |
| `Security review incomplete: … omitted a valid final line` | check the trace | Read the Session trace's last `result`. If a valid `Security review: {…}` line came before a stray last line (seen with agy), run the Recovery command. If the session says why it stopped (missing dependencies, say), retry once, then hand it to the user. |
| `Security review left N unaddressed introduced finding(s)` | real | Read the finding in the PR body. Give the Day shift the options. Once they decide, propose posting the decision on the issue and using the Recovery command. |
| `the Security fix Ticket includes private write-up text` | guard | thirdshift stopped advisory text from reaching a public Ticket. Nothing leaked; the next Security run retries. Note it, and treat a repeat on one harness as a pattern. |
| `the Security finding was triaged during its reproduction` | benign race | A Triage Pass labelled the finding mid-run. Dismiss the row. |
| `push … non-fast-forward`, `PR is a draft`, `merged, not open` | collision (#2095 shape) | A Fix Pass on one host and a Pickup Claim on another worked the same branch. Check that origin holds the work, clear the labels if nothing was lost, and note the occurrence. |
| `adopted head … has no recorded agent review` | held merge | Propose `thirdshift review <PR>`, then `thirdshift fix <PR> merge`. |
| `CI-fix found nothing to change on main` repeatedly while main stays red | outside the repo | The fix needs a server, secret or setting. Find the failing step and hand the infrastructure change to the user. Propose pausing Fix crons only if they keep merging churn. |
| `Base branch … hasn't changed since the last completed Security audit` after a failed audit | stale skip | A failed reproduction still counts as a completed audit, so the findings wait until the base branch changes or the user triages them. Tell the user. |
| Skipped at the Failure limit, or an entry in `failure_limit_skips` | stuck repo | `pickup.failure_limit` open `agent-failed` issues halt both Pickup and Triage on that repo. The entry stays, with a fresh last-seen time, while the Passes keep stopping, though the Activity log line came only once. Clear the transient ones; report the real ones. |

**Silent** is decided by log growth only (#2247). Before calling a run hung, check its process tree and CPU on the host: Scoring and long test commands read as Silent while they work.

A Console row marked slower than usual with a `0–0 min` usual time has no history behind it, so it isn't actually slow.

## Commands and gotchas

- **Background runs over ssh**: export the PATH the host's crontab uses (`$HOME/.local/bin:$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin`, plus any toolchain directory it adds). Then use `ssh -n -f host '… cd <launch dir> && nohup thirdshift … > /tmp/<name>.out 2>&1 < /dev/null &'`. Without `-f` and full redirection, the ssh session hangs.
- **Launch directory**: a run started from the Console or by hand may come from a checkout other than `~/repos/<repo>`. The Command log's `Run from the Launch directory …` line names it.
- **Dismissing**: `thirdshift dismiss <kind>-<stamp>` on the host that ran it, for example `pickup-20261115T171301-0500` or `secure-20261116T032701-0500`. An issue reference or the full command id can answer "row is not in Needs you".
- **Quoting**: quote `~` in remote commands (`'~/.local/bin/codex …'`) so it expands on the remote host. Use `ssh -n` inside loops and heredocs so ssh leaves stdin alone.
- **Edit TOML** with `sed` using a `|` delimiter, since `#` comments break a `#` delimiter. Print the edited lines, then parse the file (Python 3.11+ `tomllib`) to confirm it is still valid.
- **A harness is usable** on a host when a one-line headless prompt answers, such as `agy -p "Reply with the single word ok."`. Check that before routing work to it.
- **Triage readiness** is host-wide (`[triage] allow_ready_for_agent`) or per cron line (`thirdshift triage base <b> --allow-ready-for-agent`). Use the cron-line form when a host triages repos with different rules.
- **Console Plan usage "CLI not on PATH"** means the `thirdshift-console.service` PATH lacks the harness's directory. Add a systemd drop-in, `thirdshift-console.service.d/path.conf`, that sets the cron PATH.
- **Scoring**: a Grader must differ in Model from the Run it grades. To keep Scoring off a harness near its limit, set its `harness` and `fallback_harness` to the same other harness, with a different `fallback_model`.

## Quota

Each host's Passes wait at a ~500-call floor until the hourly reset, so a brief skip near the end of the hour is the gate working. A floor every hour has a cause. Measure it before changing anything:

- **Call-heavy Passes**: a Fix or Review Pass sweeping a repo with many open PRs can cost hundreds of calls per pass.
- **Polling overhead**: every cron firing costs calls even when it finds nothing to do. Count firings per hour from each host's crontab. If quota still floors in an hour when no runs started, the polling is the cause.

The fix is spacing out cron schedules, which is the user's call: propose slowing idle repos and keeping busy ones frequent.

## Disk

On a tight host, consider proposing cleanup of regenerable data:

- `cargo clean` in thirdshift clones;
- `docker builder prune --filter until=168h`.

These are the user's to remove: `/tmp`, Docker volumes and images, web roots, and other services' data. Moving logs or harness homes to a bigger volume is also the user's call; record the result in `fleet.md`.
