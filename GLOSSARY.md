# thirdshift

A factory that turns a GitHub issue into a ready-for-review pull request, or on request a merged one, by running unattended agent sessions against it: the humans are the day shift, the agents work the third shift. Quality over quantity: a pull request marked ready for review, or merged by the factory, is one the factory stands behind.

## Language

### Issues and triage

**Day shift**:
The human half of the workflow: shaping work into issues the factory can take on (grilling, specs, tickets), and reviewing the pull requests it delivers, except those a **Ticket run** merges in a **Self-merge**.
_Avoid_: planning phase

**Issue URL**:
The GitHub issue link the factory is given to implement, e.g. `https://github.com/<owner>/<repo>/issues/<n>`.
_Avoid_: ticket, spec link

**Report**:
Free text describing a problem for a **Triage run** to investigate, such as an email, chat message, call transcript or machine alert.
_Avoid_: intake, ticket, review reports (a code review's own output)

**Spec**:
An issue describing a multi-session piece of work, what is being built rather than how each session does its share, made of **Tickets**: its GitHub sub-issues. See [Spec](https://www.aihero.dev/ai-coding-dictionary/spec) in Matt Pocock's AI Coding Dictionary.
_Avoid_: PRD, parent issue

**Ticket**:
An issue scoping one session of work, standing alone or as a sub-issue of a **Spec**. A Ticket in a Spec can block or be blocked by sibling Tickets; the order of work falls out of those GitHub "blocked by" links. See [Ticket](https://www.aihero.dev/ai-coding-dictionary/ticket) in Matt Pocock's AI Coding Dictionary.
_Avoid_: task, sub-task

**Ready issue**:
An open issue a **Pickup run** may take: labelled `ready-for-agent`, written by a **Trusted account** or a named author, with its most recent `ready-for-agent` labelling made by a Trusted account and with later title and body edits only by Trusted accounts or the authorized author, with no label that makes an **Unready Ticket** and no **Claim**, not a sub-issue, not a **Base fix**'s or a **Security run**'s fix issue, with no open blocker, either never started (no **Issue branch** and no pull request) or handed back at or after the last **Claim** ended, as recorded in its label history: by the **Day shift** applying `ready-for-agent`, or by thirdshift putting it back on a Spec whose Spec run ended only waiting, which it does only when only Trusted accounts or the authorized author have edited the Spec since its last Trusted `ready-for-agent` labelling, and otherwise labels the Spec `needs-triage`, and only when each of its open Tickets in its repository passes the Trusted account check for Tickets, and otherwise labels it `agent-failed`, left untouched long enough that whoever is shaping it has finished, and, if it is a **Spec**, with a **Startable Ticket** or with every Ticket closed and a resumable **Spec branch** on `origin` (the latest numbered branch, with no PR or an open PR). A hand-back made in the same edit as the Claim's removal counts in either listed order at that timestamp; a Claim applied at the same timestamp leaves the issue Claimed. On a Spec, the label says its Tickets are published. A `ready-for-agent` Ticket inside a Spec is not one: it is reached through its Spec, when the Spec is itself a Ready issue.

An open pull request whose latest locally recorded Run ended at a **Self-merge check** hold keeps its issue waiting for the **Day shift**, even after a hand-back.
_Avoid_: queued issue, backlog item

**Trusted account**:
The repository's owner, a member of the organization that owns it, a collaborator on it, the account thirdshift's own `gh` credentials act as, or a GitHub App whose bot login GitHub has confirmed for thirdshift's own credentials on this machine and GitHub hostname. That acting login counts only once the account is confirmed as a person or as a GitHub App. While that confirmation is unresolved, a bare login is not that acting account. Commands and the **Console** share the remembered Apps across `gh` profiles. The Day shift can list or remove an App. The rule is fixed, with no **User config** setting. An issue author's `authorAssociation` of `OWNER`, `MEMBER` or `COLLABORATOR` counts. For an actor without a trusted association, thirdshift checks its own accounts and, where needed, repository membership. A **Spec run** stops before starting the Ticket run of a **Ticket** whose author is neither a Trusted account nor a named author, or whose title or body anyone else edited after the later of the Ticket's and its Spec's last `ready-for-agent` labellings by a Trusted account. A Ticket needs no `ready-for-agent` labelling of its own: the labelling that counts is its Spec's, checked when a **Pickup run** takes the Spec. **Ticket runs** and **Spec runs** check their issue again before a session, **Resume**, push or **Self-merge**. Title or body edits since a few minutes before the run started may come only from Trusted accounts or the issue's authorized author. A **Fix run** accepts only a Trusted account's edits on every linked closing issue (retaining previously linked ones during that run) around every **Repair**, **Resume**, push and **Self-merge**, and a **Review run** or pull-request **Custom process** accepts only a Trusted account's edits on every linked closing issue before writing `.thirdshift-review-input.md`, before and after each **Step**, session, **Repair** and **Resume**, before **Delivery** pushes fixes or posts its comment, and through any **Self-merge**, without drafting the pull request. The named-author exception does not apply to those pull-request checks. A **Review run**, a **Fix run**, or a pull-request **Custom process**, including one started as a **Pass**, also stops before using a linked closing issue unless that issue's author is a Trusted account and no account that is not one has edited its title or body. Each session that works on an issue gets the issue from thirdshift, written into its worktree again before the session starts: its title, its body, and only the comments by Trusted accounts and the issue's authorized author, each other comment replaced by a line saying it was left out. The **Session prompt** and **Factory skills** tell the session to work from that and not to fetch the issue's comments itself.

**Pickup runs**, **Spec runs**, direct **Issue URL** runs and existing-issue **Triage runs** can trust a named author through the repository's **User config** or the Command's `trust-author` option. The exception covers that author's own edits and comments on the issue. Ready labellings still require a Trusted account. Triage requires Bubblewrap isolation and limits the roles the run may publish. The **Activity log** records the issue and login, and the **Run notification** names the author.

Pickup, Triage, Architect and Security runs started as **Passes** may further exclude named authors with the repeatable `skip-author <login>` word, matching logins case-insensitively, with no **User config** setting. Architect and Security apply the list only when deciding which issues go first. On Pickup, a skipped Spec author excludes the whole Spec; a Spec run dispatched by that Pickup Pass also stops before a skipped author's Ticket, with the same failure handling as an untrusted Ticket author. These exclusions apply to Passes.

**Unready Ticket**:
An open **Ticket** labelled with a triage role that says it is not agent work: `ready-for-human`, `needs-info`, `wontfix` or `needs-triage`. A **Spec run** never starts a **Ticket run** for one, nor for a Ticket it blocks. An open Ticket with no triage label is taken. A Ticket with sub-issues of its own is treated as one too.

**Startable Ticket**:
An open **Ticket** in its **Spec**'s repository, with no sub-issues of its own, no open blocker, and not an **Unready Ticket**: one a **Spec run** could start if no Ticket were running. A Spec run starts only these, and a **Spec** with open Tickets but none startable is not a **Ready issue**; an all-closed Spec with a resumable **Spec branch** may be Ready for its **Spec review** and **Delivery**.

**Claim**:
The mark that a Run is live on an issue: thirdshift labels the issue `in-progress`, in place of `ready-for-agent` if it has that, when a **Ticket run**, a **Spec run** or a **Custom process** starts on it, whether started on its **Issue URL** or by an **Architect run**, a **Pickup run** or a **Security run**, or in place of its prior triage role and `agent-failed` when a **Triage run** starts on an existing issue. A **Ticket run** in a Spec run and a **Base fix** make none. It lasts only while the Run is live, and ending it leaves the issue marked with how the Run ended. A Run whose pull request is ready for review, or whose **Self-merge** was held with its pull request ready, takes it off and puts nothing back: the open pull request stands for the work, unless every route refused a safeguard, which swaps the Claim for `agent-failed` instead. A Self-merge that closed the issue takes it off; one that merged without closing the issue leaves it until the issue is closed. A Failed run with work on `origin` swaps it for `agent-failed` (see **Failure limit**), as does a failed Security fix even with nothing on `origin`, so it stays with the Day shift. A Ticket run that fails with nothing on `origin` to take over, no **Issue branch** and no pull request, releases it, putting `ready-for-agent` back, unless every route refused a safeguard, which swaps the Claim for `agent-failed` instead so the next Pickup run does not take that refusal again. A Run that fails because the host ran out of disk space releases it even with work on `origin`, which stays there, without `agent-failed`: the failure is the machine's, not the issue's. A Security fix still swaps it for `agent-failed`. A **Paused Command** on an issue releases it too, even with work on `origin`, without `agent-failed`, putting `ready-for-agent` back when the Claim took it off unless an account that is not a **Trusted account** edited the issue since its last `ready-for-agent` labelling, when it leaves `needs-triage`, or unless it is a Security fix, which swaps it for `agent-failed`. A Spec run, or a **Custom process** landing a Spec's Tickets, whose undone **Tickets** are all only waiting, on a person or on other work, puts `ready-for-agent` back on its Spec without `agent-failed` (see **Ready issue**), unless it is a Security fix, which is swapped for `agent-failed`. A **Stop** leaves `needs-triage`, and a bug Ticket run that cannot reproduce the bug leaves `needs-info`. A Triage run on an existing issue replaces its Claim with the resulting triage role when it finishes, with `needs-triage` on a Stop asked to requeue, with `ready-for-human` on any other Stop, with `ready-for-human` and `agent-failed` on other failure or interruption, and with `needs-triage`, without `agent-failed`, when it ends as a **Paused Command**. A recommendation-only Triage run makes no Claim. Ending a Claim finishes even after Command interruption.
_Avoid_: lock (a lock is per machine and ends with its process), assignment

**Failure limit**:
The number of open issues the factory failed on, labelled `agent-failed`, at which a **Pickup run** or a **Triage run** started as a **Pass** takes no more, set in the **User config**. thirdshift puts the label on in place of the **Claim** when a **Failed ticket run**, a **Failed spec run** or a failed **Custom process** on an issue leaves work on `origin`, when every route refused a safeguard even with nothing on `origin`, or when a Triage run on an existing issue fails, whatever started it. A failed Triage run also leaves `ready-for-human`, which still waits for the Day shift. A held **Self-merge** that leaves its pull request ready gets none, unless every route refused a safeguard, which still swaps the Claim for `agent-failed` and counts. Neither does a **Stop**, a **Paused Command**, a Spec run that is only waiting, or a Run that failed because the host ran out of disk space. The label comes off when the **Day shift** acts on the failure: by putting `ready-for-agent` back, by taking `agent-failed` off to take the issue over, or by closing it, which the **Sweep** clears; removing `ready-for-human` alone is not acknowledgement. The next Claim also takes it off. It keeps a broken **Base branch** or **Harness** from failing every **Ready issue** or `needs-triage` issue in turn. A pull request that is ready for review or merged never counts, so the factory keeps working while reviews wait, unless every route refused a safeguard: that issue is labelled `agent-failed` and counts even though the pull request stays ready.
A **Sign-off hold** ends ready for review and adds nothing to the Failure limit.
_Avoid_: Claim limit (former name), WIP limit, concurrency (it counts issues waiting on the **Day shift**, not Commands in flight)

**Command limit**:
The number of live **Commands** on one repository on one machine at which a **Pass** there is skipped, set in the **User config**, one by default. Every live Command counts, a Ticket run started by hand on an **Issue URL** included, together with the Spec run or Ticket run each Pass dispatched, but only a Pass is ever skipped for it: a Command a person types always runs. Passes of different kinds may run side by side up to the limit, but never two **Architect runs** or two **Security runs** on one repository at once. It counts no other repository; load across a machine is the **User config**'s memory, load and disk waits.
An Experiment independently holds back every Pass of its OS account across the machine's repositories, including while it waits for live Runs to end.
_Avoid_: Pass lock (former, one-wide form), concurrency limit, parallel

**Sweep**:
A **Pickup run**'s or a **Triage run** **Pass**'s removal of `in-progress` and `agent-failed` from every closed issue in the repository that still has them, of `in-progress` from every open issue that also has `agent-failed`, and of `in-progress` from closed pull requests, with other labels kept. Each Pickup run or Triage run Pass that is not skipped for its **Command limit** makes one, before it holds the repository against its **Failure limit**. A Sweep that fails is a warning, never a failure.
_Avoid_: cleanup, garbage collection

### Repository and branches

**Launch directory**:
The directory a **Ticket run** or **Fix run** is started from. It must pass **Origin match**, and its checked-out branch is normally the **Base branch**. Base branch validation and optional pulling share one sampled origin commit; **Worktree** acquisition samples independently. Both runs work in their own worktrees, never in the Launch directory.
_Avoid_: originating workspace, launch repo

**Origin match**:
The rule that the **Issue URL**, or a **Fix run**'s pull request, must belong to the same GitHub repository as the `origin` remote of the **Launch directory**. A mismatch stops the run before any work happens.

**Base branch**:
The branch the work branches off and the pull request targets. Normally the branch checked out in the **Launch directory**; for an **Architect run** or a **Pickup run** whose command names a branch, that branch, whatever is checked out; for a **Ticket run** in a **Spec run**, the **Spec branch**; in a **Continuation** with an open pull request or a **Fix run**, that pull request's base instead.

**Worktree**:
A [factory-owned checkout](docs/guide.md#worktree-ownership-and-cleanup), on an **Issue branch** for a **Ticket run**, on a **Spec branch** for a **Spec run**, on a pull request's head branch for a **Fix run**, or detached for an **Architecture review**. It is retained whenever ownership is uncertain or the work could not be preserved elsewhere.

**Issue branch**:
A branch a **Ticket run** works on for one issue: `issue-<n>` (the first), then `issue-<n>-branch-<k>` for k ≥ 2. A number counts as used once its pull request is merged or closed, even if the branch itself was deleted.

### Agent sessions

**Factory skills**:
The skills in `skills/`, each named `thirdshift-<skill>` and placed in each **Ticket run**'s worktree for its **Harness** to find: adapted copies of Matt Pocock's skills, designed to run headless with no human in the loop.
_Avoid_: the skills (ambiguous with `.claude/skills/`)

**Session prompt**:
The message thirdshift starts or resumes an agent session with. It carries the **Ticket run**'s facts (issue, **Base branch**, **Issue branch**, pull request) and names the **Factory skills** to use. Written by thirdshift, not by a human.
_Avoid_: instructions, system prompt

**Harness**:
The headless agent CLI that runs an agent session, named as its CLI is: Claude Code (`claude`), Codex (`codex`), Antigravity CLI (`agy`), Grok Build (`grok`), Muse Code (`muse`), OpenCode (`opencode`) or Kimi Code (`kimi`). One per **Step**, chosen by the Step, else the command, else the **User config**'s ordered routes (or `security.harness` and `security.routes` for a **Security run**, a **Security review**, and a **Ticket run** on an issue labelled `security-finding` or `security-fix`) according to available **Plan usage**, else the User config's default Harness, else Claude Code. A command or Step choice of Harness, Model or Effort still wins over those Security routes. A **Resume** stays on its session's Harness.
_Avoid_: agent, provider, backend

**Harness error**:
A session that ends with its **Harness**'s own structured execution error. A session thirdshift ends at the **Silence limit** is treated as one. **Plan-usage limits** and safeguard refusals are separate outcomes. A safeguard refusal starts the **Step** again on the next untried route, as a Harness error does, and creates no cooldown. A Harness, Model or Effort the command or a Step chose is not rerouted, and neither is an **Experiment** or a **Scoring run**. When every route refuses, the **Command** fails with that refusal as its cause.
_Avoid_: crash, Internal error (Grok's diagnostic)

**Model**:
The model a **Harness** runs a session on, such as Opus 5.5 or GPT-6.1-Sol. One per **Step**, defaulting to the **Command**'s resolved choice even when the Step names another Harness; the Command's choice comes from the command, else the **User config** for the Command's Harness, else the Harness's own default.

**Effort**:
How hard the **Model** reasons in a session, such as `high` or `max`. One per **Step**, defaulting to the **Command**'s, chosen the way the Model is.
_Avoid_: reasoning level, thinking budget

**Issue route**:
A **Harness**, **Model** and optional **Effort** named in the **User config** under `harness.issue_routes`. A `route:<name>` label currently applied by a **Trusted account** selects it for the **Ticket run** or **Spec run** that a **Pickup run** dispatches, for a **Spec run** started on an **Issue URL**, or for a **Ticket run** inside a Spec run. The command's choices take precedence. The route pins implementation, **Resumes** and **Repairs**, and the **Security review** uses its own configured routes. Pickup checks the label and the route before the **Claim**. It leaves the issue Ready and looks for the next one if the route is unavailable, the name is unconfigured or multiple current route labels were applied by Trusted accounts.

**Resume**:
A continuation of the same agent session, started once when that session ended its turn with background work still running, which was killed with it: thirdshift takes it as work the session was waiting on. Its **Session prompt** asks the agent to re-run that work in the foreground and finish. Any session **Step** of a **Process** can get one, a **Ticket run**'s implement session included. A Resume that ends the same way gets no second Resume and does not fail the Process: the work may have been abandoned rather than awaited, so thirdshift names it in a progress line and carries on, and the Steps that follow decide the outcome. If the Process then fails, as a **Failed ticket run** for instance, its cause names the killed work ahead of the Step that failed. A Resume is not a **Repair** and does not count against the Repair cap.

**Plan usage**:
How much of a coding subscription's allowance has been used on a **Harness**, across its **Plan windows** and any spend cap, and whether included work can still run on it.
_Avoid_: usage (ambiguous with **Session usage**), quota (ambiguous with **Quota wait**)

**Plan window**:
One allowance period within a subscription's **Plan usage**, such as a 5-hour or 7-day window, with its utilization, status and reset time when reported.
_Avoid_: rate limit (includes transient throttling), quota window

### Factory work

**Command**:
One invocation of thirdshift that does factory work: a **Ticket run** or **Spec run** started on an **Issue URL**, an **Architect run**, a **Pickup run**, a **Security run**, a **Review run**, a **Fix run**, a **Triage run**, a **Release run**, a **Scoring run**, an **Experiment**, a **Custom process**, or a **Steward tick**. Each belongs to a repository, or to the machine when its work covers no one repository, as a Steward tick does. A child Ticket run, whether for a **Spec**'s **Ticket** or a **Base fix**, and a **Ticket run** or **Spec run** a Custom process starts, are part of the command that started them, not commands of their own. Interruption stops its ordinary CLI work and prevents more from starting, while Failed ticket run salvage, confirmed Self-merge completion, Claim ending and Spec accounting still finish; finishing never clears the recorded interruption.
_Avoid_: invocation, job

**Paused Command**:
A **Command** that stopped because no allowed **Harness** had available **Plan usage**, or an **Experiment** or **Scoring run** that stopped at a plan-limit warning or rejection, with outcome `paused`. Its **Command record** keeps the stopping Harness and **Plan window**, utilization and reset time when reported, and the command that resumes or continues it. Resuming or continuing picks up the same work with finished **Trials**, **Scores**, **Steps** and **Tickets** kept. One whose **Claim** put `ready-for-agent` back can be taken up by a later **Pickup run** once Plan usage allows, so it sits in Done rather than **Needs you** and its **Run notification** is saved without emailing when only unmerged runs are emailed; any other waits in Needs you as Paused until a later Command resumes the same work or the **Day shift** makes a **Dismissal**. This is separate from interruption, and is neither success nor failure.
_Avoid_: failed Command (for a plan-limit pause)

**Quota wait**:
The time until GitHub's quota for a GitHub user resets, during which **Passes** are skipped and running **Commands** wait instead of failing. It lasts only while fewer than the reserve of 500 remain.
_Avoid_: plan limit, Plan usage

**Connection wait**:
The time a running **Command** keeps trying GitHub, through `gh` or `git`, while a dropped connection keeps it from being reached, before it takes the failure as final: up to fifteen minutes for one outage, however many calls share it. Only failures to connect wait; an answer from GitHub, even a refusal, keeps its own handling. A read is tried again freely; a write is sent again only when it never left, or when a read shows it did not take effect.
_Avoid_: retry, offline mode, Quota wait (which waits out an exhausted quota)

**Ticket run**:
One invocation of the factory on a single issue that is not a **Spec**, from launch to cleanup, normally ending in one pull request ready for review, or a **Self-merge** when its command or the **User config** asks for one. A Ticket run on an issue labelled `bug` reproduces the bug before fixing it, in a fresh Ticket run or a **Continuation**, except for **Flaky-test Tickets**, Security fixes and **Base fixes**, which have their own flow. A Continuation whose **Issue branch** has commits beyond the **Base branch** reproduces at their merge base, then checks the fix on the branch; a fix already there still goes on to review and the pull request. If the bug is not reproduced, including when it is absent at that merge base, the Ticket run ends successfully with triage notes and `needs-info` on the issue, without opening or merging a pull request. Started directly on an **Issue URL**, by a **Spec run** for one of its **Tickets**, by an **Architect run** for the Ticket its **Architecture review** published, by a **Pickup run** for the **Ready issue** it took, or by a **Security run** for a **Security finding** it fixes. Every Ticket run carries out a **Process**: the **Built-in process** by default, or a **Custom process** selected by the Process that starts it. That Process owns its sequence of Steps. Dispatch chooses Spec or Ticket and makes any Claim before work starts. A child Ticket run inherits its Command's limits. Its **Harness**, **Model** and **Effort** come from command flags first, then the Ticket's trusted **Issue route** at the time it starts, then the Spec's route, then the **User config**. If the Ticket's route cannot run, the Ticket uses the Spec run's route. The Command log names the reason and the Ticket PR's **Built with** line shows the route that ran Implement.
_Avoid_: Run, Merge run (former names), auto-merge (GitHub's own feature)

**Flaky-test Ticket**:
A **Ticket** for a recorded Base branch CI failure whose same commit passed on re-run. Its **Ticket run** treats the recorded failure as evidence and removes dependence on timing or scheduling, or the race exposed by the test, without requiring reproduction on demand. A **Pickup run** reports a failed attempt only once and avoids another report while an open Flaky-test Ticket already names the same test.

**Spec run**:
One invocation of the factory on a **Spec**'s **Issue URL**: it works through the Spec's **Tickets** in dependency order, starting a **Ticket run** for each Ticket once the Tickets blocking it are done, several at once when the graph allows. Its **Built-in process** owns the sequence: land the Tickets, the **Spec review**, an optional **Security review**, **Delivery** and an optional **Self-merge**. Dispatch chooses Spec or Ticket and makes the **Claim** before the first Step; the Command's Child asks and Limits are inherited.
_Avoid_: batch run, spec implementation

**Review run**:
One invocation of the factory on an open pull request by a **Trusted account**, reviewing its change on the Standards and Spec axes against its own base in a **Worktree** on its head branch. With `--recommend-only`, it posts its findings without changing the branch, ends with a **Run notification** and waits in the **Inbox** under Ready for review until the pull request is merged or closed.
After **Delivery**, it can **Self-merge** when its command says `merge` or its **User config** sets `[review] merge = true`, default false; `no-merge` overrides that setting. `merge.always` does not apply. A **Sign-off hold** ends Delivery successfully with the pull request ready for review. A hold or policy refusal at Self-merge also leaves the pull request ready for review. An author Pass logs that refusal and exits successfully, and a targeted merge request that reaches it fails.
Started with `--author`, it is a **Pass** taking that author's lowest-numbered eligible waiting pull request, skipping release bump pull requests, reviewed or pushed heads, `in-progress` pull requests, those with a linked closing issue held by a **Claim** or a reservation (using local closing references in the body when GitHub links none), those targeting an **Issue branch** whose Spec issue has either hold, and those based on another open pull request whose current head is unreviewed; every Review run reserves its pull request with `in-progress` until it ends. A title or body edit to any linked closing issue (including one linked earlier in the run and since unlinked) by an account that is not a **Trusted account**, made since a few minutes before the Review run started, stops it before writing `.thirdshift-review-input.md`, before and after each **Step**, session, **Repair** and **Resume**, before **Delivery** pushes fixes or posts its comment, and through any **Self-merge**, without converting the pull request to a draft. It also stops before using a linked closing issue, including when started as a Pass, unless that issue's author is a Trusted account and no account that is not one has edited its title or body.
_Avoid_: PR review (GitHub's feature), code review run

**Fix run**:
An unscoped Fix **Pass** checks **Base branch** CI before selecting a pull request: it can re-run the first failed push attempt or author a repair pull request, taking every red check as its own through **Delivery** to ready for review or **Self-merge**, with the usual **Run notification** policy.
When an adopted head lacks recorded agent authorship or review, a Fix Pass, or a targeted Fix run whose Self-merge was asked only by **User config**, repairs the pull request and ends successfully ready for review, with a logged Self-merge hold. An explicit targeted request for Self-merge instead fails with that hold and leaves the repaired pull request ready for review.
One **Command** on an open pull request by a **Trusted account**, ready or draft, that takes its head branch through **Delivery** and the **Repair loop** against its **Base branch**, without repeating implementation or the initial code review. Started with no pull request, it is a **Pass** taking an eligible open, non-draft, same-repository pull request targeting its selected Base branch, optionally scoped to a Trusted account with `--author`. Pull requests with a **Merge conflict** or **CI red** come first, lowest number first. A positive `behind <n>` word or the repository’s `fix.behind` threshold in **User config** also admits pull requests at least that many commits behind, furthest behind first. The word overrides the setting for one Pass, `behind 0` disables this extra eligibility, and there is no built-in threshold. The Pass skips release bump pull requests, `in-progress` pull requests and head branches checked out locally. It reserves the pull request until it ends, and leaves it ready for review or completes a **Self-merge** when asked; a failure preserves its work and offers **Recovery** on that pull request. A title or body edit to a linked closing issue by an account that is not a **Trusted account**, made since a few minutes before the Fix run started, fails the run before continuing with Repair, Resume, pushing or merging. It also stops before using a linked closing issue, including when started as a Pass, unless that issue's author is a Trusted account and no account that is not one has edited its title or body.

A Fix Pass skips a pull request held only by a **Sign-off hold**, even when it meets the behind threshold, and continues to the next candidate. A **Merge conflict** or other settled **CI red** keeps it eligible. The held check stays out of the Repair's failure list. An explicit Fix run on a pull request held only by a Sign-off hold succeeds ready for review and names the check and label it is waiting on.

A Fix Pass also skips a pull request whose linked closing issue carries a **Claim**, checking before and after reserving the PR and naming the claimed issue in its skip. Once the Claim ends, a later Pass may take it. Explicit PR targets keep their existing behavior. An untrusted author of a linked closing issue, or any title or body edit by an account that is not a Trusted account, is not one of those skips: once the Pass has selected the pull request, the Fix run stops before using the issue and does not take the next candidate.

**Architect run**:
One invocation of the factory with no **Issue URL**: an **Architecture review** of the **Base branch**, then, unless asked to stop there, a **Spec run** or a **Ticket run** on the **Architect plan** it published. Its **Built-in process** owns the sequence of **Steps**, after the Pass has decided to go ahead. One pass per invocation. It reserves its plan across machines before marking it ready, as a **Pickup run** reserves its Ready issue, and holds the reservation through the dispatched run's ending. It is skipped, doing nothing, when the repository is at its **Command limit** on the machine or another Architect run is running there, when an earlier Architect plan is still open, when an **Architect idea** is waiting for triage, or when the repository has a **Ready issue** or an issue that meets every Ready issue condition except settling, including a **Spec** having a **Startable Ticket** or an all-closed Spec with a resumable **Spec branch**, so that work a human shaped goes first. The Ready and settling checks pass over authors this Pass excludes. Skipped is not a failure, and sends no **Run notification**, so that it can be started every few minutes and so follow the last one as soon as its plan is merged.
_Avoid_: Weeding (former name), improve run, architecture run

**Pickup run**:
One invocation of the factory with no **Issue URL**: it takes the lowest-numbered **Ready issue** in the repository by default, the highest-numbered with `pickup.order` set to `highest-first` in the **User config** or `highest-first` on its command, and starts a **Spec run** or a **Ticket run** on it, as the command on that issue's URL would. It carries out no Process of its own: it selects the issue and dispatches its Built-in process. One issue per invocation, and thirdshift never schedules itself: the operating system's scheduler starts each one. Before dispatch, it reserves the issue across machines and rechecks that it is Ready with no intervening **Claim** since selection. The reservation lasts through the dispatched run's ending, then its owner releases it. After a crash, the owning host can release it on proof of process death. The **Day shift** can confirm the owner has stopped and release it by hand. It is skipped, doing nothing, when the repository is at its **Command limit** on the machine, when there is no Ready issue, when the repository is at its **Failure limit**, or when no Ready issue it can reserve is left: an issue another Pickup run reserved, or whose selection went stale, is passed over for the next Ready issue in its order. Skipped is not a failure, and sends no **Run notification**.
_Avoid_: watch, daemon, queue run, poll

**Security run**:
One invocation of the factory with no **Issue URL**: a **Security audit** of the **Base branch**, then, for each **Security finding**, a session that tries to reproduce it with a proof-of-concept test in a throwaway worktree, and scores the severity of each one it reproduces. When a flag or the **User config** allows it, each reproduced finding is fixed by a **Ticket run**, or by a **Spec run** when one session isn't enough, on issues that say only what the fix changes. Its **Built-in process** owns the sequence of **Steps**, after the Pass has decided to go ahead. Every other finding waits for the **Day shift**, and one nothing reproduces is never fixed unattended. When closing is allowed too, a fix that merged closes the finding it fixed once its proof-of-concept test passes against the merged **Base branch**; anything else leaves the record for the Day shift. Like an **Architect run** with its plan, it reserves each fix across machines before marking it ready. It is skipped, like an Architect run, when the repository is at its **Command limit** on the machine or another Security run is running there, when the repository has a **Ready issue** whose author this Pass accepts, when a fix it dispatched failed and is still open, or when the Base branch hasn't changed since the last Security audit that finished and no unreproduced finding is due a second attempt. Past those, it fails at once, before any session, when the repository has Issues turned off. A finding still waiting for the Day shift holds off no audit, and an audit that finds it again keeps the outcome of its completed reproduction instead of reproducing it again by default. With `close_unreproduced = true` under `[security]`, it closes an untriaged finding after two separate runs finish its reproduction as not reproduced, recording both reasons and Session trace paths privately. A failed fix is left for the Day shift; no later Security run or **Pickup run** retries it.
_Avoid_: Fencing (former name), Secure run (it reads as a run that is secure), audit run, security pass

**Triage run**:
One **Command** that investigates a **Report** or an existing open issue by a **Trusted account**, read-only against the selected **Base branch** and without waiting for a person, including any images attached by Trusted accounts; it files shaped issues for a Report or updates the existing issue in place with its category, triage role and brief, questionnaire or `wontfix` closure, or only recommends when asked. Existing-issue triage reserves the issue across machines and holds a **Claim** through publication and cleanup; recommended readiness without permission becomes `ready-for-human` on that issue, while a Report's new issues remain `needs-triage`. Its investigation and issue links reach the **Day shift** through standard output and its **Run notification**; with neither a Report nor an **Issue URL** supplied, it is a **Pass** selecting one eligible open `needs-triage` issue, in the configured Pickup order, after the **Command limit**, **Sweep** and **Failure limit** gates. It passes over contradictory triage states, Claims, failures, parent Specs with Tickets and untrusted issues, reserving and rechecking before investigation. A skipped Pass sends no Run notification.
_Avoid_: intake

**Release run**:
One **Command** that cuts, publishes and merges a new release of thirdshift. Started with no version, it is a **Pass** that resumes a recoverable unfinished release or cuts a new one from green shipped changes since the last release, skipping when nothing is eligible or an unfinished release waits on the **Day shift**; started with a version, it cuts or resumes that version directly.
_Avoid_: release job, cut, publish run

**Pass**:
An **Architect run**, a **Pickup run**, a **Security run**, a **Review run** started with `--author`, a **Fix run** started with no pull request, a **Triage run** started with neither a **Report** nor an **Issue URL**, a **Release run** started with no version, or a **Custom process** started with no issue and neither an Issue-branch nor a Spec-branch worktree: a **Command** started with no **Issue URL**, which decides before any work whether it is skipped. Such a Custom process is skipped when the repository is at its **Command limit** on the machine, and it does not take an Architect run's Ready-issue or Architect-idea gates; a file declaring either branch worktree needs an issue, and a Custom process started with an issue is not a Pass.
Every Pass is skipped while an **Experiment** is live on its machine for the same OS account, including one still waiting for live Runs to end. A Command started on an Issue URL still runs, with a warning that it competes with the Experiment's Trials.
_Avoid_: tick, cycle

**Process**:
A named sequence of **Steps** that a **Command** carries out: a **Built-in process**, which ships with thirdshift, or a **Custom process**.
_Avoid_: workflow, pipeline, recipe, run type

**Built-in process**:
A **Process** that ships inside thirdshift, such as those a **Ticket run**, **Spec run**, **Architect run** or **Security run** carries out. A **Command** that carries one out keeps its run type's name, such as Ticket run, Spec run, Architect run or Security run, and anyone can read its file and copy it as the start of a **Custom process**. Which Built-in process runs, whether it holds a **Claim**, and whether a **Pass** is skipped are decided before its first Step.

**Custom process**:
A **Process** a person defines on their own machine and starts by name; it can't take a **Built-in process**'s name, a file can only tighten limits, and its `self-merge` catalogue Step directly after `delivery` is the **Self-merge**, only when the command or **User config** asks. Started with no issue or pull request and neither an Issue-branch nor a Spec-branch worktree, it is a **Pass**; either branch worktree needs an issue, an Issue-branch worktree needs one without **Tickets**, and a Spec-branch worktree needs a **Spec**, with a **Claim** made before either worktree; started with an issue or pull request, it is not a Pass.
_Avoid_: workflow, pipeline

**Step**:
One entry in a **Process**: a skill session, a command, or a catalogue Step whose rules stay in thirdshift, such as the implement session, the **Security review** or **Delivery**. Every catalogue Step is open to a **Custom process** as well as a **Built-in process**.
_Avoid_: task, stage

**Step result**:
The retained output of a **Step**, which can be a session's final message, a command's stdout followed by stderr, or the result reported by a catalogue Step. Later Steps receive the files of earlier Steps whose results the **Process** accepted.

### Architecture

**Architecture review**:
The agent session that opens an **Architect run**: it scans the **Base branch** for deepening opportunities, skips any already covered by an open issue, and publishes the top recommendation as the **Architect plan**, but only when that recommendation is Strong. Otherwise it files the top recommendation as an **Architect idea** for the **Day shift**, or names the open issue that already covers it, and nothing is implemented. It changes nothing in the repository.
_Avoid_: planning session

**Architect plan**:
The **Spec**, or the standalone **Ticket** when one session is enough, that an **Architecture review** published: one or the other, never a third kind of issue. thirdshift labels it `architect-plan` once the review has ended cleanly, and it stays open until its work is merged or someone closes it. A failed **Ticket run** or **Spec run** on it leaves it open for the **Day shift** to take over; no later **Architect run** retries it, and a **Pickup run** takes it again only if the Day shift hands it back as a **Ready issue**.
_Avoid_: plan, plan doc

**Architect idea**:
The issue an **Architecture review** ends on when its top recommendation is not Strong: the one it filed, or the open issue that already covered it. When that issue is in the repository at origin, including one created before the **Architect run**, thirdshift labels it `architect-idea` and `needs-triage`, the second put back on an issue that already covered the idea and had been triaged, since the factory again takes it for the best next move. An issue outside that repository is refused before it is viewed or its labels change. While any Architect idea is open and waiting for triage — labelled `needs-triage` and none of `ready-for-agent`, `ready-for-human`, `needs-info`, `wontfix`, `in-progress` or `agent-failed`, the labels that keep a **Triage run** started as a **Pass** from taking it — every **Architect run** on the repository is skipped: the factory has run out of Strong ideas, and waits for the **Day shift** to triage one, whatever the decision. An idea labelled `needs-triage` and one of those is not waiting, so it pauses no run, and its conflicting labels are noted for the Day shift to resolve by taking one off.
_Avoid_: weak plan, suggestion

### Spec coordination

**Spec branch**:
The **Issue branch** of the **Spec** in a **Spec run**, branched off the **Base branch**. Each **Ticket run** is asked to **Self-merge** into it, so the Spec's work gathers there before it reaches the Base branch.
_Avoid_: integration branch, feature branch

**Spec PR**:
The pull request from the **Spec branch** into the **Base branch** that closes the **Spec**. It is left ready for review once every **Ticket** is done, or merged by a **Self-merge** when the **Spec run** was asked to merge; a draft listing what is missing otherwise. It opens as a draft once the first Ticket lands, with the **Tickets checklist** in its body. Ticket accounting captures the resumed or created PR by number in the Spec's repository. Every draft or checklist operation reobserves that number and checks its open state, Spec branch, Base branch and repository ownership; an invalid or missing PR is never replaced during accounting. When the Spec PR is closed, merged or retargeted while the **Spec run** is running, the Spec run starts no further **Ticket**, a running Ticket started after the Spec PR opened, or its **Base fix**, makes no **Self-merge**, and the Spec run ends as a **Failed spec run** whose **Recovery** offers no command. A landing must pass those checks before the Spec review can start. Delivery explicitly ends this accounting capture before the Spec review and captures its own PR afterward.

**Tickets checklist**:
The part of the **Spec PR**'s body, between fixed markers, that thirdshift writes: one line per **Ticket**, ticked once it is done, with its pull request, or saying whether it is not started, running, failed, interrupted, blocked, in a cycle or unready. It is rewritten as each Ticket starts and ends, and put back after the **Spec review** rewrites the body.

**Spec review**:
The agent session a **Spec run** starts once every **Ticket** is done: it reviews the whole **Spec branch** against the **Base branch** and the **Spec**, fixes what it agrees with, and writes the **Spec PR**'s description, listing the rest as **Unaddressed findings**.

**Failed spec run**:
A **Spec run** that ends, including by interruption, with any of its **Tickets** not done, or with its **Spec PR** not ready, mergeable and green (or, when asked to merge, not merged). It still takes every Ticket it can reach, and a failed Ticket stops only the Tickets it blocks. After Command interruption it starts no new Ticket or Spec review, drains its active Tickets, and finishes publishing their final Tickets checklist and outcome lines.

### Reviews and findings

**Standards finding**:
A finding from the Standards axis of a code review: the change breaks a documented coding standard or shows a baseline code smell.

**Spec finding**:
A finding from the Spec axis of a code review: the change is missing, gets wrong, or goes beyond what the issue asked for.

**Security finding**:
A vulnerability a **Security review** or a **Security audit** found. One the **Ticket run**'s own change introduced, left unaddressed, holds a **Self-merge** into the **Base branch**. One already on the Base branch is never written up in public before it is fixed: it is recorded privately for the **Day shift**, as a draft security advisory on a public repository or a labelled issue on a private one. Once recorded, it waits for the Day shift, unless it is reproduced and fixing is allowed, until the Day shift triages it: by closing its draft advisory, publishing it or giving it a severity, or by taking `needs-triage` off its issue. That decision also settles whether it was real. A finding whose fix merged is closed by the **Security run** itself when closing is allowed and its proof-of-concept test passes against the merged **Base branch**. Two completed attempts on separate **Security runs** can also close an untriaged record when the **User config** allows it and both report not reproduced. Its wait holds off neither later **Security audits** nor the fix of another finding.
_Avoid_: vulnerability report, security issue

**Unaddressed finding**:
A **Standards finding** or **Spec finding** the agent chose not to fix, listed in the pull request body with what refutes it: a line of code, a plan decision, an ADR or a run that exercises the finding. When a Spec or the Day shift must decide, the entry instead links the `needs-triage` issue filed for that decision, or the open issue already covering it. A **Security finding** the change itself introduced, which the **Security review** left unfixed, is listed there too, and holds a **Self-merge** into the **Base branch**.

**Security audit**:
The agent session that opens a **Security run**: it audits the **Base branch** for vulnerabilities, and records each **Security finding** privately for the **Day shift**. It changes nothing in the repository, and writes nothing public about a vulnerability.
_Avoid_: security scan, security review (a **Security review** reviews one Ticket run's change)

**Security review**:
When a flag or the **User config** asks for one, the agent session a **Ticket run** starts after its opening session, or a **Spec run** starts on its **Spec PR** after the **Spec review**: it reviews the branch's change against the **Base branch** for vulnerabilities, and fixes each **Security finding** it can show with a failing test. Each **Ticket run** and **Base fix** gets one when its Command asked for one. It runs on the User config's `security.harness` when that is set, whatever **Harness** the Command chose, and on the Command's Harness otherwise. When that Harness can't start, it falls back to the User config's default Harness, or Claude Code when none is set. A Security review that a model refused, or that ended early, holds a **Self-merge** as an unaddressed Security finding does.
_Avoid_: security axis, security audit (a **Security audit** covers the whole Base branch)

### Delivery and recovery

**Delivery**:
The [workflow](docs/guide.md#delivery-and-pull-request-identity) that publishes work as a ready-for-review or merged pull request, including the **Repair loop** and **Self-merge** when asked. A **Ticket run**'s **Built-in process** owns its opening session, **Security review** and Delivery sequence; Delivery owns publication, recovery and the merge rules. A **Spec run**'s Spec PR Delivery opens with the **Spec review** and optional Security review before publication.

**Visual evidence**:
The screenshots and walkthrough recordings in a pull request's Evidence section showing a UI change before and after, or a walkthrough of driving its interactive flow, attached to the pull request so they inherit its repository's access control rather than committed to a branch. Required alongside execution output whenever a change alters rendered UI and a headless browser can run; otherwise the pull request states why it could not be captured.
_Avoid_: computer use, video artifact, test skill, app harness

**Self-merge**:
The step at the end of a **Ticket run** asked to merge in which thirdshift itself merges Delivery's captured pull request by number in its repository, with a merge commit at the exact head whose CI it watched. A **Custom process** reaches that same step through a `self-merge` catalogue Step directly after `delivery`, and only when its command or the **User config** asks. A fresh observation validates its expected **Issue branch** and **Base branch**, open state, readiness and mergeability immediately before the request. GitHub guards the requested head, but offers no atomic expected-base guard against a retarget between that observation and the server merge. No human reviews it first. A failed or interrupted request counts as merged only when a completion observation of the same number confirms the requested head and expected branches. Completion then continues even after Command interruption. It ends with the **Issue branch** deleted, the issue closed by thirdshift, unless it is already closed, and the issue's **Claim** removed. A protected path in a Custom process holds it and leaves the pull request ready for review, as an unaddressed **Security finding** does.

Before a Self-merge into the Base branch, a configured **Self-merge check** can leave the pull request ready for review.

**Repair loop**:
The rounds a **Delivery** goes through until the pull request's head is mergeable with the **Base branch** and its CI is green or absent. Each round merges the Base branch in (and, in a **Ticket run** asked to merge, any **Foreign commits**), pushes, watches CI, and starts a **Repair** for a conflict or for the branch's own red checks. When the Base branch moved while green or absent CI ran, a Ticket run asked to merge goes round again to merge it in. A Delivery that leaves the pull request ready for review stops on that head if GitHub reports the pull request mergeable, and the move is not counted; otherwise it goes round again. Repairs and upstream moves have fixed budgets. A **Custom process** may set a lower Repair cap. It cannot set a higher one.

A **Sign-off hold** can end the loop ready for review once the pull request is mergeable. A **Self-merge check** can hold a requested **Self-merge** after the loop has settled CI.

**Repair**:
A follow-up agent session a **Ticket run** starts after the pull request exists, or a **Spec run** starts on its **Spec PR** after the **Spec review**: to resolve a merge conflict with the **Base branch** or the **Issue branch** on `origin`, to fix failing CI checks, or, in a **Ticket run** asked to merge, to review and fix **Foreign commits**.

**Foreign commit**:
A commit that appears on the **Issue branch** during a **Ticket run** and was made neither by one of that Ticket run's sessions nor by thirdshift itself. Commits already on the branch when a **Continuation** starts are not Foreign commits. A **Ticket run** asked to merge merges one only after a **Repair** has reviewed its resulting tree, unless that tree is identical to the Ticket run's own head before reconciliation and is already covered by its existing review. A tree-identical batch still counts as an upstream move, but uses no Review Repair.

**Policy refusal**:
A **Self-merge** blocked by a required review, or a merge it tried that failed where the round of the Repair loop that followed found nothing to fix: the **Base branch** unchanged, no conflict, CI green or absent, the pull request mergeable. The cause is a repository setting or rule, such as merge commits disallowed or a review required. thirdshift never reads GitHub's error text to decide it. A blocking review ends the Ticket run as **review required** without a merge attempt or another Repair round. The **Ticket run** asked to merge is a **Failed ticket run** that leaves the pull request ready for review.

**Declined CI fix**:
An unchanged head whose own checks remain red after a CI-fix **Repair** and the **Check re-run** process. The head of the **Issue branch** is still the commit whose CI failed after the Repair ends and the **Base branch** is merged in again. An edit to the pull request body can start fresh CI on that commit. **CI watch** follows the latest workflow run for each failing workflow and uses the head's one Check re-run allowance when needed. If CI stays red on the branch's own checks, the **Ticket run** is a **Failed ticket run** with the cause `CI red on <short sha> and the Repair found nothing to fix on the branch`. Own checks found red on that head in any later round, including after a refused **Self-merge**, fail with the same cause without another CI-fix Repair or Check re-run. Inherited-only failures keep their usual handling, and a different head may receive its own CI-fix Repair and Check re-run.

A head whose only red check is a **Sign-off hold** ends ready for review, including when the hold label appeared during the Repair.

**CI watch**:
Observing CI on a full **Issue branch** head against its selected **Base branch** commit, including eligible **Abandoned job** re-runs and **Check re-runs**, with allowances remembered across one **Delivery**. CI watch reports CI outcomes or a **Declined CI fix** and starts neither **Repairs** nor **Base fixes**.

**CI red**:
Settled CI with a failing check. **CI watch** identifies which failures belong to the branch and which are **Inherited failures**. A **Sign-off hold** alongside other failures still leaves CI red, and its check is left out of the CI-fix **Repair** and **Check re-run**.

**Sign-off hold**:
A named check and hold label for a repository in the **User config**. When **CI watch** sees that check red, the open, mergeable pull request carries the label on the watched head, and every other check has settled green, a **Ticket run**, **Spec run**, **Fix run** or **Review run** ends ready for review. The run releases its **Claim** or pull request reservation, and a requested **Self-merge** waits for the **Day shift**. The check and label appear in the **Inbox**, **Run notification** and **Command log**. Each machine that runs on the repository needs its own entry.

CI watch handles the Sign-off hold independently of the **Self-merge check**.

**Self-merge check**:
A command a repository or host provides, which thirdshift runs immediately before a **Self-merge**. A repository script runs as committed on the **Base branch**. A nonzero exit ends the Run ready for review with the command's first output line as the reason. The **Sign-off hold** handles its named red check earlier in Delivery.

**Check re-run**:
The [one re-run](docs/guide.md#check-re-run-allowance) of a branch's own failed checks allowed per head commit within a **Delivery**, after a CI-fix **Repair** leaves that head unchanged and before a **Declined CI fix**. It gives a transient CI failure one chance to pass without another Repair. If a newer run of the same workflow already exists on that head, CI watch uses its result once it settles. If that run was cancelled and is eligible for a Check re-run, the request targets that run. The re-run of **Abandoned jobs** is separate and comes before any Repair.
_Avoid_: retry, re-trigger, CI re-run

**Abandoned job**:
A GitHub Actions job among the branch's own failed checks that GitHub ended as a failure while none of its steps failed and at least one had not completed, as when its runner is lost: its code never ran to completion. It is told from the job's and its steps' fields alone, never annotation or log text. When every one of the branch's own failed checks on a head is one, thirdshift re-runs them with no **Repair**, once per full head commit across one **Delivery**, and watches CI on that head again; red again, or a re-run refused or never seen, the head gets a CI-fix Repair as for any red CI. It comes before, and is separate from, that head's **Check re-run**, which a head may also get after the Repair, and like it counts against no budget. Mixed with ordinary failures of the branch's own, it is handed to the CI-fix Repair with them.
_Avoid_: lost runner, infrastructure failure

**Inherited failure**:
A failed check on the head of the **Issue branch** that also failed, under the same check name, on the **Base branch** commit that head last merged in. It is not the branch's to fix: no **Repair** is started for it, and a **Ticket run** whose only red checks are Inherited failures is a **Failed ticket run** with the cause `CI red on <check>, which also fails on <base> at <short sha>; fix <base> first`. A check with no finished result on that Base branch commit is not one. When asked to, by a flag or the **User config**, the Ticket run starts a **Base fix** before failing. A Ticket run that fails on one with no Base fix taken links each check where it fails on the Base branch, after its cause, and, if neither a flag nor the User config decided against a Base fix, offers one: the command that starts the Ticket run again with one allowed, and the User config setting that allows one for every Ticket run.
_Avoid_: base-red check, flaky check, shared failure

**Base fix**:
A **Ticket run** asked to merge into a **Ticket run**'s **Base branch** that thirdshift starts when that Ticket run meets an **Inherited failure**, on an issue thirdshift writes naming the failing checks, if it was asked to by a flag or the **User config**. Before it writes that issue, it confirms the Ticket run's pull request is still open; a closed or merged pull request, or one that cannot be read, starts no Base fix. The Ticket run waits for it, then merges the new Base branch in and watches CI again; one Base fix per Ticket run, and a Ticket run that finds an open Base fix issue for the same failure waits on that one instead. A Base fix sees no Inherited failures, starts no Base fix of its own, and sends no **Run notification**: the Ticket run that started it reports it, and is a **Failed ticket run** naming its issue if the Base fix fails.
_Avoid_: hotfix, base repair (a **Repair** works on the Issue branch)

**Failed ticket run**:
A **Ticket run** that fails to deliver its pull request, including by interruption. A successful Delivery leaves the pull request open, ready for review and mergeable, with passing CI, no checks or a **Sign-off hold**, or confirms the completed **Self-merge**. A requested Self-merge can fail while leaving the pull request ready for review. Even after Command interruption, any unfinished merge is aborted and its work is still pushed so nothing is lost (or, if the push fails, its worktree and local **Issue branch** are kept), and its open pull request, if any, is converted back to a draft through the same finishing path, unless the pull request is ready, mergeable and green and only the Self-merge could not happen. It ends with its **Recovery**.
_Avoid_: Failed run (former name)

**Recovery**:
The lines a **Failed ticket run** ends with, saying where it stopped, what work was preserved and where, and the command that continues or retries it, except after a **Spec PR** changed under its **Spec run**, when no command would be safe; built only from factory-owned facts, never agent output. When the Failed run leaves its issue `agent-failed`, thirdshift also posts it there as a comment marked as generated, except for a failed Security fix, whose Recovery stays in its private advisory: the cause, where it stopped, what was preserved, the machine, and how to retry by putting `ready-for-agent` back, without local paths or the continue command. A **Spec run** that ends only waiting posts a comment on its **Spec** instead, naming each undone **Ticket** and what it waits on.

**Continuation**:
A **Ticket run** that picks up an existing **Issue branch**, one with no pull request or an open one, instead of starting fresh. When a pull request is open, its base is the **Base branch**.

### Configuration

**User config**:
The per-machine settings file in the user's home folder that sets thirdshift's defaults for every **Ticket run** started on that machine, such as the **Run notification** address, whether a merged **Command** still emails its Run notification, whether every Ticket run is asked to **Self-merge**, whether a Ticket run may start a **Base fix**, whether a Ticket run first brings the **Launch directory**'s checkout of the **Base branch** up to date with `origin`, and the **Harness**, with a **Model** and **Effort** for each Harness. With no User config, or one that says nothing about a setting, a Ticket run does only what its command asks for.

**Credentials**:
The per-machine secrets file next to the **User config**, readable only by its owner, that holds the Resend API key for **Run notifications** and **Console** sign-in emails, and a Claude setup token, OpenCode provider keys and **Custom runner** provider keys reserved for **Trials**: for OpenCode, one key per provider, with a single key for any provider without its own. The Resend key in the environment wins over the saved key; the User config holds no secret.
_Avoid_: secrets file, key file

**Setup**:
Writing the **User config** by answering a few questions, one per setting that matters most, with every other setting written out at its default so the file shows everything that can be changed. It also offers to save a Claude setup token in the **Credentials**, with **Run notifications** on a Resend API key, and, from a terminal, to install or update missing host tools needed for **Visual evidence**. Offered by the first **Ticket run** on a machine with no User config, and run again at any time to change the answers.
_Avoid_: init, onboarding, configure

### Logs and records

**Session trace**:
The events and timed work of one agent session, one per session, a **Resume** and each **Repair** included. Each belongs to its owning **Command**'s **Trace**. Kept with its repository's other logs, named for the session's kind and stamped with the local time its command started, so all of a command's Session traces sort together. The start stamp is a display and grouping fact; distinct Commands have distinct storage ownership even when their stamps agree. Model evidence is kept beside each Session trace and belongs to the exact owning **Command**, including across child Ticket runs. It survives an interrupted stream and is replaced by completed retained evidence only when a report is available, even when that report has no observed Models; an absent report leaves the stream evidence intact. Requested **Model** and **Effort** choices are recorded separately from observed Models. A session that ran the code review has its reviewers' reports kept beside its Session trace.
_Avoid_: Session log, transcript, session file

**Session usage**:
The token counts and cost reported in one **Session trace**, grouped by observed **Model**. Partial authoritative totals refine only reported fields, without inventing missing measurements.
_Avoid_: usage, Plan usage

**Trace**:
A **Command**'s whole tree of work, its child **Ticket runs** and all of their **Session traces** included. Their shared identity keeps the tree together across sessions.

**Command log**:
Everything one **Ticket run**, **Spec run**, **Architect run**, **Pickup run**, **Security run** or **Custom process** printed, kept in a file of its own with its repository's other logs, stamped like its **Session traces**. The start stamp is for display and grouping; Commands with the same start time still have distinct storage ownership for their Command logs, Session traces and **Command records**. An Architect run's, Pickup run's, Security run's or Custom process's covers the Spec runs or Ticket runs it dispatched, and a Spec run's covers its **Ticket runs**, as a Ticket run's covers its **Base fix**: none of those keeps one of its own. It is kept once the command starts work, or earlier when a **Quota wait** needs a visible, stoppable Command record. Without such a wait, a Pickup run, Architect run or Security run skipped before doing any work keeps none, and neither does a Ticket run that fails before it starts work, such as on **Origin match**.
_Avoid_: cron log, output log, run log (a **Ticket run** is one kind of command)

**Log inventory**:
The retained Command logs and Session traces available to list on a machine, each naming an exact file under the User config's log folder. A Command's referenced Session traces may include files outside that inventory.

**Activity log**:
One running record per repository of what the factory did there: a line when a **Ticket run**, **Spec run**, **Architect run**, **Pickup run**, **Security run**, **Triage run**, **Release run** or **Custom process** starts work, naming its **Command log**, a line when it is given a **Stop** or a **Dismissal**, or a Dismissal is taken back, naming who asked and whether from the CLI, the **Console** or a **Steward tick**, a line when a Steward tick changes an issue's labels, naming the steward, and a line when it ends, with its outcome. A Custom process's lines name it as Process `<name>`. A skipped Architect run, Pickup run, Security run, Triage Pass or Release Pass writes a line only when its reason differs from the last one recorded for its kind, so a repository that sits idle shows one line, not one per pass. A skipped Custom process started with no issue writes `Process <name> skipped: <reason>` when that is not already the last Process line. During a **Quota wait**, each named Custom process compares its own last reason instead, so alternating processes do not repeat an unchanged quota skip. An **Architect run** that sees a conflicted **Architect idea**, labelled `needs-triage` and a triage outcome, writes it once per change per idea, whether or not the run is then skipped. A warning about the **User config**, such as a setting it ignores, is written once per change. It is what thirdshift writes about a scheduled pass, in place of output to the scheduler.
_Avoid_: cron log, pass log, history

**Command record**:
What a **Command** keeps on its machine about where it is: its repository, its process, its issue if it has one, each child **Ticket run** with the stages it has been through and when each began, and, once it ends, its outcome. Kept beside its **Command log** after the Command ends, so the **Console** and the CLI can show live and past Commands alike. A Command that belongs to the machine has a record with no repository, kept with its Command log and **Session traces** in the machine's own place rather than a repository's; every view shows it without naming a repository, and a filter by repository leaves it out. A record whose process is gone, with no outcome, belongs to a Command that died at its last stage.
_Avoid_: live record, state file, status file

**Run notification**:
A message thirdshift sends when a **Ticket run**, a **Spec run**, an **Architect run**, a **Security run**, a **Triage run** or a **Custom process** ends, whatever its outcome (ready, merged, failed or interrupted; for an Architect run that dispatched nothing, plan published, idea filed, idea already filed or review failed), to the address given with the email flag or the default in the **User config**. Asked, by its own flag or by the User config, to email it only if the **Command** did not end merged, one that merged with nothing waiting for the **Day shift** is saved but not emailed. Its body tells everything its subject does and names the owning **Command**, so the body alone carries it. Each sends one only when asked to, by the flag or by the User config; a Spec run's notification lists each **Ticket**'s outcome, and a **Ticket run** inside that Spec run never sends one of its own. After an **Inherited failure** it carries, beside the cause, what the Ticket run says on stderr: where the checks fail on the **Base branch**, and the offer of a **Base fix** if nobody decided against one. An Architect run's notification tells how its **Architecture review** ended, naming the plan or idea issue, and how the Spec run or Ticket run it dispatched ended, which sends none of its own; a skipped one sends none. A **Pickup run** that took a **Ready issue** sends one naming the Pickup run as its Command and the Spec run or Ticket run it dispatched, which sends none of its own; a skipped one sends none. A **Security run**'s notification lists each **Security finding**'s severity, title and private link, never its write-up, since the message passes through a third party. When it dispatched a fix, it marks the finding the fix's pull request addresses, or that the fix only attempted, apart from those its audit only recorded, telling which of those wait for the Day shift, and tells how the audit ended, or that none ran, apart from how the fix ended. When a Ticket run leaves a reproduced finding unfixed and nobody decided against fixing, it offers both the command and the User config setting that allow fixing; a skipped one sends none. Its Session models section collects Model evidence kept beside each **Session trace**, belonging to the exact owning **Command** across child Ticket runs. Stream evidence survives interruption and is replaced by completed retained evidence only when a report is available; a present report with no observed Models is authoritative. Requested **Model** and **Effort** choices remain distinct from observed Models, with requested/default fallback wording when none were reported. Failing to collect evidence or send one never changes the outcome. A **Custom process** sends one when it ends succeeded, failed or interrupted; a skipped one sends none, and a Ticket run or Spec run it started sends none of its own. A **Steward tick** is emailed to the User config's address only when it asks a **Steward question** no earlier tick left open, proposes a new command, or reports a new action failure. Since the message passes through a third party, it carries no text the session wrote: only how many questions, proposals and action failures are new and how many were seen before, with a pointer to Needs you for the questions and to the **Command log** for each proposal and action failure. A quiet tick, or one that only repeats its questions, proposals and action failures, is saved but not emailed, and one that fails is emailed only when the User config asks it of every Command, naming a refusal of the session's output without why, which stays in the Command log. With no address, nothing is sent and the questions still wait in **Needs you**.
_Avoid_: completion email, alert

### Console

**Cron job**:
An entry in a machine account's operating-system crontab that mentions thirdshift. Its recorded schedule and command are shown even when its **Launch directory** or Command kind cannot be recognized, and a displayed entry need not offer a **Console** start choice. An entry that starts **Steward ticks** belongs to the machine, not a repository; when thirdshift can't read its schedule, it says so beside it, since **Needs you** can't then count the ticks it misses.

**Console**:
The web page a machine serves that shows the serving OS account's **Commands**, opening on its **Inbox**, with each one's child **Ticket runs**, their stages and their logs, and from which a live Command can be stopped and an Inbox row given a **Dismissal**. The **User config** can include readable **Other-account Commands** on that machine, and the Commands of every machine in its **Fleet**, which it can stop and dismiss as their own Consoles can. Each machine serves its own Console, behind a sign-in, and every view and action it offers is also a CLI command.
_Avoid_: dashboard, floor, UI, web UI

**Other-account Command**:
A **Command** owned by another OS account on the same machine, included by choice in the **Console** and `status` when the serving account can read its logs. Its account is shown with it, and it can be read but never given a **Stop** or **Dismissal** from that account.
_Avoid_: remote Command, shared Command

**Fleet**:
The machines one **Console** shows: its own, each machine its **User config** lists that has given it access, and any machine permitted to report to it. From the Console, the **Day shift** can see and do on each reachable machine whatever that machine's own Console offers, while a machine that only reports outward is read-only there and one listed without access is only a link to its Console.
_Avoid_: cluster, network, hosts

**Fleet check**:
What `thirdshift steward --check` and its **Console** API twin read for a fleet steward about one machine, changing nothing: the GitHub quota, the open `agent-failed` issues of the owners the **User config** names, each **Pass** kind still skipped at its repository's **Failure limit** on the machine, as its last skip there saw it, until a later Pass of that kind there counts below the limit, **Activity log** lines, live **Commands** and **Needs you**, with how old the kept GitHub answer behind Needs you is. It leaves out routine lines and those the User config says to ignore, and reports a part it can't read as unread, never as quiet. The CLI also reads each paired machine’s Activity log, running Commands, Needs you, load and disk through its **Console** API. Each machine's Activity window starts after the checkpoint from its last successful read in a completed tick and ends at the last closed second on its own clock. With no checkpoint, or one ahead of the last closed second, it reads the hour ending at that second. A link-only entry is reported as unread.
_Avoid_: fleet status, health check

**Steward tick**:
One **Command** that tends the machine's **Fleet** once and ends, started by `thirdshift steward`, as the operating system's scheduler starts a **Pass**. It belongs to the machine, not a repository, and takes no issue, opens no pull request and makes no **Claim**. thirdshift gathers the **Fleet check**, then starts one read-only session with the `thirdshift-steward` skill on the **Harness** the command names, else the **User config**'s routes. The session holds no GitHub credentials, no ssh and no writable path outside its workspace and scratch; where that isolation can't start, the tick refuses. It returns its note, the new **Open threads**, any change to the **Fleet memory**'s standing facts, the actions it wants and its **Steward questions** as data thirdshift checks before writing any file. Output it can't check fails the tick and leaves the memory and the last tick's time as they were. thirdshift itself carries out the actions on its allowed list on the owning machine, using the **Console** API and the pairing’s token scopes for peers: retrying a failed Command by its **Recovery** command, starting a failed Command's issue again on another **Harness**, a **Dismissal** of a resolved Needs you row, and putting `ready-for-agent` back or taking `agent-failed` off. Each one's target must be a row or failure in the tick's **Fleet check**; `ready-for-agent` goes back only where the last **Claim** took it off an issue that still passes the **Trusted account** rules; and one failure is retried only twice in seven days before it becomes a Steward question. Each action reads its state again first and is skipped if it no longer applies, and one that fails stops none of the others. A Command a tick starts outlives it. A tick never publishes text on its own: filing an issue, at `needs-triage`, or commenting on one is always held as a **Steward question** carrying its exact `gh` command, flagged where it would go outside the Fleet. Anything else, or anything those checks refuse, is a proposal for the **Day shift** too, with its exact command where one is safe to run, and no proposal's command carries anything from a private **Security finding**; an allowed action it can't read is not done and stops none of the others. A tick started while another runs on the machine is skipped, successfully.
_Avoid_: steward run, steward loop

**Fleet memory**:
What a **Steward tick** remembers between ticks, in the machine's fleet directory, `~/.thirdshift/fleet/`: `fleet.md`, the fleet's standing facts and the **Day shift**'s decisions that can't be looked up in the **User config** or the crontab; `open.md`, the **Open threads**; `notes/<date>.md`, one line per tick with what came of its actions, of which a tick reads the last seven days; `last-tick-ended`, one completion record with the tick's start, end, suspension time and local and paired Activity checkpoints; `last-tick`, the plain-text copy of the start for older readers; and `retries.json`, the steward's retries of each failure. A completed tick saves all Activity checkpoints together and keeps the previous checkpoint for any unread Activity log. A tick with configured Fleet entries imports paired checkpoints from the legacy `machine-activity.json` when the completion record has no paired map. thirdshift writes the memory from a scheduled tick's checked output, and it backs up `fleet.md` before changing it. The interactive `fleet-steward` skill can update `fleet.md`, `open.md` and the notes while holding the same tick lock. With no `fleet.md`, the first scheduled tick writes one from what it finds and asks the Day shift to confirm it.
_Avoid_: steward state, steward notes

**Open threads**:
The **Fleet memory**'s `open.md`, rewritten by every **Steward tick**: each piece of fleet work still open, what it waits on, what has been tried, and its **Steward question** if it has one, with any answer the **Day shift** wrote under it. The next tick reads that answer.
_Avoid_: todo list, backlog

**Steward question**:
Something only the **Day shift** can decide that a **Steward tick** returns, with an identity that stays the same while it is open, so a later tick that asks it again is known to be repeating it, and any command it proposes. While open, it waits in **Needs you**, and the tick that first asks it emails its **Run notification**; a tick that asks it again sends none. The Day shift answers it by writing the answer under it in the **Open threads**. It leaves Needs you once answered, once a later tick no longer asks it, or on a **Dismissal**, which holds while it is asked unchanged. An issue a tick would file or a comment it would post becomes one, carrying the exact `gh` command and never run by the tick, after the private-text check has run on its text. Its identity comes from the write: an issue's repository and title, or a comment's issue and body, so a later tick that holds the same write repeats it. A tick no longer asks it once an open issue has that title or the issue has that comment, as after the Day shift runs the command.
_Avoid_: prompt, ask

**Stop**:
Ending a live **Command** on request, from the CLI or the **Console**. It is an interruption, and the Command cleans up as after any other, but its issue is left for the **Day shift**: labelled `needs-triage`, with `ready-for-agent` not put back, unless the Stop asks for the issue to go back in line. Stop waits for the Command to end, then reports its outcome and any branch or pull request it left. The **Activity log** records who asked for it. A Stop of a **Spec run** stops its **Ticket runs** with it.
_Avoid_: kill, cancel, abort

**Console account**:
An email address allowed by the **User config** to sign in to a machine's **Console**, with its password, and with what it may do there: everything, unless the User config narrows it. A **Fleet** machine applies its own limits to a person acting from another Console. Created, and its password reset, by proving the address with a code sent to it, or from the CLI. Taking an address off the allowlist ends its sign-ins at once; the account is kept, so adding it back restores it.
_Avoid_: user, login

**Console log**:
One running record per machine of what happened to its **Console accounts**: sign-ins, failed sign-ins, codes sent, passwords set and sign-outs, each naming the account. It also records each action a **Steward tick** carried out or tried there, naming the steward and its tick. What people did to **Commands** goes in the **Activity log** instead, and what they only looked at is recorded nowhere.
_Avoid_: audit log, access log

**Inbox**:
The **Console**'s first page, and `thirdshift status`'s order: a machine's **Commands** grouped by what each asks of the **Day shift**. **Needs you** comes first. Ready for review holds Commands that ended ready, with a pull request waiting, until GitHub shows it merged or closed, or a later Command on the same issue or pull request starts on the machine, a **Fix run** included. Like Needs you, it keeps a row until it is dealt with, not until it is old: age clears only a row GitHub can't speak for. Landing holds live Ticket runs at CI watch or **Self-merge**. Working holds every other live Command. Done holds Commands that ended in the last day, and Resolved holds older ones with nothing waiting, until the period the **User config** sets has passed since they ended or were dealt with. Commands older still are only in the history. A **Dismissal** takes a waiting Command out of Needs you or Ready for review. A Command that leaves either section says why. Above the groups, it counts the machine's active runs: each Command with live work anywhere in it counts once, whatever its group, so a **Spec run**'s Tickets and the Spec run or Ticket run a **Pass** dispatched are part of that one. A Command with no live work counts none, even while its row waits in Needs you or Ready for review.
Reservations that blocked a **Pass** and need manual release also wait in the
Inbox, without adding to its count of active Commands.
Ready for review shows one row per validated pull request across the visible
**Commands**, including across the **Fleet**. A grouped pull request keeps its
contributing Commands available individually.
An ending at a **Sign-off hold** or a **Self-merge check** appears in Ready for review with the reason.
_Avoid_: dashboard, feed, queue

**Needs you**:
The **Inbox**'s first group: what won't come right unless the **Day shift** acts. Live problems come first, **Silent** Commands, then **Slow** Ticket runs that have run twice their **Usual range**, and then the ended ones: a Command that died, one that failed, a **Paused Command** no **Pickup run** will retake, a **Stop** that left its issue `needs-triage`, a **Security finding** waiting on a decision, and an open **Steward question**, which leaves once answered, no longer asked or dismissed. An ended one leaves once GitHub shows it settled: its issue closed or its pull request merged, or those of the Spec run or Ticket run it dispatched, or, for a Stop, `needs-triage` taken off, or, for findings, none still waiting. It also leaves when a later Command on the same issue or pull request starts on the machine, a **Fix run** included, even without a linked issue. Age clears only one GitHub can't speak for, such as a Command with no issue or pull request, once it is older than the period the **User config** sets. Any of them, live or ended, leaves on a **Dismissal**.
It also holds reservations that blocked a **Pass**, have been held over a day,
and lack a process identity this host can test. These leave when released,
replaced or dismissed.
And it holds a machine's steward once three **Steward ticks** its account's
crontab scheduled have passed in a row without one completing: a tick skipped
while another ran isn't missed, a failed one is, and time the machine was off
or suspended doesn't count. That row leaves when a tick completes or the entry
goes, and takes no **Dismissal**.
_Avoid_: alerts, attention, triage queue

**Silent**:
A live **Command** whose **Session trace** and **Command log** have both stopped growing for the silent time the **User config** sets, 10 minutes unless set, excluding **Suspended time**. CPU activity in a session's child processes counts as working. When both logs are quiet, the Command writes a working line at intervals if those processes used CPU. Stages that wait on something else, such as CI watch, write a line at intervals while they wait. A Ticket run past its **Usual range** that keeps logging is **Slow**. A session that stays this way for the **Silence limit** is ended.
_Avoid_: stalled, stuck, hung

**Silence limit**:
How long an agent session of any **Command** may stay quiet, an Experiment's **Trials** and their Graders aside, which keep their own timeout, counted as **Silent** counts it, before thirdshift ends it with its whole process tree: 120 minutes unless the **User config** sets another, and off at 0. thirdshift treats the ending as a **Harness error**: the session's commits are kept, its uncommitted changes discarded, and its **Step** starts again on the next route; with none left, or a pinned **Harness**, the Command fails with its **Recovery**. The **Command log** and the **Run notification** say how long the session was quiet and which of its processes were still alive. Stages that wait on something else, such as CI watch, are not sessions and are never ended.
_Avoid_: timeout, watchdog, hang limit

**Slow**:
A live **Ticket run** whose stage has gone past the top of that stage's **Usual range** while its logs keep growing. It is still working, so it shows on its row in Working or Landing; only once it reaches twice that top, and at least five minutes past it, does it enter **Needs you**.
_Avoid_: late, overdue, stalled

**Suspended time**:
Time during a **Command** when its host was not running at all, such as a laptop asleep or a VM paused while its own host slept. The Command measures it itself, and its **Command record** keeps it per stage. A stage's time still counts it, and shows it alongside. Unlike **Silent**, nothing ran, so nothing could log.
_Avoid_: asleep, paused, downtime, host sleep

**Usual range**:
How long a stage usually takes in a repository: the middle half of that stage's times over the repository's recent **Command records** on the machine, shown only once there are enough of them. A stage with **Suspended time** is left out, since its time no longer says how long the stage takes. It is what makes a Ticket run **Slow**.
_Avoid_: average, baseline, estimate

**Dismissal**:
A person's judgment, from the CLI or the **Console**, or a **Steward tick**'s, that a row in **Needs you** or a contributing **Command** in Ready for review asks nothing more of the **Day shift**. The Dismissal covers the selected target on its owning machine, including every Command it already represents. A grouped pull request still waits while another visible Command remains ready. Retained scratch from an ended Command is removed. A live Command keeps running, and its issue, its labels and its pull request stay as they are. A Dismissal holds until the row turns into a kind it wasn't when dismissed, such as a **Slow** Ticket run that then dies, or until someone takes it back. The **Activity log** records who made it, and who took it back.
_Avoid_: acknowledgement, archive, snooze, mute, hide

**Theme**:
How the **Console** looks, its colours, fonts, shapes, effects and motion, over a layout that every Theme shares. thirdshift comes with some, and a user can make their own. Choosing one changes how the page looks, never what it shows.
_Avoid_: skin, style, variant

### Evals

**Eval**:
A test of how well thirdshift's agents do their work: offline, on an **Eval suite** in an **Experiment**, or online, on a sample of merged work in a **Scoring run**.
_Avoid_: evaluation, benchmark

**Eval suite**:
The **Eval tasks** that test one kind of session, such as the code review or the **Spec review**.
_Avoid_: dataset, golden dataset, test set

**Eval task**:
One past situation in an **Eval suite**: a repository as it once was, the kind of session to run on it, and what success means there, such as a bug the review must catch.
_Avoid_: task, case, test case, example, sample

**Difficulty**:
How often an **Eval task** passes on the **Baseline arm**'s setup, measured over a stated number of **Trials**. An Eval task is **discriminating** when its Difficulty lies inside the band an **Eval suite** admits, so that one **Arm** doing better or worse on it can show.
_Avoid_: pass rate, calibration, hardness

**Advisory suite**:
An **Eval suite** with too few discriminating **Eval tasks** for its **Verdict** to pass or block a release. Its Verdict is still shown.
_Avoid_: non-gating suite, informational suite

**Arm**:
One setup that an **Experiment** compares: either a build of thirdshift, with its **Factory skills** and **Session prompts**, the **Process** its **Trials** carry out where its **Eval suite** runs one, and a **Harness**, **Model** and **Effort**, or a **Custom runner**. Either the **Baseline arm** or the **Candidate arm**, or both, may be a Custom runner; the Baseline arm is the current setup, and the Candidate arm holds the change being weighed.
_Avoid_: variant, provider, configuration

**Custom runner**:
A setup outside thirdshift that an **Arm** runs on a **Trial** in place of a thirdshift build and **Process**, taking the prepared repository and **Ticket** and leaving its changes and **Session traces** for the **Experiment** to grade.
_Avoid_: runner (alone; GitHub's word for a CI host), external runner, agent adapter, scaffold

**Trial**:
One attempt at an **Eval task** by one **Arm**, within an **Experiment**: an agent session of its own, every session of the **Process** the Arm carries out up to its first publishing **Step**, or a **Custom runner**'s work and sessions on the **Ticket**. A Trial is not a **Ticket run**; it keeps its sessions, outcome, usage and times under the Experiment and writes no **Command record** of its own.
_Avoid_: run, attempt, sample

**Void Trial**:
A **Trial** that failed for a reason outside its **Arm**, under rules fixed with the **Bar**, such as a sandbox that didn't start or a plan-limit stop. It is re-run, and kept out of the **Verdict**.
_Avoid_: errored Trial, infrastructure failure

**Grader**:
What judges a **Trial** against its **Eval task**'s success criteria, or a **Ticket run** in a **Scoring run**'s sample against the criteria merged work is held to: a check in code, an agent session, or the **Day shift**.
_Avoid_: judge, evaluator, scorer

**Grader panel**:
The model **Graders** an **Experiment**'s **Bar** names to judge each pair of **Trials**, from one **Model** up, each reading the pair in both orders. The panel's call is a majority by family or by Model, as the Bar says, and may stand in for the **Day shift**'s on pairs it doesn't read.
_Avoid_: jury, committee, judges

**Base-test**:
Running one **Arm**'s new tests from a **Trial** on the unchanged repository its **Eval task** starts from, to see whether they check the change at all. Evidence beside the **Scores**, never a Score.
_Avoid_: baseline test, pre-test

**Cross-test**:
Running one **Arm**'s new tests from a **Trial** against the final commit of the other Arm's Trial in the same pair. A failure is a disagreement to look into, not a defect, and changes no **Score**.
_Avoid_: swap test, mutual test

**Score**:
What a **Grader** decides about one **Trial** against its **Eval task**'s success criteria, or about a sampled **Ticket run** on one criterion: whether it passed, and why.
_Avoid_: grade, rating, feedback

**Experiment**:
The **Command** that compares a **Baseline arm** with a **Candidate arm** on the **Eval suites** a change touches, or on the suites named for it, against a **Bar** fixed before it starts, and ends in a **Verdict**. It waits for the same OS account's other live Commands on its machine before starting Trials, including on resume; the Day shift can bypass the wait, with the number of competing Commands recorded beside the Verdict.
_Avoid_: replay, eval run, benchmark run, A/B test

**Bar**:
The rules an **Experiment**'s **Verdict** follows, fixed before it starts: the margin, the pass level and the fail level (the credible levels a pass and a fail are each judged at), the pass rule (since ADR 0025, a pass needs only the pass-level interval above the margin; a pass whose interval lies wholly below zero is reported as worse, within the margin), the prior, the seed and draw count, the **Trials** per **Eval task**, the rules for **Void Trials**, the **Grader panel**'s seats, voting rules and spending limit, whether the **Day shift** grades and whether that counts in the Verdict, and optional cost and time ceilings as Candidate-to-Baseline ratios, off by default.
_Avoid_: threshold, gate, acceptance criteria

**Verdict**:
What an **Experiment** ends in under its **Bar**: pass, fail or inconclusive.
_Avoid_: result, outcome

**Scoring run**:
The weekly **Command** that evaluates production work. A **Grader** gives **Scores** to a sample of the week's merged factory pull requests, whichever machine made them, and a session proposes a **Bug origin** for each bug fixed that week.
_Avoid_: grading run, tasting, production monitoring

**Run metrics**:
What a completed **Command**'s **Command record** and **Session traces** show about how it went, such as its outcome, **Repairs**, CI rounds, **Unaddressed findings**, stage times, tokens and tool errors. Each is kept apart, never combined into one number.
_Avoid_: Run score, KPI, health score

**Bug origin**:
The pull request that introduced a bug, and the **Ticket run** that made it if a Ticket run did, as a session proposed it and the **Day shift** confirmed it.
_Avoid_: culprit, blame
