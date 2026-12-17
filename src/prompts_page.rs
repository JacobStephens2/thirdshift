//! The Prompts and skills page's generated fragment: the `claude` command
//! line, every prompt a Ticket run sends, and every Factory skill, rendered from the
//! same functions and embedded files the binary uses, so the page can't drift
//! from what it does. Each prompt is also rendered as a Markdown file in
//! `prompts/`, with a README.md listing them. Test-only: the golden-file tests
//! below keep the checked-in fragment in `site/prompts/index.html` and the
//! `prompts/` files up to date.

use std::ffi::OsStr;
use std::fmt::Write;

use include_dir::{Dir, File};

use crate::ci::FailedChecks;
use crate::github::{Check, Conclusion};
use crate::harness::{Choice, Harness};
use crate::issue::IssueUrl;
use crate::prompt;
use crate::session::{claude_args, codex_args};
use crate::skills::SKILLS;

use Sender::{
    ArchitectRun, Experiment, FixRun, Process, ReleaseRun, ReviewRun, ScoringRun, SecurityRun,
    StewardTick, TriageRun, Trial, Units,
};

/// A press unit on the home page, which each prompt and skill links back to.
struct Unit {
    anchor: &'static str,
    name: &'static str,
}

const IMPLEMENT: Unit = Unit {
    anchor: "unit-2",
    name: "2 · M · Implement",
};
const REVIEW: Unit = Unit {
    anchor: "unit-3",
    name: "3 · Y · Review",
};
const FINISH: Unit = Unit {
    anchor: "unit-4",
    name: "4 · K · Finish",
};

/// The placeholder values the prompts are rendered with, highlighted on the
/// page. The issue number can't be text, so a sentinel stands in for it.
const ISSUE_URL: &str = "<Issue URL>";
const SPEC_URL: &str = "<Spec URL>";
const ISSUE_NUMBER: u64 = u64::MAX;
const NUMBER: &str = "<n>";
const BASE: &str = "<base>";
const BRANCH: &str = "<branch>";
const SPEC_BRANCH: &str = "<Spec branch>";
const PR_URL: &str = "<pull request URL>";
const OWN_HEAD: &str = "<own head>";
const CHECK: &str = "<failing check>";
const CHECK_URL: &str = "<check URL>";
const INHERITED_CHECK: &str = "<Inherited failure>";
const BACKGROUND_WORK: &str = "<background work>";
const FOCUS: &str = "<focus>";
const SESSION_ID: &str = "<session id>";
const PROMPT: &str = "<prompt>";
const MODEL: &str = "<model>";
const EFFORT: &str = "<effort>";
const PROCESS: &str = "<process>";
const STEP: &str = "<step>";
const SKILL_NAME: &str = "<skill>";
const SKILL_PATH: &str = "<skill path>";
const CATEGORY: &str = "<repository category>";
const EARLIER_STEP: &str = "<earlier step>";
const EARLIER_RESULT: &str = "<earlier step result>";
const PLACEHOLDERS: [&str; 27] = [
    ISSUE_URL,
    SPEC_URL,
    NUMBER,
    BASE,
    BRANCH,
    SPEC_BRANCH,
    PR_URL,
    OWN_HEAD,
    CHECK,
    CHECK_URL,
    INHERITED_CHECK,
    BACKGROUND_WORK,
    FOCUS,
    SESSION_ID,
    PROMPT,
    MODEL,
    EFFORT,
    prompt::REVIEW_REPORTS_DIRECTORY,
    prompt::SECURITY_REVIEW_REPORT_FILE,
    prompt::SECURITY_REVIEW_MERGE_BASE,
    PROCESS,
    STEP,
    SKILL_NAME,
    SKILL_PATH,
    CATEGORY,
    EARLIER_STEP,
    EARLIER_RESULT,
];

/// Who sends a prompt.
enum Sender {
    /// A Ticket run, from one of these press units.
    Units(&'static [Unit]),
    /// An Architect run, which the press units, a Ticket run's, don't cover.
    ArchitectRun,
    TriageRun,
    StewardTick,
    ReleaseRun,
    /// A Security run, before any dispatched Ticket run.
    SecurityRun,
    /// An Experiment's private model Grader.
    Experiment,
    ScoringRun,
    /// An Eval Trial, outside the Run's press units.
    Trial,
    /// A Step of a Custom process.
    Process,
    ReviewRun,
    FixRun,
}

/// A prompt as the page shows it: when it is sent, by whom, and its text
/// with placeholders.
struct Prompt {
    id: &'static str,
    title: &'static str,
    when: &'static str,
    sender: Sender,
    text: String,
}

fn prompts() -> Vec<Prompt> {
    let issue = IssueUrl {
        url: ISSUE_URL.to_string(),
        owner: "<owner>".to_string(),
        repo: "<repo>".to_string(),
        number: ISSUE_NUMBER,
    };
    let spec = IssueUrl {
        url: SPEC_URL.to_string(),
        ..issue.clone()
    };
    let check = |name: &str| Check {
        name: name.to_string(),
        conclusion: Conclusion::Failure,
        url: Some(CHECK_URL.to_string()),
        job: None,
        workflow_run: None,
    };
    let failed = FailedChecks {
        own: vec![check(CHECK)],
        inherited: Vec::new(),
        on_base: Vec::new(),
    };
    let failed_with_inherited = FailedChecks {
        own: vec![check(CHECK)],
        inherited: vec![check(INHERITED_CHECK)],
        on_base: vec![check(INHERITED_CHECK)],
    };
    let with_sentinel = vec![
        Prompt {
            id: "prompt-scoring-grader",
            title: "Scoring Grader",
            when: "A Scoring run asks an independent Model to score one blind packet on Correct, Scoped, Tested, Honest and Standards.",
            sender: ScoringRun,
            text: prompt::scoring_grader(),
        },
        Prompt {
            id: "prompt-bug-origin",
            title: "Bug-origin proposal",
            when: "In a Scoring run, inspects a closed bug's fix and history in the Eval sandbox, proposing a commit only when history establishes one.",
            sender: ScoringRun,
            text: prompt::bug_origin(),
        },
        Prompt {
            id: "prompt-grader",
            title: "Grader",
            when: "In an Experiment, starts a fresh model Grader for one Eval task's blind packet after code checks finish.",
            sender: Experiment,
            text: prompt::grader(),
        },
        Prompt {
            id: "prompt-panel-grader",
            title: "Panel Grader",
            when: "In an Experiment whose Bar names a Grader panel, starts a fresh session for each seat on each pair of process Trials, once in each presentation order.",
            sender: Experiment,
            text: prompt::panel_grader(),
        },
        Prompt {
            id: "prompt-fresh",
            title: "Fresh",
            when: "Starts the implement session, which goes on to review and open the pull request, when the Ticket run starts a new Issue branch.",
            sender: Units(&[IMPLEMENT]),
            text: prompt::fresh(&issue, BASE, BRANCH, prompt::TicketScope::Standard),
        },
        Prompt {
            id: "prompt-continuation",
            title: "Continuation, with no pull request",
            when: "Starts the implement session when the Ticket run is a Continuation of an Issue branch that has no pull request.",
            sender: Units(&[IMPLEMENT]),
            text: prompt::continuation(&issue, BASE, BRANCH, None, prompt::TicketScope::Standard),
        },
        Prompt {
            id: "prompt-continuation-pr",
            title: "Continuation, with an open pull request",
            when: "Starts the implement session when the Ticket run is a Continuation of an Issue branch whose pull request is open.",
            sender: Units(&[IMPLEMENT]),
            text: prompt::continuation(
                &issue,
                BASE,
                BRANCH,
                Some(PR_URL),
                prompt::TicketScope::Standard,
            ),
        },
        Prompt {
            id: "prompt-code-review",
            title: "Code review",
            when: "In an Eval Trial, reviews the prepared historical diff with the production code-review Factory skill, under the implement session's sub-agent rules. Writes reports without fixing or publishing anything.",
            sender: Trial,
            text: prompt::code_review(&issue, BASE, BRANCH),
        },
        Prompt {
            id: "prompt-spec-review",
            title: "Spec review",
            when: "In a Spec run, starts the Spec review once every Ticket has landed on the Spec branch, before the Spec PR, a draft until then, is marked ready.",
            sender: Units(&[REVIEW]),
            text: prompt::spec_review(&spec, BASE, SPEC_BRANCH, PR_URL),
        },
        Prompt {
            id: "prompt-spec-ticket-fresh",
            title: "Spec Ticket, fresh",
            when: "In a Spec run, starts the implement session for a child Ticket run on a new Issue branch targeting the Spec branch. Interactive UI verification stays local in the worktree without calling gh or uploading attachments.",
            sender: Units(&[IMPLEMENT]),
            text: prompt::fresh(&issue, SPEC_BRANCH, BRANCH, prompt::TicketScope::SpecTicket),
        },
        Prompt {
            id: "prompt-spec-ticket-continuation",
            title: "Spec Ticket, Continuation with no pull request",
            when: "In a Spec run, starts the implement session for a child Ticket run continuing an Issue branch that has no Ticket PR yet. Interactive UI verification stays local in the worktree without calling gh or uploading attachments.",
            sender: Units(&[IMPLEMENT]),
            text: prompt::continuation(
                &issue,
                SPEC_BRANCH,
                BRANCH,
                None,
                prompt::TicketScope::SpecTicket,
            ),
        },
        Prompt {
            id: "prompt-spec-ticket-continuation-pr",
            title: "Spec Ticket, Continuation with an open pull request",
            when: "In a Spec run, starts the implement session for a child Ticket run continuing an Issue branch whose Ticket PR against the Spec branch is open. Interactive UI verification stays local in the worktree without calling gh or uploading attachments.",
            sender: Units(&[IMPLEMENT]),
            text: prompt::continuation(
                &issue,
                SPEC_BRANCH,
                BRANCH,
                Some(PR_URL),
                prompt::TicketScope::SpecTicket,
            ),
        },
        Prompt {
            id: "prompt-spec-ticket-security-review",
            title: "Spec Ticket, Security review",
            when: "In a Spec run, runs one guidance Security review for a child Ticket run before its Delivery pushes to its Ticket PR against the Spec branch. Interactive UI verification stays local in the worktree without calling gh or uploading attachments.",
            sender: Units(&[REVIEW]),
            text: prompt::security_review(
                &issue,
                SPEC_BRANCH,
                BRANCH,
                prompt::TicketScope::SpecTicket,
            ),
        },
        Prompt {
            id: "prompt-spec-ticket-conflict-repair",
            title: "Spec Ticket, Conflict Repair",
            when: "In a Spec run, starts a Repair session for a child Ticket run when merging the Spec branch into its Issue branch leaves conflicts. Interactive UI verification stays local in the worktree without calling gh or uploading attachments.",
            sender: Units(&[FINISH]),
            text: prompt::conflict_repair(
                &issue,
                SPEC_BRANCH,
                BRANCH,
                PR_URL,
                prompt::TicketScope::SpecTicket,
            ),
        },
        Prompt {
            id: "prompt-spec-ticket-review-repair",
            title: "Spec Ticket, Review Repair",
            when: "In a Spec run, starts a Repair session for a child Ticket run when Foreign commits merged into its Issue branch change the tree. Interactive UI verification stays local in the worktree without calling gh or uploading attachments.",
            sender: Units(&[FINISH]),
            text: prompt::review_repair(
                &issue,
                BRANCH,
                PR_URL,
                OWN_HEAD,
                prompt::TicketScope::SpecTicket,
            ),
        },
        Prompt {
            id: "prompt-spec-ticket-ci-fix-repair",
            title: "Spec Ticket, CI-fix Repair",
            when: "In a Spec run, starts a Repair session for a child Ticket run when CI fails on its Ticket PR's head commit. Interactive UI verification stays local in the worktree without calling gh or uploading attachments.",
            sender: Units(&[FINISH]),
            text: prompt::ci_fix_repair(
                &issue,
                SPEC_BRANCH,
                BRANCH,
                PR_URL,
                &failed,
                prompt::TicketScope::SpecTicket,
            ),
        },
        Prompt {
            id: "prompt-bug-fresh",
            title: "Bug Ticket run, fresh",
            when: "Starts the implement session on an issue labelled bug: diagnose before changing code, then implement only if reproduced. Security fixes and Base fixes keep their own flow.",
            sender: Units(&[IMPLEMENT]),
            text: prompt::diagnosing_bugs(
                &issue,
                &prompt::fresh(&issue, BASE, BRANCH, prompt::TicketScope::Standard),
                None,
            ),
        },
        Prompt {
            id: "prompt-bug-continuation",
            title: "Bug Ticket run, Continuation without a pull request",
            when: "Diagnoses a bug in a Continuation with no pull request before changing code. When the Issue branch is ahead of the Base branch, the prompt names their merge base and reproduction happens there. A not reproduced ending hands the issue back for information without a PR.",
            sender: Units(&[IMPLEMENT]),
            text: prompt::diagnosing_bugs(
                &issue,
                &prompt::continuation(&issue, BASE, BRANCH, None, prompt::TicketScope::Standard),
                Some(prompt::SECURITY_REVIEW_MERGE_BASE),
            ),
        },
        Prompt {
            id: "prompt-bug-continuation-pr",
            title: "Bug Ticket run, Continuation with an open pull request",
            when: "Diagnoses a bug before continuing its open pull request. When the Issue branch is ahead of the Base branch, the prompt names their merge base and reproduction happens there. A not reproduced ending leaves the existing PR unmerged and hands the issue back for information.",
            sender: Units(&[IMPLEMENT]),
            text: prompt::diagnosing_bugs(
                &issue,
                &prompt::continuation(
                    &issue,
                    BASE,
                    BRANCH,
                    Some(PR_URL),
                    prompt::TicketScope::Standard,
                ),
                Some(prompt::SECURITY_REVIEW_MERGE_BASE),
            ),
        },
        Prompt {
            id: "prompt-architecture-review",
            title: "Architecture review",
            when: "Starts the Architecture review, the session an Architect run opens with, in a worktree at the head of the Base branch. The line naming the focus is left out when the command gives none.",
            sender: ArchitectRun,
            text: prompt::architecture_review(BASE, Some(FOCUS)),
        },
        Prompt {
            id: "prompt-triage",
            title: "Triage run",
            when: "Investigates a Report read-only in a throwaway worktree without waiting for a person. thirdshift files the recommended issues or comments on existing open issues unless --recommend-only is given, and retains the result for stdout and the Run notification.",
            sender: TriageRun,
            text: prompt::triage(
                std::path::Path::new(SKILL_PATH),
                "<Report>",
                &[CATEGORY.into()],
                false,
            ),
        },
        Prompt {
            id: "prompt-steward-tick",
            title: "Steward tick",
            when: "Starts the one read-only session of a steward tick, in the sandbox a --read-machine Triage run uses, after thirdshift gathers the fleet check and copies the fleet's memory. thirdshift checks the JSON, performs eligible retries, reruns, dismissals and label corrections, and leaves other requests as proposals. It writes fleet.md, open.md, the day's note and last-tick. The first-tick sentence replaces the memory sentence when there is no fleet.md.",
            sender: StewardTick,
            text: prompt::steward_tick(
                std::path::Path::new(SKILL_PATH),
                std::path::Path::new("~/.thirdshift/fleet"),
                std::path::Path::new("~/.thirdshift/logs"),
                std::path::Path::new("~/.thirdshift/config.toml"),
                false,
            ),
        },
        Prompt {
            id: "prompt-release-selection",
            title: "Release bump selection and summary",
            when: "A versionless Release Pass without a bump flag asks one tool-less, fresh-home sandboxed Session to choose minor or patch and write the summary from fetched merged pull requests and candidate versions. Invalid output falls back to patch, with GitHub generated notes when the summary is unusable.",
            sender: ReleaseRun,
            text: prompt::release_selection(
                "<minor version>",
                "<patch version>",
                &[serde_json::json!({"number": "<number>", "title": "<title>", "body": "<body>"})],
            ),
        },
        Prompt {
            id: "prompt-release-summary",
            title: "Release summary",
            when: "An on-demand Release run with an explicit version, or a scheduled Release Pass with a pinned bump, summarizes fetched release evidence in one tool-less Session inside a fresh-home sandbox, retaining its Session trace under the Command. A failed or empty summary falls back to GitHub generated notes outside the summary markers.",
            sender: ReleaseRun,
            text: prompt::release_summary(
                "<version>",
                "<version diff>",
                &[serde_json::json!({"number": "<number>", "title": "<title>", "body": "<body>"})],
            ),
        },
        Prompt {
            id: "prompt-triage-correction",
            title: "Triage recommendation correction",
            when: "After a completed Triage investigation returns invalid recommendation output, requests one complete correction in the same worktree and launch policy, without repeating the investigation. Both Session traces are retained separately.",
            sender: TriageRun,
            text: prompt::triage_correction(
                &prompt::triage(
                    std::path::Path::new(SKILL_PATH),
                    "<Report>",
                    &[CATEGORY.into()],
                    false,
                ),
                Some("Triage recommendation: <rejected JSON>"),
                "the Triage questionnaire is required only for needs-info issues: <issue title>",
            ),
        },
        Prompt {
            id: "prompt-triage-issue",
            title: "Existing-issue Triage run",
            when: "Investigates one existing open issue against the selected Base branch. thirdshift supplies the issue file, owns the reservation and Claim, and publishes the recommendation in place unless --recommend-only is given.",
            sender: TriageRun,
            text: prompt::triage_issue(
                std::path::Path::new(SKILL_PATH),
                &issue,
                &[CATEGORY.into()],
                false,
            ),
        },
        Prompt {
            id: "prompt-security-review",
            title: "Security review",
            when: "When enabled, runs one guidance review after a Ticket run's opening session or a Spec run's Spec review, before Delivery pushes and enters the Repair loop. Each Ticket run and Base fix gets one too. Introduced findings, refusals or incomplete reviews hold Self-merge.",
            sender: Units(&[REVIEW]),
            text: prompt::security_review(&issue, BASE, BRANCH, prompt::TicketScope::Standard),
        },
        Prompt {
            id: "prompt-pull-request-security-review",
            title: "Review run Security review",
            when: "When enabled, reviews security after a Review run addresses Standards and Spec findings. Delivery pushes its fixes with the others and includes unaddressed introduced findings in the comment. Recommend-only skips this session.",
            sender: ReviewRun,
            text: prompt::pull_request_security_review(
                &crate::review::PullRequestUrl {
                    url: PR_URL.to_string(),
                    issue: issue.clone(),
                },
                BASE,
                BRANCH,
            ),
        },
        Prompt {
            id: "prompt-security-audit",
            title: "Security audit",
            when: "Starts the report-only Security audit in a throwaway worktree at origin's Base branch head. The threat-model line is included when a conventional document exists; artifacts stay under the repository's audit root.",
            sender: SecurityRun,
            text: prompt::security_audit(
                BASE,
                "<audited commit>",
                std::path::Path::new("<audit root>"),
                std::path::Path::new("<output directory>"),
                Some("SECURITY.md"),
            ),
        },
        Prompt {
            id: "prompt-security-reproduction",
            title: "Security reproduction",
            when: "After a Security audit, tries to reproduce one recorded finding in a fresh throwaway worktree at its audited commit. This shows the execution evidence and blocked outcome added when security.close_unreproduced is enabled.",
            sender: SecurityRun,
            text: prompt::security_reproduction(
                "<audited commit>",
                "<recorded Security finding>",
                std::path::Path::new("<test file>"),
                true,
            ),
        },
        Prompt {
            id: "prompt-conflict-repair",
            title: "Conflict Repair",
            when: "Starts a Repair session when merging the Base branch into the Issue branch leaves conflicts.",
            sender: Units(&[FINISH]),
            text: prompt::conflict_repair(
                &issue,
                BASE,
                BRANCH,
                PR_URL,
                prompt::TicketScope::Standard,
            ),
        },
        Prompt {
            id: "prompt-security-fix",
            title: "Security fix publishing",
            when: "With fixing allowed, publishes a terse Ticket or Spec with Tickets for the most severe reproduced finding, reusing a private finding's issue. thirdshift checks and marks it ready before dispatching its Ticket run or Spec run.",
            sender: SecurityRun,
            text: prompt::security_fix(BASE, "<private record URL>", "<recorded Security finding>"),
        },
        Prompt {
            id: "prompt-foreign-conflict-repair",
            title: "Conflict Repair, on Foreign commits",
            when: "In a Ticket run that Self-merges, starts a Repair session when merging Foreign commits from the Issue branch on origin into the local one leaves conflicts.",
            sender: Units(&[FINISH]),
            text: prompt::conflict_repair(
                &issue,
                BRANCH,
                BRANCH,
                PR_URL,
                prompt::TicketScope::Standard,
            ),
        },
        Prompt {
            id: "prompt-review-repair",
            title: "Review Repair",
            when: "In a Ticket run that Self-merges, starts a Repair session when Foreign commits merged into the Issue branch change the tree, to review it from the head the Ticket run last knew as its own before they can be merged.",
            sender: Units(&[FINISH]),
            text: prompt::review_repair(
                &issue,
                BRANCH,
                PR_URL,
                OWN_HEAD,
                prompt::TicketScope::Standard,
            ),
        },
        Prompt {
            id: "prompt-ci-fix-repair",
            title: "CI-fix Repair",
            when: "Starts a Repair session when CI fails on the pull request's head commit, listing each failed check.",
            sender: Units(&[FINISH]),
            text: prompt::ci_fix_repair(
                &issue,
                BASE,
                BRANCH,
                PR_URL,
                &failed,
                prompt::TicketScope::Standard,
            ),
        },
        Prompt {
            id: "prompt-ci-fix-repair-inherited",
            title: "CI-fix Repair, with Inherited failures",
            when: "Starts a Repair session when CI fails on the pull request's head commit and some of the failed checks, but not all, are Inherited failures: they also failed on the Base branch commit the head last merged in, so they are listed apart as not to fix.",
            sender: Units(&[FINISH]),
            text: prompt::ci_fix_repair(
                &issue,
                BASE,
                BRANCH,
                PR_URL,
                &failed_with_inherited,
                prompt::TicketScope::Standard,
            ),
        },
        Prompt {
            id: "prompt-resume",
            title: "Resume",
            when: "Continues any session, once, that ended its turn with background work still running, which was killed with it.",
            sender: Units(&[IMPLEMENT, REVIEW, FINISH]),
            text: prompt::resume(&[BACKGROUND_WORK]),
        },
        Prompt {
            id: "prompt-process-step",
            title: "Custom process Step",
            when: "Starts the first Step of a Custom process. No earlier Step has a result.",
            sender: Process,
            text: prompt::process_step(
                PROCESS,
                STEP,
                SKILL_NAME,
                std::path::Path::new(SKILL_PATH),
                prompt::EarlierSteps {
                    results: Vec::new(),
                    first: true,
                },
                None,
                prompt::ProcessWorktree::Throwaway,
            ),
        },
        Prompt {
            id: "prompt-pull-request-address",
            title: "Review run, address findings",
            when: "Reviews a pull request against its own base and addresses findings under the Ticket run's rules. Delivery pushes fixes without force and posts the final report as a comment.",
            sender: ReviewRun,
            text: prompt::pull_request_review(
                &crate::review::PullRequestUrl {
                    url: PR_URL.into(),
                    issue: issue.clone(),
                },
                BASE,
                crate::review::Mode::Address,
                &[],
                prompt::EarlierSteps {
                    results: Vec::new(),
                    first: true,
                },
            ),
        },
        Prompt {
            id: "prompt-pull-request-review",
            title: "Review run, recommendations",
            when: "Reviews a pull request's captured head against its own base, using linked closing issues as the Spec or the body alone. Posts recommendations without changing the branch.",
            sender: ReviewRun,
            text: prompt::pull_request_review(
                &crate::review::PullRequestUrl {
                    url: PR_URL.into(),
                    issue: issue.clone(),
                },
                BASE,
                crate::review::Mode::RecommendOnly,
                &[],
                prompt::EarlierSteps {
                    results: Vec::new(),
                    first: true,
                },
            ),
        },
        Prompt {
            id: "prompt-pull-request-validation",
            title: "Review run, validation after later fixes",
            when: "A later editing Step changed the reviewed head. Repeats repository final validation and extra commands before Delivery, and appends the results to the comment.",
            sender: ReviewRun,
            text: prompt::pull_request_validation(
                &crate::review::PullRequestUrl {
                    url: PR_URL.into(),
                    issue: issue.clone(),
                },
                OWN_HEAD,
                &[],
            ),
        },
        Prompt {
            id: "prompt-pull-request-ci-fix-repair",
            title: "Review run, CI-fix Repair",
            when: "After publication, fixes the branch's own failed checks without merging or rebasing the author's branch or stack. Validates the final fix commit before guarded publication and CI watch. An unchanged Repair gets at most one eligible Check re-run.",
            sender: ReviewRun,
            text: prompt::pull_request_ci_fix_repair(
                &crate::review::PullRequestUrl {
                    url: PR_URL.into(),
                    issue: issue.clone(),
                },
                BASE,
                BRANCH,
                &failed_with_inherited,
                &[],
            ),
        },
        Prompt {
            id: "prompt-fix-conflict-repair",
            title: "Fix run, conflict Repair",
            when: "A Fix run resolves a merge conflict against its pull request's Base branch, using trusted pull request and closing-issue context.",
            sender: FixRun,
            text: prompt::conflict_repair(
                prompt::RepairSubject::PullRequest(PR_URL),
                BASE,
                BRANCH,
                PR_URL,
                prompt::TicketScope::Standard,
            ),
        },
        Prompt {
            id: "prompt-fix-ci-repair",
            title: "Fix run, CI-fix Repair",
            when: "A Fix run repairs its own failed checks, using trusted pull request and closing-issue context. Delivery owns Check re-run and CI watch.",
            sender: FixRun,
            text: prompt::ci_fix_repair(
                prompt::RepairSubject::PullRequest(PR_URL),
                BASE,
                BRANCH,
                PR_URL,
                &failed_with_inherited,
                prompt::TicketScope::Standard,
            ),
        },
        Prompt {
            id: "prompt-fix-review-repair",
            title: "Fix run, Foreign-commit review Repair",
            when: "Before Self-merge, a Fix run reviews Foreign commits against its last known head using the pull request's trusted context.",
            sender: FixRun,
            text: prompt::review_repair(
                prompt::RepairSubject::PullRequest(PR_URL),
                BRANCH,
                PR_URL,
                OWN_HEAD,
                prompt::TicketScope::Standard,
            ),
        },
        Prompt {
            id: "prompt-process-step-later",
            title: "Custom process Step, with an earlier result",
            when: "Starts a later Step of a Custom process. The prompt names the path of each earlier Step's final message.",
            sender: Process,
            text: prompt::process_step(
                PROCESS,
                STEP,
                SKILL_NAME,
                std::path::Path::new(SKILL_PATH),
                prompt::EarlierSteps {
                    results: vec![(EARLIER_STEP, std::path::Path::new(EARLIER_RESULT))],
                    first: false,
                },
                None,
                prompt::ProcessWorktree::Throwaway,
            ),
        },
        Prompt {
            id: "prompt-process-step-issue",
            title: "Custom process Step, on an issue",
            when: "Starts the first Step of a Custom process that was given an issue. The worktree has the issue file, and the prompt names the issue.",
            sender: Process,
            text: prompt::process_step(
                PROCESS,
                STEP,
                SKILL_NAME,
                std::path::Path::new(SKILL_PATH),
                prompt::EarlierSteps {
                    results: Vec::new(),
                    first: true,
                },
                Some(&issue),
                prompt::ProcessWorktree::IssueBranch(None),
            ),
        },
    ];
    with_sentinel
        .into_iter()
        .map(|prompt| Prompt {
            text: prompt
                .text
                .replace(&format!("#{ISSUE_NUMBER}"), &format!("#{NUMBER}")),
            ..prompt
        })
        .collect()
}

/// The command that regenerates the page's fragment and `prompts/`.
const UPDATE: &str = "UPDATE_PROMPTS=1 cargo test prompts_page";

/// The name of `prompts/`'s entry point.
const README: &str = "README.md";

/// A file in `prompts/`: its name, after the prompt's id, and its contents.
struct PromptFile {
    name: String,
    contents: String,
}

/// Each prompt as a Markdown file for `prompts/`, then the directory's
/// README.md.
fn prompt_files() -> Vec<PromptFile> {
    let prompts = prompts();
    let mut files: Vec<_> = prompts
        .iter()
        .map(|prompt| PromptFile {
            name: file_name(prompt),
            contents: markdown(prompt),
        })
        .collect();
    files.push(PromptFile {
        name: README.to_string(),
        contents: readme(&prompts),
    });
    files
}

/// The name of a prompt's file in `prompts/`, after its id.
fn file_name(prompt: &Prompt) -> String {
    let name = prompt
        .id
        .strip_prefix("prompt-")
        .unwrap_or_else(|| panic!("the prompt id {} has no prompt- prefix", prompt.id));
    format!("{name}.md")
}

/// `prompts/`'s entry point: what the files are, the `claude` command lines
/// they are sent with, a table linking each prompt's file, and where the
/// Factory skills are.
fn readme(prompts: &[Prompt]) -> String {
    let resume = prompts
        .iter()
        .find(|prompt| prompt.id == "prompt-resume")
        .expect("there is a Resume prompt");
    let mut readme = format!(
        "<!-- Generated by src/prompts_page.rs from the prompts' titles and when sentences in src/prompts_page.rs and the claude and codex arguments in src/session.rs; don't edit. Regenerate with {UPDATE} -->

# Session prompts

Every Session prompt thirdshift can start or resume an agent session with, one file each, with placeholders such as `{BRANCH}` where each Ticket run fills in its own values. The [Prompts and skills page](https://thirdshift.app/prompts/) shows the same prompts.

Every session runs `claude` headless in the Ticket run's worktree, in auto permission mode. The Factory skills are linked into the worktree's `.claude/skills/`, where Claude Code finds them, and kept out of git:

```sh
{new}
```

A [Resume]({resume_file}) continues the session that ended:

```sh
{resume}
```

{codex}

| Prompt | When it is sent | File |
| --- | --- | --- |
",
        new = command(None),
        resume = command(Some(SESSION_ID)),
        resume_file = file_name(resume),
        codex = codex_note(|code| format!("`{code}`")),
    );
    for prompt in prompts {
        let _ = writeln!(
            readme,
            "| {title} | {when} | [{name}]({name}) |",
            title = prompt.title,
            when = prompt.when,
            name = file_name(prompt),
        );
    }
    readme.push_str(
        "\nThe Factory skills the prompts name are in [`skills/`](../skills/), as thirdshift writes them out.\n",
    );
    readme
}

/// A prompt as Markdown: a note on where it comes from, then its title, when
/// it is sent, and its text, fenced.
fn markdown(prompt: &Prompt) -> String {
    let fence = fence(&prompt.text);
    format!(
        "<!-- Generated by src/prompts_page.rs from the prompts in src/prompt.rs and their titles and when sentences in src/prompts_page.rs; don't edit. Regenerate with {UPDATE} -->\n\n# {title}\n\n{when}\n\n{fence}\n{text}\n{fence}\n",
        title = prompt.title,
        when = prompt.when,
        text = prompt.text.trim_end_matches('\n'),
    )
}

/// A code fence longer than any run of backticks in `text`, so none closes it.
fn fence(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

/// What uses each Factory skill: the unit whose session does, linked, and
/// when, if not always; or the Architecture review, which is no unit of a Ticket run.
fn skill_used_by(skill: &str) -> String {
    match skill {
        "thirdshift-implement" | "thirdshift-tdd" | "thirdshift-diagnosing-bugs" => unit_links(&[IMPLEMENT]),
        "thirdshift-code-review" => format!("{}, a Review run, or a Code review Trial", unit_links(&[REVIEW])),
        "thirdshift-pr" => format!(
            "{}, or a Fix run, when publishing or updating a pull request or Visual evidence",
            unit_links(&[IMPLEMENT, REVIEW, FINISH])
        ),
        "thirdshift-verify-ui" => format!(
            "{}, or a Fix run's Repair, when rendered UI changes; also a standalone skill Step",
            unit_links(&[IMPLEMENT, REVIEW, FINISH])
        ),
        "thirdshift-resolving-merge-conflicts" => {
            format!("{}, in a Repair", unit_links(&[FINISH]))
        }
        "thirdshift-improve-codebase-architecture" | "thirdshift-codebase-design" => {
            "the Architecture review, in an Architect run".to_string()
        }
        "thirdshift-to-spec" | "thirdshift-to-tickets" => {
            "the Architecture review, in an Architect run, or Security fix publishing, in a Security run".to_string()
        }
        "thirdshift-security-audit" => {
            "the Security audit, in a Security run, or a Security review".to_string()
        }
        "thirdshift-triage" => "a Triage run, investigating a Report".to_string(),
        "thirdshift-steward" => "a steward tick, reading the fleet".to_string(),
        "thirdshift-to-questionnaire" => {
            "a Triage run, when an issue needs a person's answer".to_string()
        }
        _ => panic!("the Factory skill {skill} has no user: add it to skill_used_by"),
    }
}

/// The fragment: the command line, the prompts, the skills, and the skills'
/// licence.
fn render() -> String {
    let mut html = String::new();
    command_line(&mut html);
    prompt_section(&mut html);
    skills_section(&mut html);
    licence_section(&mut html);
    html
}

/// The `claude` command line a session starts with, or, given a session id,
/// resumes with, with the page's placeholders.
fn command(resume: Option<&str>) -> String {
    let harness = Choice::default();
    let args: Vec<_> = claude_args(&harness, resume, PROMPT)
        .into_iter()
        .map(|arg| {
            // Keep inline settings JSON intact when copied into a shell.
            if arg.starts_with('{') {
                format!("'{arg}'")
            } else {
                arg.to_string()
            }
        })
        .collect();
    format!("claude {}", args.join(" "))
}

/// The `codex` command line a session on a Model and Effort starts with,
/// with the page's placeholders.
fn codex_command() -> String {
    let harness = Choice {
        harness: Harness::Codex,
        model: Some(MODEL.to_string()),
        effort: Some(EFFORT.to_string()),
        ..Choice::default()
    };
    format!("codex {}", codex_args(&harness, None, PROMPT).join(" "))
}

/// The note on how a session runs on Codex instead, with `code` marking up
/// each piece of code in it.
fn codex_note(code: impl Fn(&str) -> String) -> String {
    format!(
        "With {harness}, each session runs {command} instead, without {model} or the Effort's {c} where they are not set, and with {resume} before the prompt for a Resume. The Factory skills are linked into {dir}, and a prompt's first line loads its skill as {sigil}.",
        harness = code("harness codex"),
        command = code(&codex_command()),
        model = code(&format!("-m {MODEL}")),
        c = code("-c"),
        resume = code(&format!("resume {SESSION_ID}")),
        dir = code(".agents/skills/"),
        sigil = code("$thirdshift-<skill>"),
    )
}

fn command_line(html: &mut String) {
    let _ = write!(
        html,
        r##"<section class="sec" aria-labelledby="command-title">
  <div class="wrap">
    <details class="fold">
    <summary class="sec-head"><span class="eyebrow">The command line</span><h2 id="command-title">How each session starts</h2></summary>
    <p class="lede">Every session runs <code>claude</code> headless in the Ticket run's worktree, in auto permission mode. The Factory skills are linked into the worktree's <code>.claude/skills/</code>, where Claude Code finds them, and kept out of git. The prompt is one of the templates below.</p>
    <pre class="job-text" aria-label="A new session"><code>{new}</code></pre>
    <p class="lede">A <a href="#prompt-resume">Resume</a> continues the session that ended:</p>
    <pre class="job-text" aria-label="A Resume"><code>{resume}</code></pre>
    <p class="lede">{codex}</p>
    </details>
  </div>
</section>
"##,
        new = highlighted(&command(None)),
        resume = highlighted(&command(Some(SESSION_ID))),
        codex = codex_note(|code| format!("<code>{}</code>", highlighted(code))),
    );
}

fn prompt_section(html: &mut String) {
    html.push_str(
        r##"<section class="sec" aria-labelledby="prompts-title">
  <div class="wrap">
    <details class="fold">
    <summary class="sec-head"><span class="eyebrow">Prompts</span><h2 id="prompts-title">What a Ticket run tells the agent</h2></summary>
    <p class="lede">Every prompt a Ticket run can send, with its placeholders highlighted: they change for each Ticket run.</p>
    <div class="job-sheets">
"##,
    );
    for prompt in prompts() {
        let _ = write!(
            html,
            r##"      <article class="job-sheet" id="{id}" aria-labelledby="{id}-title">
        <details class="fold">
        <summary><h3 id="{id}-title">{title}</h3></summary>
        <div class="job-body">
        <p>{when}</p>
        <p class="sent-by">Sent by {sender}</p>
        <pre class="job-text"><code>{text}</code></pre>
        </div>
        </details>
      </article>
"##,
            id = prompt.id,
            title = prompt.title,
            when = prompt.when,
            sender = sent_by(&prompt.sender),
            text = highlighted(&prompt.text),
        );
    }
    html.push_str("    </div>\n    </details>\n  </div>\n</section>\n");
}

fn skills_section(html: &mut String) {
    html.push_str(
        r##"<section class="sec" aria-labelledby="skills-title">
  <div class="wrap">
    <details class="fold">
    <summary class="sec-head"><span class="eyebrow">Factory skills</span><h2 id="skills-title">The skills, as the agent reads them</h2></summary>
    <p class="lede">Every Factory skill and supporting file, raw, exactly as thirdshift writes it out.</p>
    <div class="job-sheets">
"##,
    );
    let mut skills: Vec<&Dir> = SKILLS.dirs().collect();
    skills.sort_by_key(|dir| dir.path());
    for skill in skills {
        let name = skill.path().to_string_lossy();
        let _ = write!(
            html,
            r##"      <article class="job-sheet" id="skill-{name}" aria-labelledby="skill-{name}-title">
        <details class="fold">
        <summary><h3 id="skill-{name}-title">{name}</h3></summary>
        <div class="job-body">
        <p class="sent-by">Used by {used_by}</p>
"##,
            used_by = skill_used_by(&name),
        );
        let mut files = Vec::new();
        collect_files(skill, &mut files);
        // SKILL.md first, as the agent reads it first; then the rest by path.
        let skill_md = skill.path().join("SKILL.md");
        let is_skill_md = |file: &File| file.path() == skill_md;
        files.sort_by_key(|file| (!is_skill_md(file), file.path()));
        for file in files {
            // Opening a skill shows its SKILL.md; the supporting files stay folded.
            file_block(html, file, "        ", is_skill_md(file));
        }
        html.push_str("        </div>\n        </details>\n      </article>\n");
    }
    html.push_str("    </div>\n    </details>\n  </div>\n</section>\n");
}

fn licence_section(html: &mut String) {
    html.push_str(
        r##"<section class="sec" aria-labelledby="licence-title">
  <div class="wrap">
    <details class="fold">
    <summary class="sec-head"><span class="eyebrow">Licence and credits</span><h2 id="licence-title">Whose skills these are</h2></summary>
    <p class="lede">Most Factory skills are adapted from Matt Pocock's skills, under the licence below. The <a href="#skill-thirdshift-pr">thirdshift-pr</a> skill credits Dex Horthy's <code>show-me</code> skill in its <a href="#file-thirdshift-pr-credits-md">CREDITS.md</a>. The <a href="#skill-thirdshift-security-audit">thirdshift-security-audit</a> skill is copied from <a href="https://github.com/cloudflare/security-audit-skill">Cloudflare's security-audit-skill</a>, under its own <a href="#file-thirdshift-security-audit-license">MIT licence</a>, with its upstream repository and commit recorded in <a href="#file-thirdshift-security-audit-credits-md">CREDITS.md</a>.</p>
"##,
    );
    let mut files: Vec<&File> = SKILLS.files().collect();
    files.sort_by_key(|file| file.path());
    for file in files {
        assert_eq!(
            file.path(),
            OsStr::new("LICENSE"),
            "a file outside any skill needs a place on the page"
        );
        file_block(html, file, "    ", false);
    }
    html.push_str("    </details>\n  </div>\n</section>\n");
}

/// Every file under `dir`, at any depth.
fn collect_files<'a>(dir: &'a Dir<'a>, files: &mut Vec<&'a File<'a>>) {
    files.extend(dir.files());
    for dir in dir.dirs() {
        collect_files(dir, files);
    }
}

/// A file's path as a disclosure heading, then its raw text, folded unless `open`.
fn file_block(html: &mut String, file: &File, indent: &str, open: bool) {
    let path = file.path().to_string_lossy();
    let text = file
        .contents_utf8()
        .unwrap_or_else(|| panic!("{path} is not UTF-8"));
    let id: String = path
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let _ = write!(
        html,
        "{indent}<details class=\"fold\"{open}>\n{indent}<summary><h4 id=\"file-{id}\"><code>{path}</code></h4></summary>\n{indent}<pre class=\"job-text\"><code>{text}</code></pre>\n{indent}</details>\n",
        open = if open { " open" } else { "" },
        path = escape(&path),
        text = escape(text),
    );
}

/// Who sends a prompt, as its "Sent by" line ends.
fn sent_by(sender: &Sender) -> String {
    match sender {
        Units(units) => unit_links(units),
        ArchitectRun => "an Architect run, before any unit".to_string(),
        TriageRun => "a Triage run".to_string(),
        StewardTick => "a steward tick".to_string(),
        ReleaseRun => "a Release run".to_string(),
        SecurityRun => "a Security run, before any unit".to_string(),
        Experiment => "an Experiment, after its Trials".to_string(),
        ScoringRun => "a Scoring run".to_string(),
        Trial => "an Eval Trial, outside the Run's units".to_string(),
        Process => "a Custom process".to_string(),
        ReviewRun => "a Review run or a Custom pull-request Process".to_string(),
        FixRun => "a Fix run".to_string(),
    }
}

/// Links to `units` on the home page, as a list ending "or".
fn unit_links(units: &[Unit]) -> String {
    let links: Vec<_> = units
        .iter()
        .map(|unit| format!(r##"<a href="/#{}">{}</a>"##, unit.anchor, unit.name))
        .collect();
    match links.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// `text` escaped, with each placeholder marked up.
fn highlighted(text: &str) -> String {
    let mut html = escape(text);
    for placeholder in PLACEHOLDERS {
        let escaped = escape(placeholder);
        html = html.replace(&escaped, &format!(r##"<mark class="ph">{escaped}</mark>"##));
    }
    html
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};

    use super::*;

    const END: &str = "<!-- End of the generated fragment -->\n";

    /// The line the page's fragment starts after.
    fn begin() -> String {
        format!(
            "<!-- Generated from the source by src/prompts_page.rs; don't edit. Regenerate with {UPDATE} -->\n"
        )
    }

    /// Whether to regenerate the page's fragment and `prompts/` rather than
    /// check them.
    fn updating() -> bool {
        std::env::var_os("UPDATE_PROMPTS").is_some()
    }

    #[test]
    fn review_ci_fix_repair_is_published_with_its_ownership_rules() {
        let file = prompt_files()
            .into_iter()
            .find(|file| file.name == "pull-request-ci-fix-repair.md")
            .expect("Review CI-fix Repair is absent from the generated prompt catalogue");
        for instruction in [
            "Do not merge or rebase the author's branch or stack",
            "Do not push or edit the pull request",
            "thirdshift owns CI watch and the Check re-run.",
            "After the final fix commit",
        ] {
            assert!(file.contents.contains(instruction), "missing {instruction}");
        }
    }

    #[test]
    fn prompts_page_claude_commands_preserve_attribution_settings_as_one_shell_argument() {
        for resume in [None, Some(SESSION_ID)] {
            let command = command(resume)
                .replace(PROMPT, "prompt")
                .replace(SESSION_ID, "session-id");
            let output = std::process::Command::new("bash")
                .args([
                    "-c",
                    &format!("claude() {{ printf '%s\\n' \"$@\"; }}; {command}"),
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let stdout = String::from_utf8(output.stdout).unwrap();
            let args: Vec<_> = stdout.lines().collect();
            let settings = args
                .windows(2)
                .find(|pair| pair[0] == "--settings")
                .expect("the documented command must pass attribution settings");
            let settings: serde_json::Value = serde_json::from_str(settings[1]).unwrap();
            assert_eq!(
                settings,
                serde_json::json!({"attribution": {"commit": "", "pr": ""}})
            );
        }
    }

    #[test]
    fn a_continuation_bug_prompt_names_the_merge_base_and_a_fresh_one_does_not() {
        let prompts = prompts();
        let text = |id: &str| {
            prompts
                .iter()
                .find(|prompt| prompt.id == id)
                .unwrap_or_else(|| panic!("missing {id}"))
                .text
                .clone()
        };
        let line = format!(
            "Merge base commit: `{}`.",
            prompt::SECURITY_REVIEW_MERGE_BASE
        );
        for id in ["prompt-bug-continuation", "prompt-bug-continuation-pr"] {
            let text = text(id);
            assert!(text.contains(&line), "{id}: {text}");
            assert!(text.contains("Reproduce at the merge base"), "{id}");
        }
        let fresh = text("prompt-bug-fresh");
        assert!(!fresh.contains("Merge base commit:"), "{fresh}");
    }

    #[test]
    fn spec_ticket_prompts_are_listed_on_the_prompts_page() {
        let prompts = prompts();
        for id in [
            "prompt-spec-ticket-fresh",
            "prompt-spec-ticket-continuation",
            "prompt-spec-ticket-continuation-pr",
            "prompt-spec-ticket-security-review",
            "prompt-spec-ticket-conflict-repair",
            "prompt-spec-ticket-review-repair",
            "prompt-spec-ticket-ci-fix-repair",
        ] {
            let prompt = prompts
                .iter()
                .find(|entry| entry.id == id)
                .unwrap_or_else(|| panic!("missing {id}"));
            assert!(
                prompt
                    .text
                    .contains("without calling `gh` or uploading attachments"),
                "{id}: {}",
                prompt.text
            );
        }
    }

    #[test]
    fn prompts_page_tracks_repair_skill_users() {
        for skill in ["thirdshift-verify-ui", "thirdshift-pr"] {
            let used_by = skill_used_by(skill);
            assert!(
                used_by.contains(FINISH.name),
                "{skill} misses Finish Repairs: {used_by}"
            );
        }
    }

    /// The golden-file test: the page carries the fragment as rendered now.
    /// The crates.io package leaves `site/` out, so it skips there.
    #[test]
    fn prompts_page_shows_what_the_binary_sends() {
        let site = Path::new(env!("CARGO_MANIFEST_DIR")).join("site");
        if !site.is_dir() {
            eprintln!(
                "skipping: no {} (the crates.io package leaves it out)",
                site.display()
            );
            return;
        }
        let page_path = site.join("prompts/index.html");
        let page = fs::read_to_string(&page_path)
            .unwrap_or_else(|error| panic!("could not read {}: {error}", page_path.display()));
        let begin = begin();
        let (before, rest) = page
            .split_once(&begin)
            .unwrap_or_else(|| panic!("{} has no line {begin}", page_path.display()));
        let (checked_in, after) = rest
            .split_once(END)
            .unwrap_or_else(|| panic!("{} has no line {END}", page_path.display()));
        let rendered = render();
        if updating() {
            fs::write(&page_path, format!("{before}{begin}{rendered}{END}{after}"))
                .unwrap_or_else(|error| panic!("could not write {}: {error}", page_path.display()));
            return;
        }
        assert!(
            checked_in == rendered,
            "{} is out of date with the prompts, the claude and codex arguments or the skills:\n{}\nRegenerate it with: {UPDATE}",
            page_path.display(),
            diff(checked_in, &rendered, before.lines().count() + 2),
        );
    }

    #[test]
    fn source_editing_sessions_prefer_available_structured_tools() {
        for prompt in prompts() {
            let edits_source = matches!(
                prompt.id,
                "prompt-fresh"
                    | "prompt-continuation"
                    | "prompt-continuation-pr"
                    | "prompt-spec-ticket-fresh"
                    | "prompt-spec-ticket-continuation"
                    | "prompt-spec-ticket-continuation-pr"
                    | "prompt-spec-ticket-security-review"
                    | "prompt-spec-ticket-conflict-repair"
                    | "prompt-spec-ticket-review-repair"
                    | "prompt-spec-ticket-ci-fix-repair"
                    | "prompt-bug-fresh"
                    | "prompt-bug-continuation"
                    | "prompt-bug-continuation-pr"
                    | "prompt-spec-review"
                    | "prompt-architecture-review"
                    | "prompt-security-review"
                    | "prompt-pull-request-security-review"
                    | "prompt-pull-request-ci-fix-repair"
                    | "prompt-fix-conflict-repair"
                    | "prompt-fix-ci-repair"
                    | "prompt-fix-review-repair"
                    | "prompt-conflict-repair"
                    | "prompt-foreign-conflict-repair"
                    | "prompt-review-repair"
                    | "prompt-ci-fix-repair"
                    | "prompt-ci-fix-repair-inherited"
                    | "prompt-process-step"
                    | "prompt-process-step-later"
                    | "prompt-process-step-issue"
                    | "prompt-pull-request-address"
            );
            for instruction in [
                "For source edits, prefer an available structured patch/edit tool",
                "(for example, `apply_patch` on Codex)",
                "intended context and changed regions explicit",
                "Normal language-specific code generation and narrowly justified scripts remain appropriate;",
            ] {
                assert_eq!(
                    prompt.text.contains(instruction),
                    edits_source,
                    "{}: {instruction}",
                    prompt.id,
                );
            }
        }
    }

    #[test]
    fn publishing_skills_show_security_fix_publishing_as_a_user() {
        let html = render();
        for name in ["thirdshift-to-spec", "thirdshift-to-tickets"] {
            let (_, card) = html
                .split_once(&format!("id=\"skill-{name}\""))
                .expect("the page lists the publishing skill");
            let (card, _) = card.split_once("</article>").unwrap();
            let (_, usage) = card
                .split_once("Used by ")
                .expect("the card names its users");
            let (usage, _) = usage.split_once("</p>").unwrap();
            assert!(usage.contains("Security fix publishing"), "{name}: {usage}");
            assert!(usage.contains("Architecture review"), "{name}: {usage}");
        }
    }

    #[test]
    fn prompts_page_shows_cloudflares_security_audit_and_its_mit_license() {
        let html = render();
        let (_, skill) = html
            .split_once("id=\"skill-thirdshift-security-audit\"")
            .expect("the page lists thirdshift-security-audit");
        let (skill, _) = skill.split_once("</article>").unwrap();
        assert!(skill.contains("Security run") && skill.contains("Security review"));
        assert!(skill.contains("MIT License"));
        assert!(skill.contains("Copyright (c) 2025-2026 Cloudflare, Inc."));
        assert!(skill.contains("https://github.com/cloudflare/security-audit-skill"));
        assert!(skill.contains("c1c8a8c1471069fb0e188eeaff69b8e8db6564a8"));
        assert!(html.contains("href=\"#file-thirdshift-security-audit-license\""));
    }

    /// The golden-file test for `prompts/`: a file for each prompt and the
    /// README.md, as rendered now, and no other. The crates.io package leaves
    /// `prompts/` out, so it skips there.
    #[test]
    fn prompt_files_show_what_the_binary_sends() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("prompts");
        if !dir.is_dir() {
            eprintln!(
                "skipping: no {} (the crates.io package leaves it out)",
                dir.display()
            );
            return;
        }
        let files = prompt_files();
        if updating() {
            write_prompt_files(&dir, &files);
            return;
        }
        let problems = check_prompt_files(&dir, &files);
        assert!(
            problems.is_empty(),
            "{}\nRegenerate them with: {UPDATE}",
            problems.join("\n"),
        );
    }

    /// What is wrong with the files in `dir`, compared with `files`: each
    /// file that differs or is missing, with a diff, and each stale one.
    fn check_prompt_files(dir: &Path, files: &[PromptFile]) -> Vec<String> {
        let mut problems = Vec::new();
        for file in files {
            let path = dir.join(&file.name);
            match fs::read_to_string(&path) {
                Ok(checked_in) if checked_in == file.contents => {}
                Ok(checked_in) => problems.push(format!(
                    "{} is out of date with the prompts:\n{}",
                    path.display(),
                    diff(&checked_in, &file.contents, 1),
                )),
                Err(error) if error.kind() == ErrorKind::NotFound => problems.push(format!(
                    "{} is missing:\n{}",
                    path.display(),
                    diff("", &file.contents, 1),
                )),
                Err(error) => panic!("could not read {}: {error}", path.display()),
            }
        }
        for path in stale_files(dir, files) {
            problems.push(format!("{} is stale: nothing generates it", path.display()));
        }
        problems
    }

    /// Writes `files` into `dir` and deletes the stale ones.
    fn write_prompt_files(dir: &Path, files: &[PromptFile]) {
        for file in files {
            let path = dir.join(&file.name);
            fs::write(&path, &file.contents)
                .unwrap_or_else(|error| panic!("could not write {}: {error}", path.display()));
        }
        for path in stale_files(dir, files) {
            let removed = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            removed.unwrap_or_else(|error| panic!("could not delete {}: {error}", path.display()));
        }
    }

    /// The entries in `dir` that none of `files` is named after.
    fn stale_files(dir: &Path, files: &[PromptFile]) -> Vec<PathBuf> {
        let entries = fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("could not read {}: {error}", dir.display()));
        let mut stale: Vec<_> = entries
            .map(|entry| {
                entry
                    .unwrap_or_else(|error| panic!("could not read {}: {error}", dir.display()))
                    .path()
            })
            .filter(|path| {
                !files
                    .iter()
                    .any(|file| path.file_name() == Some(OsStr::new(&file.name)))
            })
            .collect();
        stale.sort();
        stale
    }

    /// The lines of `old` and `new` that differ, as `-` and `+` lines by
    /// longest common subsequence, numbered as lines of `new` from `first`.
    fn diff(old: &str, new: &str, first: usize) -> String {
        let (old, new): (Vec<_>, Vec<_>) = (old.lines().collect(), new.lines().collect());
        // common[i][j]: the longest common subsequence of old[i..] and new[j..].
        let mut common = vec![vec![0usize; new.len() + 1]; old.len() + 1];
        for i in (0..old.len()).rev() {
            for j in (0..new.len()).rev() {
                common[i][j] = if old[i] == new[j] {
                    common[i + 1][j + 1] + 1
                } else {
                    common[i + 1][j].max(common[i][j + 1])
                };
            }
        }
        let (mut i, mut j, mut out) = (0, 0, String::new());
        while i < old.len() || j < new.len() {
            if i < old.len() && j < new.len() && old[i] == new[j] {
                (i, j) = (i + 1, j + 1);
            } else if j == new.len() || (i < old.len() && common[i + 1][j] >= common[i][j + 1]) {
                let _ = writeln!(out, "{:>5} - {}", first + j, old[i]);
                i += 1;
            } else {
                let _ = writeln!(out, "{:>5} + {}", first + j, new[j]);
                j += 1;
            }
        }
        out
    }

    #[test]
    fn diff_shows_only_the_changed_lines() {
        assert_eq!(
            diff("a\nb\nc\n", "a\nB\nc\nd\n", 1),
            "    2 - b\n    2 + B\n    4 + d\n"
        );
    }

    #[test]
    fn a_fence_is_longer_than_any_run_of_backticks_in_the_text() {
        assert_eq!(fence("no backticks"), "```");
        assert_eq!(fence("see `gh run view`"), "```");
        assert_eq!(fence("a block:\n```sh\nls\n```\n"), "````");
        assert_eq!(fence("``` then `````"), "``````");
    }

    #[test]
    fn a_prompt_file_carries_the_title_the_when_and_the_fenced_text() {
        let prompt = Prompt {
            id: "prompt-example",
            title: "Example",
            when: "When an example runs.",
            sender: Units(&[IMPLEMENT]),
            text: "Say ```hi```.\n".to_string(),
        };
        let markdown = markdown(&prompt);
        let (note, rest) = markdown.split_once("\n\n").unwrap();
        assert!(
            note.starts_with("<!-- Generated ") && note.contains(UPDATE),
            "{note}"
        );
        assert_eq!(
            rest,
            "# Example\n\nWhen an example runs.\n\n````\nSay ```hi```.\n````\n"
        );
    }

    #[test]
    fn the_prompts_readme_links_every_prompt_file_and_shows_both_command_lines() {
        let files = prompt_files();
        let readme = &files
            .iter()
            .find(|file| file.name == README)
            .expect("prompts/ has a README.md")
            .contents;
        assert!(
            readme.starts_with("<!-- Generated ") && readme.contains(UPDATE),
            "{readme}"
        );
        assert!(readme.contains("Session prompt"), "{readme}");
        assert!(readme.contains(&command(None)), "{readme}");
        assert!(readme.contains(&command(Some(SESSION_ID))), "{readme}");
        assert!(readme.contains("](../skills/)"), "{readme}");
        for prompt in prompts() {
            assert!(
                readme.contains(&format!("| {} | {} |", prompt.title, prompt.when)),
                "{readme}"
            );
        }
        let links: Vec<_> = readme
            .lines()
            .filter(|line| line.starts_with("| ") && line.contains("]("))
            .map(|line| {
                let (_, link) = line.rsplit_once("](").unwrap();
                link.trim_end_matches(" |").trim_end_matches(')')
            })
            .collect();
        let prompt_names: Vec<_> = files
            .iter()
            .map(|file| file.name.as_str())
            .filter(|name| *name != README)
            .collect();
        assert_eq!(links, prompt_names);
    }

    #[test]
    fn checking_prompts_names_each_missing_differing_and_stale_file() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path();
        fs::write(dir.join("same.md"), "same\n").unwrap();
        fs::write(dir.join("changed.md"), "old\n").unwrap();
        fs::write(dir.join("stray.md"), "stray\n").unwrap();
        fs::create_dir(dir.join("stray-dir")).unwrap();
        let file = |name: &str, contents: &str| PromptFile {
            name: name.to_string(),
            contents: contents.to_string(),
        };
        let files = [
            file("same.md", "same\n"),
            file("changed.md", "new\n"),
            file("missing.md", "missing\n"),
        ];
        let problems = check_prompt_files(dir, &files);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(
            problems[0].contains("changed.md")
                && problems[0].contains("    1 - old\n    1 + new\n")
        );
        assert!(problems[1].contains("missing.md") && problems[1].contains("    1 + missing\n"));
        assert!(problems[2].contains("stray-dir") && problems[2].contains("nothing generates"));
        assert!(problems[3].contains("stray.md") && problems[3].contains("nothing generates"));

        write_prompt_files(dir, &files);
        assert!(check_prompt_files(dir, &files).is_empty());
        assert!(!dir.join("stray.md").exists() && !dir.join("stray-dir").exists());
    }

    #[test]
    fn placeholders_are_highlighted_and_fixed_text_is_escaped() {
        assert_eq!(
            highlighted("Push <branch>; see `gh run view <run-id>` & <n>"),
            r##"Push <mark class="ph">&lt;branch&gt;</mark>; see `gh run view &lt;run-id&gt;` &amp; <mark class="ph">&lt;n&gt;</mark>"##
        );
    }
}
