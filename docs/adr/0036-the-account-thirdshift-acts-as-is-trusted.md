# The account thirdshift acts as is a Trusted account

This amends the **Trusted account** rule, which until now was the repository's owner, members of the organization that owns it and its collaborators.

Every host in the fleet authenticated `gh` as one person, so all of them shared that person's 5,000-an-hour GitHub quota (#739, #1993). A GitHub App installation token has its own, larger limit. A host that authenticates as the App acts on GitHub as `<app>[bot]`: the issues, pull requests, comments and `ready-for-agent` labellings it makes come from that bot. GitHub gives the bot no `OWNER`, `MEMBER` or `COLLABORATOR` association, and its collaborator check answers 404. Under the old rule, a Review or Fix Pass would refuse the fleet's own pull requests, Pickup would pass over Specs that thirdshift itself handed back, and sessions would lose the fleet's own comments.

So the login thirdshift's own credentials act as is also a Trusted account. REST spells a bot's login `<app>[bot]` and GraphQL spells it `<app>`, so the two are compared without that suffix. It is the login the **Quota wait** already resolves and caches per credential: `gh api user`, else GraphQL `viewer`, else `gh auth status`. The rule stays fixed, with no **User config** setting. An issue author whose association is not trusted is now checked as an actor is, by repository membership and then that login. Comments and Base CI reports are checked by association and that login only, with no membership read for each one.

## Considered Options

- **A User config list of trusted bot logins.** Rejected: it makes trust configurable on each host, which the rule has refused so far, and a host whose list is wrong would trust or refuse work silently. (Spec #2384, 2026-12-01, later adds a narrower list for intake Apps' issues, per repository and with limited triage roles. It does not cover the fleet's own login, which stays automatic.)
- **Trust any GitHub App installed on the repository.** Rejected: any installed App, such as a third-party bot that writes text, would become trusted, and checking installations needs the App's own JWT.

## Consequences

- Under the original rule, a host signed in as a person could only trust an App by its repository role. The amendment below allows an App the host has acted as to remain trusted.
- The Quota wait stays keyed by login, not by App installation: one App's hosts share one quota, as one person's did. Each installation token is a new credential, so the identity cache replaces a login's earlier credential instead of keeping one entry per token.
- If the login cannot be resolved, a check that reaches it fails instead of leaving the author out, as an unreadable membership already does.
- An untrusted association now costs one more GitHub read, and with an unknown credential, one identity read, before the author is refused.

## Amendment from #2486

When GitHub confirms that thirdshift's credentials act as an App, thirdshift
remembers the bot login on this machine for that GitHub hostname. The same
Commands and Console trust it across credential switches and `GH_CONFIG_DIR`
profiles, for every check that trusts the current login. GraphQL actors typed
as `Bot` can use the bare App name. A person's login is matched in full.

Only `api user` or GraphQL `viewer` can confirm an App. For a bare `viewer`
login, the viewer and the Bot account must have the same global node ID.
`gh auth status` still supplies the current login as a fallback. The App
record holds logins and first and last use times separately from the Quota
wait cache. Successful GitHub requests and identity checks can advance last use
for an existing entry. A missing entry needs a fresh confirmation, including
after a removal or a failed write.
An unreadable record produces a warning and leaves the current-login and
repository checks in place. Listing and removal use `thirdshift trusted-apps`.

## Amendment from #2623

The self check counts the acting login only after that account is confirmed
as a person or as a GitHub App. The GraphQL viewer's type is that
confirmation. A `Bot` viewer's acting login is the App's `<app>[bot]` login
even when the REST alias lookup cannot answer; the node-ID check remains the
way to confirm a bare viewer login whose type is still unresolved. GitHub
types `viewer` as `User` for an App as well, so a `User` typename whose node
ID is the Bot's is that App, not the person who holds the bare name. While the
type is unresolved, a bare login is not matched to that unconfirmed acting
login, so a person who holds the App's bare name is not thirdshift itself.
The self check and review markers then match the confirmed login in full.
They do not strip `[bot]`: a same-named person is not the App, and a
person's login is not `<login>[bot]`. GraphQL actors typed as `Bot` are
still stored with the bot suffix before that comparison.
