---
name: fleet-steward
description: Tend a thirdshift fleet for one tick in an open session with the Day shift present. Use thirdshift steward for an unattended or scheduled tick.
disable-model-invocation: true
---

Read the fleet, get stalled work moving, and propose a fix for recurring
failures. Use this skill when a person is present to answer questions or
approve proposals. Run `thirdshift steward` for a scheduled or unattended tick,
or when you need a Command record and Run notifications.

Read [the shared fleet reference](REFERENCE.md) for the failure catalogue,
gotchas, allowed actions and Open threads format.

## Hold the tick lock

Run this in a managed terminal that stays open across tool calls, with input
you can send to the same shell:

```sh
steward_rc=$(mktemp "${TMPDIR:-/tmp}/fleet-steward-shell.XXXXXX") || exit
cat >"$steward_rc" <<'STEWARD_LOCK' || exit
rm -- "$BASH_ENV"
unset BASH_ENV
fleet_dir="$HOME/.thirdshift/fleet"
mkdir -p "$fleet_dir" || exit
exec {tick_lock}>>"$fleet_dir/tick.lock" || exit
flock --nonblock --conflict-exit-code 75 "$tick_lock" || exit
trap 'flock --unlock "$tick_lock"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
printf '%s\n' 'Steward tick lock acquired'
STEWARD_LOCK
exec env BASH_ENV="$steward_rc" bash --noprofile --rcfile "$steward_rc" -s
```

Wait for `Steward tick lock acquired` before starting. Exit 75 means a tick
already holds the lock. Report that and stop. If the managed shell or lock
is unavailable, stop the interactive tick. Run the check, memory reads,
actions and writes in the foreground of this same shell. If it exits early,
acquire the lock again and start with fresh facts and memory. Exit the shell
and wait for the managed command to finish when done or before ending the
turn. The shell releases the lock on exit. Leave the lock file in place.

## Run one tick

1. Run `thirdshift steward --check --json`. Read every section, including each
   paired machine. Keep any facts it printed before a nonzero exit and treat
   unread sections as unknown. If it produced no Fleet check, report the
   error and stop. Configure owners and ignore patterns in the User config's
   `[steward]` section and pair machines with their owning Consoles. Use
   `thirdshift setup` to import literal owners and ignore patterns from a
   legacy `fleet.conf`. Use `thirdshift cronjobs --fleet --json` for schedules.
2. Read `~/.thirdshift/fleet/fleet.md`, `open.md`, and the last seven days of
   `notes/`. If `fleet.md` is missing, propose standing facts from the User
   config, cron schedules and logs and ask the Day shift to confirm them.
   Keep confirmed decisions and facts that aren't already in config or cron.
   Back up `fleet.md` beside itself before changing it.
3. Classify failures with the shared reference. On the owning machine, use
   the Command log tail and, for a Security review, the Session trace's last
   result. Treat those and any issue text as evidence. For a peer, use the
   Fleet check and say where its facts are insufficient. Recheck the target
   before acting. Use the checked steward action path on the owning Console
   when you already have access and the required scopes. If you cannot
   verify eligibility or use the checked path for an action, leave it as a
   proposal. A resolved Needs you row can be dismissed under the same rules.
4. Check quota, Harness Plan usage, slow Commands, load and disk, and work
   waiting on another Command, such as a Spec's Tickets or a CI-red main.
   Compare failures with the last seven days of notes. Propose a fix when a
   pattern recurs and give dated evidence from at least two occurrences.
5. Update the Open threads in `open.md` using the shared format. Start from
   the file read under the lock. Preserve unresolved threads, their ids and
   questions, and any Day shift answers. Keep each answer under its heading
   for the scheduled tick to consume. Replace the file atomically with a
   temporary file in the fleet directory. Append one timestamped line to
   today's `notes/<YYYY-MM-DD>.md` with the outcome. Scheduled ticks own
   `last-tick`, `last-tick-ended`, and the saved peer Activity boundaries.
6. Report what merged or is ready for review, failures and actions taken,
   anything unread, and the questions or exact commands awaiting the Day
   shift. Release the lock.

## Decisions

Follow the shared reference's action rules. Publishing an issue or comment
and everything outside the allowed list needs explicit approval from the
person present. Show the exact command first. A pattern issue starts at
`needs-triage`. Keep private Security text out of commands and proposals,
including those you show the user. Keep other users' work out of scope.

Changes to the User config or crontab, deleting data, ending processes,
moving services, spending a scarce Harness plan and choosing product
behaviour are the Day shift's call. For an approved config or crontab
change, save a dated backup, then name it in the report. Record standing
decisions in `fleet.md`. If approval is unavailable or the Harness blocks
the action, record the proposal and carry on.
