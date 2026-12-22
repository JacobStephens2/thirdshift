# Owning hosts release reservations on proof of death

Issue #1959 extends [ADR 0017](0017-pickup-reserves-issues-on-origin.md).
An orphaned CI reservation stopped Base branch repair across the fleet twice,
for eleven days and five days. Scheduled Pickup, Fix, Review, Triage, Architect,
Security and Release Passes inspect origin reservations before choosing work.
The owning Linux host may release a reservation when it confirms that the PID
is absent, the boot ID changed, or the PID's start ticks differ on the same boot
and in the same Linux time namespace. Linux reports ticks with the reader's
time namespace offset.
New reservations require the same Linux process identity as Command records.
Host means the same OS hostname recorded in the reservation. This contract assumes
distinct hostnames and a shared PID namespace between that host's Commands.
Matching identities survive wall-clock steps and suspension. Failed probes and
malformed identities supply no proof of a reboot or PID reuse. `Started` gives
the display time and Inbox age. A legacy local reservation with a valid PID and
`Started` can be released automatically only when that PID is confirmed absent.
Command scratch records the same identity and requires its own local lease
before cleanup.

This is the one automatic recovery exception to ADR 0017's human recovery rule.
It is evidence of death, not expiry: age alone never authorizes deletion.
Deletion expects the exact observed SHA with `--force-with-lease`; a replaced
owner survives a lost lease. Releases and failed leases name the ref, process,
start time and blocked work on stderr and in the Activity log. Recovery changes
no Claim or pull-request label.

Reservations belonging to another or unknown host and those without a usable
process identity can require the Day shift. Once one has blocked work and has
been held over 24 hours, Needs you shows its owner, age, blocked work and exact
release command. The 24 hours decides reporting only. Console and status refresh
these refs without deleting them; deletion or a different SHA clears the old row,
while unavailable origins retain the observation. Dismissal can be undone; it
never releases the reservation and applies only to that exact ref and SHA.
