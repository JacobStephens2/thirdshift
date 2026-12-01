# Grilling: #2371, Add copy cli command button to thirdshift overview sections

Issue: https://github.com/JacobStephens2/thirdshift/issues/2371
Research: GLOSSARY.md (**Inbox**, **Needs you**), docs/guide.md "Inbox" and `thirdshift status`

## Round 1 (open)

**Q1.1 - Which sections.** The screenshot's sections are the **Inbox** groups: Needs you, Ready for review, Landing, Working, Done, Resolved. `thirdshift status` prints all of them, and nothing in the CLI prints one group alone. The options:
- (a) Every Inbox group gets the button.
- (b) Only Needs you.

*Recommended:* (a). The flag that prints Needs you prints the others for the same cost, and the Glossary promises every Console view has a CLI command.

*Answer:* 

**Q1.2 - The command.** The options:
- (a) `thirdshift status --group <group>`: group names as kebab-case (`needs-you`, `ready-for-review`, `landing`, `working`, `done`, `resolved`), repeatable, and it works with `--local`, `--machine` and `--json` (the JSON keeps its version and holds only those groups).
- (b) A new command, `thirdshift inbox <group>`.

*Recommended:* (a). It is the same view filtered down, so it belongs on the same command and API.

*Answer:* 

**Q1.3 - What the button copies.** The options:
- (a) The command for the group plus the machine filter the page is showing, e.g. `thirdshift status --group needs-you --machine server`, with no `--json`. The button sits on the group heading in Overview and in the group's own folder.
- (b) The bare group command only.

*Recommended:* (a). A pasted command should show the fleet steward what you were looking at. Without `--json` it suits a person as well as an agent, and an agent can add `--json`.

*Answer:* 

**Q1.4 - Readiness.** Once Round 1 is settled, should this go straight to `ready-for-agent` as one Ticket, with no Spec?

*Recommended:* Yes. It is one CLI flag and one Console button.

*Answer:* 

## Settled by earlier answers (shout if any is wrong)

- None yet.

## Research results (2026-12-01)

- `thirdshift status` has `--json`, `--local`, `--machine` and `--all`, and no group filter. Confirmed by docs/guide.md.
- The Console has each Inbox group in Overview and in its own folder. Confirmed by docs/guide.md:526.

## Waiting on research

- None.
