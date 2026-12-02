# Grilling: #2264, ideas from Matt Pocock's Software Factories course

Issue: https://github.com/JacobStephens2/thirdshift/issues/2264
Research: the course's two Software Factory sections (13 of their 19 lessons read on 2026-11-17, see "Research results"); [sf-kit](https://github.com/fullstacksushil/sf-kit), a cohort member's factory that implements several of them.

## Round 1 (open)

**Q1.1 - Ideas that already have an issue.** Six course ideas already have an open issue: retro on a run (#322, #1698), review as a separate run with the pull request a draft until it passes (#1531), a scoped short-lived GitHub token for each Run (#1486 Q1.2), Self-merge by risk (#950, #966, #1088), starting work from GitHub events (#2263), and verifying frontend changes unattended (#1371, #883, #2022, #2023). The options:
- (a) They stay in their own issues and this grill leaves them alone. I add one comment each to #950 and #1531, the two where the course gives a concrete rule the issue lacks: merge unattended only a two-way door with a small blast radius and no data migration, and keep the pull request a draft until the review has passed.
- (b) They stay, with no comments.

*Recommended:* (a). Each of those issues already has its own context and, for #1486, its own open round. The two comments carry over the only course material that would change how those issues are decided.

*Answer:* 

**Q1.2 - The lint ratchet.** The course has a scheduled task that, once a day, finds one instance of a failing check and opens a pull request fixing just that one. It is how a new rule is rolled out across an existing repository without one large risky change. It stops opening pull requests while earlier ones wait unreviewed, and it never fixes the same failure twice. thirdshift has nothing like it: an Architect run improves structure, and a Fix Pass repairs red CI, but neither works down a backlog of known failures. The options:
- (a) Adopt it as a recipe that needs no new thirdshift code. A small scheduled script files one issue labelled `ratchet` for one failing instance, using a Trusted account to open it and apply `ready-for-agent`. The script files nothing while N `ratchet` issues are still open or one with the same title exists. A Pickup run can take it once it qualifies as a Ready issue. The manual documents the recipe.
- (b) Adopt it as a **Custom process**. Research found three pieces missing, each its own issue (see "Research results").
- (c) Adopt it as a built-in `thirdshift ratchet` Pass.
- (d) Decline.

*Recommended:* (a). It is small, bounded, low-risk work that suits an unattended Pass, and thirdshift's own `CODING_STANDARDS.md` would use it. The script counts open `ratchet` issues and checks titles before filing. Each fix gets the full Ticket run with its review. (b) and (c) build new machinery for what the script and a label can do. The three Custom process gaps are worth filing whatever is chosen here; Round 2 asks about that.

*(Reworded 2026-11-17 after the research came back, before any answer: the first version recommended a Custom process.)*

*Answer:* 

**Q1.3 - The prototype loop.** In the course, an exploration can end in a third verdict besides "simple, implement it" and "complex, ask a person": "this needs a prototype". The factory then builds a throwaway prototype, and each comment on the issue produces the next version, so a non-technical person can steer it without touching code. thirdshift has no such run. Its interactive `prototype` skill is Day shift work. The options:
- (a) Park it until #2263 is decided. The loop is driven by comments, and thirdshift has no way to start work from a comment today.
- (b) Design it now on polling: Triage labels the issue, and a Pass looks for new comments from Trusted accounts.
- (c) Decline. Prototyping stays Day shift work.

*Recommended:* (a). The value is the comment loop for people who don't use a terminal, which is the case on Tourbot. A polled version would add another Pass that reads GitHub each time it runs while #1992 is trying to cut those reads. #696 (a way to get a person's approval and then resume) is the same shape and would be decided with it.

*Answer:* 

**Q1.4 - Alerts as a source of work.** The course feeds the factory from monitors (error reports, slow queries) and stresses that a source whose rate you don't control must not be able to start one run per alert. thirdshift's intake for outside text is `thirdshift triage --file`, and a **Report** always takes a Command slot, even above the **Command limit**. A monitor wired straight to that command would have no brake. The options:
- (a) Document a recipe. The monitor files a `needs-triage` issue from a Trusted account for each alert whose title does not match an open issue. The scheduled Triage Pass takes at most one eligible issue per invocation under the Command limit. The issue tracker is the queue.
- (b) Give Report intake its own queue and limit, so a monitor can call `thirdshift triage --file` directly.
- (c) Decline.

*Recommended:* (a). The Triage Pass applies the Command limit, and the monitor checks open issue titles before filing. The manual should also say plainly that a Report bypasses the Command limit, so nobody wires a monitor to it.

*Answer:* 

**Q1.5 - Exploring issues in a batch.** The course's explore run takes every newly labelled issue at once, so it can group them and catch duplicates among them. A Triage Pass takes one `needs-triage` issue at a time. Each Triage run already checks the open issues: it recommends `wontfix` for a duplicate, and for a Report it comments on the issue that already covers the problem. The options:
- (a) Leave Triage one issue at a time.
- (b) Add a batch mode that triages several `needs-triage` issues in one run.

*Recommended:* (a). Triage can already find duplicates among open issues, including untriaged ones, by searching for matches. A batch would save some session starts at the cost of one run's failure taking several issues with it, and of a second selection rule beside the Pass's configured issue order (`pickup.order`, lowest number first by default).

*Answer:* 

**Q1.6 - Writing down the deliberate differences.** thirdshift runs on the user's own machines (ADR 0009 and #1486 Q1.1), using the Harness trust model in ADR 0013. The operating system's scheduler starts each Pass (ADR 0009). Command records and Session traces stay on the host (ADR 0011 and ADR 0019). The options:
- (a) Keep all three, and add a short section to the manual, "Coming from the Software Factories course", that maps the course's five parts (ticket tracker, git host, runner, orchestrator, observability) to what thirdshift uses and says why it differs.
- (b) Keep all three and write nothing.

*Recommended:* (a). The course's cohorts are the likeliest new readers, and they arrive with that five-part picture. The section also gives the reasons once, where today they are spread over four ADRs.

*Answer:* 

## Settled by earlier answers (shout if any is wrong)

- **The morning rebase overlaps the Fix Pass.** A Fix Pass selects only eligible open pull requests with a Merge conflict or CI red, one at a time. It merges the Base branch in deterministically and can start a Repair session for a conflict or the branch's own failing checks. A targeted Fix run can bring a healthy pull request up to date when it is simply behind its Base branch. How a Pass treats a merged or superseded pull request is #2115.
- **Implementing a whole Spec is already covered** by Spec runs, and the scheduled architecture review by Architect runs.
- **Mutation testing and custom lint rules** are practices for a repository's own checks, not factory features. They are out of this grill.

## Research results (2026-11-17)

- The course's factory lessons read: the factory's goal, sandboxing, secrets and permissions, splitting build from review, retro a run, explore before you commit, what infrastructure is needed, whiteboarding tasks, the ratchet, the morning rebase, the slow-query monitor, prototyping and the wrap-up. Confirmed by reading each lesson page. The lessons on Wayfinder, Review, Codebase Design and Feedback Loops were not read.
- No open or closed thirdshift issue covers a ratchet, a prototype run, alert intake or batch triage. Confirmed by `gh issue list --search` for each on 2026-11-17. `.out-of-scope/` does not exist.
- A Triage run handles duplicates one issue at a time: `src/prompt.rs` tells it to recommend `wontfix` for a duplicate, and `skills/thirdshift-triage/SKILL.md` tells it to comment on the open issue that already covers a Report's problem. Confirmed by source.
- A Report or an explicitly named issue always takes a Command slot, even above the Command limit; unattended Triage Passes honour the limit. Confirmed by `docs/guide.md`, Triage runs.
- A Custom process with no issue or pull request and no Issue-branch or Spec-branch worktree is a Pass and skips at the Command limit. Confirmed by `src/processes.rs` and the glossary's Custom process entry.
- #950 already proposes setting Self-merge by the "door level" the pull request body reports. Confirmed by the issue.
- A Custom process cannot express the ratchet today. Confirmed by source and `docs/guide.md` (an Explore agent's reading; the line numbers were not re-checked by hand). Three pieces are missing:
  - **No "nothing to do" ending.** A failed command Step stops the Process, or with `optional = true` the Process carries on. Only two catalogue Steps can end a Process early and successfully (`src/processes.rs`, `src/processes/architecture.rs`, `src/processes/source.rs`), and the manual says no file setting does it.
  - **Catalogue Delivery needs an issue to open a pull request.** Opening one through `delivery` needs an Issue-branch or Spec-branch worktree, and both need an issue. A Custom process can deliver changes to an existing pull request from a `pull-request` worktree.
  - **No cap on open pull requests.** The nearest gate is the Architect run's open-plan gate (`src/architect.rs`), which counts labelled issues, has no number, and does not apply to a Custom process.
  - A command Step can already hand a result file to the next session Step. A Custom process with neither an issue nor a pull request can already run as a Pass and skip at the Command limit.

## Waiting on research

- Nothing.
