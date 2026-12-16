# The Console runs all the time, but only reads and does what the CLI does

ADR 0009 rejected a long-running `thirdshift watch`: it has to be kept alive, it keeps running the old binary after `thirdshift update`, and when it hangs nobody notices. The **Console** needs something listening, so `thirdshift console` runs all the time, on 127.0.0.1, behind the machine's own Caddy or Apache. It stays within the spirit of ADR 0009 for three reasons:
- **It never starts work.** Every Command is still started by the operating system's scheduler or by a person. The Console's actions are **Stop**, which is the CLI's `thirdshift stop`, and setting its own look, which is `thirdshift console theme` and `thirdshift console sections` (amended 2026-10-19, #711 Q46). It also records judgments only a person makes: dismissing an item in **Needs you** or Ready for review (#919), and, for evals, scoring a sampled **Run**, confirming or correcting a **Bug origin**, and approving a proposed **Eval task**. Each is also a CLI command with `--json`, and none starts work (amended 2026-10-21, #698 Q6.9, and 2026-10-23, #919 Q1.2). Superseded 2026-11-05 by [ADR 0026](0026-each-console-serves-an-api-that-can-do-what-the-cli-can.md) (#1142 Q2.1): the Console's API can start Commands when a signed-in person or a token holder asks, but it still never starts work of its own accord.
- **It survives updates.** It re-executes itself when `thirdshift update` replaces the binary.
- **A hang costs no work.** A Console that hangs loses no Run; the next request shows it's down.

It reads what each Command writes about itself, its **Command record** and its logs, so it remembers nothing that a restart would lose, except sign-ins. It also reads GitHub once a minute, to learn whether the **Day shift** has acted on a row in **Needs you** or Ready for review, and keeps the answer in a file: see [ADR 0023](0023-the-inbox-reads-github-to-learn-the-day-shift-acted.md) (amended 2026-10-23, #919 Q2.9). Like `status`, it reads the account's crontab to tell when a **Steward tick** is missed, and the first read that finds new steward entries writes when it saw them to `_machine/steward-entries.json`, so a new entry gets three ticks of its own (amended 2026-12-15, #2515). A restart loses nothing: the file only makes a new entry wait.

## Considered Options

- **No thirdshift process, with the web server serving the records, the logs and a static page.** Rejected:
  - The web server runs as its own user and can't enter the home folder.
  - Keeping **Security run** logs off the page would mean a deny rule in the web server's config for every Security log folder. A kind of log added later would leak until someone remembered its rule.
  - In the Console, thirdshift runs as its owner and decides what to show in code, under test.
- **Started on demand in a terminal or tunnel.** Rejected as the main way: a page that is down whenever nobody remembered to start it is no use from a phone. It still works this way with `--no-sign-in` over an SSH tunnel.

## Consequences

- `console install` writes a system unit that runs as the user, the same way other long-running apps are kept on both machines today. It prints a script for `sudo` that writes the unit and the proxy's site file.
- Every view and action on the page is also a CLI command with `--json`, and a test pairs them.
- The only part of the User config the page writes is its own look, under `[console]`: the chosen **Theme** and the hidden sections. It never writes the allowlist, the addresses or any other section, so a signed-in browser can't change who may sign in. Agents use the CLI, not the page, and no HTTP API is promised to anyone. Superseded 2026-11-05 by [ADR 0026](0026-each-console-serves-an-api-that-can-do-what-the-cli-can.md) (#1142): each Console serves `/api/v1` behind scoped tokens, and its `admin` scope writes the User config. The allowlist and tokens are still never written through it.
- Async code (axum on tokio) lives only inside the Console. The rest of thirdshift stays blocking.
