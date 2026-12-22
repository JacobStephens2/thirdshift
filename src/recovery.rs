//! Deterministic facts about unfinished work, shared by every ending renderer.

use std::path::PathBuf;

use chrono::SecondsFormat;

use crate::harness::Harness;
use crate::harness::interpretation::SessionFailure;

// Shared by rendering and child Run accounting: one owner for the line protocol.
const STOPPED: &str = "Stopped at: ";
const PROGRESS: &str = "Progress: ";
const PRESERVED: &str = "Preserved: ";
const BEFORE_RETRYING: &str = "Before retrying: ";
const RECOVERY: &str = "Recovery: ";
const SECURITY_REVIEW: &str = "Security review will use ";
const LAUNCH: &str = "Run from the Launch directory ";
const CONTINUING: &str = "Continuing reuses ";
const RETRY: &str = "Retry starts work ";
const RETAINED_WORK: &str = "Retained work: ";
const LOCAL_WORK: &str = "work may exist only locally on ";

/// The lifecycle operation underway when a Run stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Implementation,
    Tickets,
    SpecReview,
    SecurityReview,
    Push,
    PullRequest,
    Repair,
    Ci,
    SelfMerge,
    BaseFix,
}

impl Stage {
    /// The Command record stage this one reports in, as the Delivery's stage
    /// table records it; a Base fix wait has none of its own.
    pub fn recorded(self) -> Option<crate::logs::Stage> {
        use crate::logs::Stage as Recorded;
        match self {
            Self::Implementation => Some(Recorded::Implement),
            Self::Tickets => Some(Recorded::Tickets),
            Self::SpecReview => Some(Recorded::SpecReview),
            Self::SecurityReview => Some(Recorded::SecurityReview),
            Self::Push | Self::PullRequest => Some(Recorded::PullRequest),
            Self::Repair => Some(Recorded::Repair),
            Self::Ci => Some(Recorded::CiWatch),
            Self::SelfMerge => Some(Recorded::SelfMerge),
            Self::BaseFix => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Implementation => "Implementation",
            Self::Tickets => "Ticket execution",
            Self::SpecReview => "Spec review",
            Self::SecurityReview => "Security review",
            Self::Push => "Push",
            Self::PullRequest => "Pull request readiness",
            Self::Repair => "Repair",
            Self::Ci => "CI watching",
            Self::SelfMerge => "Self-merge",
            Self::BaseFix => "Base fix",
        }
    }
}

/// The preservation operation's result, never inferred from agent prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preservation {
    Remote,
    Local,
    None,
}

/// Where a preserve attempt left the work. A push that fails is local, and
/// `report` receives the failed-ticket-run line.
pub fn preservation_of(
    result: Result<crate::worktree::Preserved, anyhow::Error>,
    report: impl FnOnce(String),
) -> Preservation {
    match result {
        Ok(crate::worktree::Preserved::Pushed) => Preservation::Remote,
        Ok(crate::worktree::Preserved::NoChanges) => Preservation::None,
        Err(problem) => {
            report(format!(
                "could not push the failed ticket run's work, so it may exist only locally: {problem:#}"
            ));
            Preservation::Local
        }
    }
}

/// Public command context, filled after Base branch and effective asks settle.
#[derive(Debug, PartialEq, Eq)]
pub struct Continuation {
    pub command: String,
    pub launch: PathBuf,
    pub base: String,
    pub branch: String,
}

/// Closed/total Tickets from the last lifecycle graph, as the Ticket board
/// reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TicketProgress {
    pub landed: usize,
    pub total: usize,
}

/// The facts each layer of a Failed run adds, from the Delivery up to the
/// Run's end; the rules for how each fact changes the lines live here.
#[derive(Debug, PartialEq, Eq)]
pub struct Recovery {
    stage: Stage,
    preservation: Preservation,
    worktree: Option<PathBuf>,
    /// Ticket progress, and whether the Spec review completed,
    /// independently of any later delivery failure.
    tickets: Option<(TicketProgress, bool)>,
    continuation: Option<Continuation>,
    security_review_harness: Option<Harness>,
    /// Factory-reported retention facts from child Runs, including their paths.
    local_child_work: Vec<String>,
    /// The Spec PR changed under the Spec run, so no command resumes it.
    spec_pr_changed: bool,
    fix_run: bool,
    /// The host ran out of disk space, which retrying needs freed first.
    out_of_disk: bool,
    /// The head origin's Issue branch was last confirmed to match the local
    /// work at during the Command, and when, for work kept only locally.
    origin_match: Option<crate::git::OriginMatch>,
}

impl Recovery {
    pub fn new(stage: Stage, preservation: Preservation) -> Self {
        Self {
            stage,
            preservation,
            worktree: None,
            tickets: None,
            continuation: None,
            security_review_harness: None,
            local_child_work: Vec::new(),
            spec_pr_changed: false,
            fix_run: false,
            out_of_disk: false,
            origin_match: None,
        }
    }

    /// The stage its `Stopped at:` line reports, which the Command record keeps.
    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// Record `path` as the worktree that holds work preserved only locally.
    pub fn record_worktree(&mut self, path: PathBuf) {
        self.worktree = Some(path);
    }

    /// Add Ticket `progress`; the final review is complete only past the
    /// Ticket and Spec review stages, and only if `all_accounted`: every
    /// Ticket was accounted for.
    pub fn add_tickets(&mut self, progress: TicketProgress, all_accounted: bool) {
        let reviewed = !matches!(self.stage, Stage::Tickets | Stage::SpecReview) && all_accounted;
        self.tickets = Some((progress, reviewed));
    }

    /// Add the public command `context` that continues or retries the Run.
    /// A **Continuation**, whose Issue branch was already on origin,
    /// `on_origin`, keeps that work there even when nothing more was preserved.
    pub fn add_command_context(&mut self, context: Continuation, on_origin: bool) {
        if self.preservation == Preservation::None && on_origin {
            self.preservation = Preservation::Remote;
        }
        self.origin_match = crate::git::last_origin_match(&context.branch);
        self.continuation = Some(context);
    }

    pub(crate) fn for_fix_run(&mut self) {
        self.fix_run = true;
    }

    /// Add child Runs' retained `work`, after any already added.
    pub fn add_child_work(&mut self, work: impl IntoIterator<Item = String>) {
        self.local_child_work.extend(work);
    }

    /// The Spec PR was closed, merged or retargeted under the Spec run: no
    /// Recovery command resumes its Spec branch.
    pub fn add_spec_pr_changed(&mut self) {
        self.spec_pr_changed = true;
    }

    /// The host ran out of disk space: free some before retrying.
    pub fn add_out_of_disk(&mut self) {
        self.out_of_disk = true;
    }

    /// The Security review's Harness when `security.harness` chose one
    /// different from the Run's; the Recovery command still names the Run's.
    pub fn add_security_review_harness(&mut self, harness: Harness) {
        self.security_review_harness = Some(harness);
    }

    /// Literal lines shared by terminal, Activity and Run notification output.
    /// The safe continuation or retry offered by this Recovery, if any.
    pub(crate) fn command(&self) -> Option<&str> {
        self.continuation
            .as_ref()
            .filter(|_| !self.spec_pr_changed)
            .map(|context| context.command.as_str())
    }

    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!("{STOPPED}{}", self.stage.name())];
        if let Some((TicketProgress { landed, total }, reviewed)) = self.tickets {
            let review = if reviewed { "complete" } else { "incomplete" };
            lines.push(format!(
                "{PROGRESS}{landed}/{total} Tickets landed; final review {review}"
            ));
        }
        if self.out_of_disk {
            lines.push(format!(
                "{BEFORE_RETRYING}{}",
                crate::failed_run::OUT_OF_DISK
            ));
        }
        let Some(context) = &self.continuation else {
            return lines;
        };
        lines.push(match self.preservation {
            Preservation::Remote => format!("{PRESERVED}remotely on {}", context.branch),
            Preservation::Local => format!(
                "{PRESERVED}{LOCAL_WORK}{} at {}; push was not confirmed{}",
                context.branch,
                self.worktree
                    .as_deref()
                    .unwrap_or(&context.launch)
                    .display(),
                self.last_match()
            ),
            Preservation::None => format!("{PRESERVED}no work preserved"),
        });
        lines.extend(
            self.local_child_work
                .iter()
                .map(|line| format!("{RETAINED_WORK}{line}")),
        );
        if self.preservation == Preservation::Local || !self.local_child_work.is_empty() {
            lines.push(format!("{BEFORE_RETRYING}inspect and publish the retained work, reconcile with origin without forcing, then free the Issue branch and Worktree acquisition path. Do not discard local work."));
        }
        if self.spec_pr_changed {
            lines.push(format!("{BEFORE_RETRYING}the Spec PR changed under the Spec run, so no Recovery command resumes {} into {}. Decide the Spec's Base branch and Spec branch before starting it again.", context.branch, context.base));
            return lines;
        }
        lines.push(format!("{RECOVERY}{}", context.command));
        if self.fix_run {
            lines.push(format!("{LAUNCH}{} or another clone passing Origin match. The Fix run uses the pull request's Base branch {} and continues its Repair loop.", context.launch.display(), context.base));
            return lines;
        }
        if let Some(harness) = self.security_review_harness {
            lines.push(format!(
                "{SECURITY_REVIEW}{}, chosen by security.harness in the User config.",
                harness.name()
            ));
        }
        lines.push(format!(
            "{LAUNCH}{} with Base branch {} checked out (the command cannot encode the Base branch). Retry when the failure's cause is resolved.",
            context.launch.display(), context.base
        ));
        if self.preservation != Preservation::None {
            lines.push(format!("{CONTINUING}the preserved branch and PR and skips completed Tickets. This starts a new Continuation, not the interrupted agent conversation; review and merge/CI repairs may still be needed."));
        } else {
            lines.push(format!(
                "{RETRY}on the original Issue URL; there is no preserved work to continue."
            ));
        }
        lines
    }

    /// When the published head on origin was last confirmed to match the
    /// local work, as a clause after the unconfirmed push, if it ever was.
    fn last_match(&self) -> String {
        self.origin_match
            .as_ref()
            .map(|matched| {
                format!(
                    "; origin last matched the local work at {} ({})",
                    matched.at.to_rfc3339_opts(SecondsFormat::Secs, true),
                    crate::ci::short(&matched.head)
                )
            })
            .unwrap_or_default()
    }

    /// Read only factory-owned retention facts, including those passed through
    /// a Ticket from its Base fix. Agent output never enters this protocol.
    pub fn local_work(line: &str) -> Option<&str> {
        let line = line.strip_prefix(RETAINED_WORK).unwrap_or(line);
        line.strip_prefix(PRESERVED)
            .is_some_and(|value| value.starts_with(LOCAL_WORK))
            .then_some(line)
    }

    /// The Recovery comment for the issue a Run left `agent-failed`, for the
    /// Day shift reading GitHub: the cause, where it stopped, what was
    /// preserved and the machine, without local paths or the continue
    /// command. See [`comment`].
    pub fn comment(&self, cause: &str, pr_url: Option<&str>, machine: Option<&str>) -> String {
        let mut facts = vec![format!("{STOPPED}{}", self.stage.name())];
        if let Some((TicketProgress { landed, total }, reviewed)) = self.tickets {
            let review = if reviewed { "complete" } else { "incomplete" };
            facts.push(format!(
                "{PROGRESS}{landed}/{total} Tickets landed; final review {review}"
            ));
        }
        let branch = self.continuation.as_ref().map(|context| &context.branch);
        let on = machine.unwrap_or("the machine that ran it");
        let mut preserved = match (self.preservation, branch) {
            (Preservation::Remote, Some(branch)) => format!("Issue branch `{branch}` on origin"),
            (Preservation::Local, Some(branch)) => format!(
                "Issue branch `{branch}` may exist only locally on {on}; its push was not confirmed{}",
                self.last_match()
            ),
            (Preservation::None, Some(_)) | (_, None) => "no work".to_string(),
        };
        if let Some(pr_url) = pr_url {
            preserved += &format!(", with pull request {pr_url}");
        }
        if !self.local_child_work.is_empty() {
            preserved += &format!("; some child work may exist only locally on {on}");
        }
        facts.push(format!("{PRESERVED}{preserved}"));
        let retry = if self.spec_pr_changed {
            "The Spec PR changed under the Spec run: decide the Spec's Base branch and Spec branch \
             before putting `ready-for-agent` back to retry."
        } else {
            RETRY_BY_LABEL
        };
        render(cause, facts, machine, retry)
    }

    pub fn is_line(line: &str) -> bool {
        [
            STOPPED,
            PROGRESS,
            PRESERVED,
            BEFORE_RETRYING,
            RECOVERY,
            SECURITY_REVIEW,
            LAUNCH,
            CONTINUING,
            RETRY,
            RETAINED_WORK,
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
    }
}

/// How the Day shift retries a failed Run from GitHub.
const RETRY_BY_LABEL: &str = "Put `ready-for-agent` back to retry.";

/// Where a Run that failed with no [`Recovery`] stopped: before its work began.
const BEFORE_WORK: &str = "Start, before any work began";

/// The Recovery comment for a Run that failed with `cause` on the Issue
/// branch `branch`, if known: [`Recovery::comment`] when it has a
/// `recovery`, else, since it stopped before its work began, one naming only
/// the Issue branch and its pull request `pr_url` as preserved, if there are
/// any.
pub fn comment(
    recovery: Option<&Recovery>,
    branch: Option<&str>,
    cause: &str,
    pr_url: Option<&str>,
    machine: Option<&str>,
) -> String {
    if let Some(recovery) = recovery {
        return recovery.comment(cause, pr_url, machine);
    }
    let preserved = match (branch, pr_url) {
        (Some(branch), Some(pr_url)) => {
            format!("Issue branch `{branch}`, with pull request {pr_url}")
        }
        (Some(branch), None) => format!("Issue branch `{branch}`, if it reached origin"),
        (None, Some(pr_url)) => format!("pull request {pr_url}"),
        (None, None) => "no work".to_string(),
    };
    let facts = vec![
        format!("{STOPPED}{BEFORE_WORK}"),
        format!("{PRESERVED}{preserved}"),
    ];
    render(cause, facts, machine, RETRY_BY_LABEL)
}

/// `error` as a Recovery comment's cause, built only from factory-owned
/// facts: a failed session's Harness diagnostic, and a Spec run's failed
/// Ticket's relayed cause, are left out, since a session's agent can write
/// them.
pub fn cause(error: &anyhow::Error) -> String {
    error
        .chain()
        .map(|layer| {
            if let Some(failure) = layer.downcast_ref::<SessionFailure>() {
                failure.without_diagnostic()
            } else if let Some(not_done) = layer.downcast_ref::<crate::spec_run::TicketsNotDone>() {
                not_done.in_public()
            } else {
                layer.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(": ")
}

/// The comment's text: the attribution line, `cause` with local paths taken
/// out, `facts` and the `machine`, then `retry`, how to retry.
fn render(cause: &str, facts: Vec<String>, machine: Option<&str>, retry: &str) -> String {
    let cause = without_local_paths(&cause.split_whitespace().collect::<Vec<_>>().join(" "));
    let mut text = format!(
        "{}\n\nthirdshift's Run on this issue failed, so it waits for the Day shift.\n\n\
         - Cause: {cause}\n",
        crate::github::GENERATED
    );
    for fact in facts {
        text += &format!("- {fact}\n");
    }
    text += &format!("- Machine: {}\n\n{retry}\n", machine.unwrap_or("unknown"));
    text
}

/// `text` with each absolute or home-relative local path in a word replaced
/// by `<local path>`: one opening the word, past any opening quote or
/// bracket, or following `=` or a `:` that does not start `://`, as in
/// `--git-dir=/home/u/x` or `path:/home/u/x`. The path runs to the word's
/// end, less closing punctuation, which is kept. A URL is not a local path.
fn without_local_paths(text: &str) -> String {
    text.split(' ')
        .map(|word| {
            let Some(start) = local_path_start(word) else {
                return word.to_string();
            };
            let rest = &word[start..];
            let path = rest.trim_end_matches([')', ']', '\'', '"', '`', ',', '.', ';', ':']);
            format!("{}<local path>{}", &word[..start], &rest[path.len()..])
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Where the first local path in `word` starts, if it has one.
fn local_path_start(word: &str) -> Option<usize> {
    word.char_indices().find_map(|(at, _)| {
        let rest = &word[at..];
        if !(rest.starts_with('/') || rest.starts_with("~/")) {
            return None;
        }
        let before = word[..at].chars().next_back();
        let opens = match before {
            None => true,
            Some('(' | '[' | '\'' | '"' | '`' | '=') => true,
            Some(':') => !rest.starts_with("//"),
            Some(_) => false,
        };
        opens.then_some(at)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> Continuation {
        Continuation {
            command: "thirdshift https://github.com/acme/widgets/issues/21".into(),
            launch: "/launch".into(),
            base: "main".into(),
            branch: "issue-21".into(),
        }
    }

    fn preserved(recovery: &Recovery) -> String {
        recovery
            .lines()
            .into_iter()
            .find(|line| line.starts_with(PRESERVED))
            .expect("no Preserved line")
    }

    fn has(recovery: &Recovery, prefix: &str) -> bool {
        recovery.lines().iter().any(|line| line.starts_with(prefix))
    }

    #[test]
    fn a_continuation_with_nothing_pushed_reads_preserved_remotely() {
        let mut recovery = Recovery::new(Stage::Implementation, Preservation::None);
        recovery.add_command_context(context(), true);
        assert_eq!(preserved(&recovery), "Preserved: remotely on issue-21");
        assert!(has(&recovery, CONTINUING));
        assert!(!has(&recovery, RETRY));
    }

    #[test]
    fn a_spec_pr_changed_under_the_spec_run_leaves_out_every_command_line() {
        let mut recovery = Recovery::new(Stage::Tickets, Preservation::Remote);
        recovery.add_command_context(context(), true);
        recovery.add_spec_pr_changed();
        assert_eq!(preserved(&recovery), "Preserved: remotely on issue-21");
        assert!(has(&recovery, BEFORE_RETRYING));
        for command in [RECOVERY, LAUNCH, CONTINUING, RETRY] {
            assert!(!has(&recovery, command), "{command}");
        }
    }

    #[test]
    fn a_fresh_run_with_nothing_pushed_reads_no_work_preserved() {
        let mut recovery = Recovery::new(Stage::Implementation, Preservation::None);
        recovery.add_command_context(context(), false);
        assert_eq!(preserved(&recovery), "Preserved: no work preserved");
        assert!(has(&recovery, RETRY));
        assert!(!has(&recovery, CONTINUING));
    }

    #[test]
    fn the_final_review_is_complete_only_past_the_spec_review_with_every_ticket_accounted() {
        let progress = TicketProgress {
            landed: 3,
            total: 3,
        };
        for (stage, all_accounted, review) in [
            (Stage::Tickets, true, "incomplete"),
            (Stage::SpecReview, true, "incomplete"),
            (Stage::Push, false, "incomplete"),
            (Stage::Push, true, "complete"),
            (Stage::Ci, true, "complete"),
        ] {
            let mut recovery = Recovery::new(stage, Preservation::Remote);
            recovery.add_tickets(progress, all_accounted);
            assert_eq!(
                recovery.lines()[1],
                format!("Progress: 3/3 Tickets landed; final review {review}"),
                "{stage:?}, all accounted: {all_accounted}"
            );
        }
    }

    #[test]
    fn retained_work_from_two_layers_is_kept_in_order() {
        let mut recovery = Recovery::new(Stage::Ci, Preservation::Remote);
        recovery.add_command_context(context(), false);
        recovery.add_child_work(["Ticket #22 kept at /kept/22".to_string()]);
        recovery.add_child_work(["Base fix #30 kept at /kept/30".to_string()]);
        let lines = recovery.lines();
        let retained: Vec<_> = lines
            .iter()
            .filter(|line| line.starts_with(RETAINED_WORK))
            .collect();
        assert_eq!(
            retained,
            [
                "Retained work: Ticket #22 kept at /kept/22",
                "Retained work: Base fix #30 kept at /kept/30"
            ]
        );
        assert!(has(&recovery, BEFORE_RETRYING));
    }

    #[test]
    fn local_preservation_names_the_recorded_worktree_or_else_the_launch_directory() {
        let mut recovery = Recovery::new(Stage::Push, Preservation::Local);
        recovery.add_command_context(context(), false);
        assert_eq!(
            preserved(&recovery),
            "Preserved: work may exist only locally on issue-21 at /launch; push was not confirmed"
        );
        recovery.record_worktree("/worktrees/issue-21".into());
        assert_eq!(
            preserved(&recovery),
            "Preserved: work may exist only locally on issue-21 at /worktrees/issue-21; push was not confirmed"
        );
        assert!(has(&recovery, BEFORE_RETRYING));
    }

    #[test]
    fn local_preservation_says_when_origin_last_matched_the_local_work() {
        let head = "0123456789abcdef0123456789abcdef01234567";
        crate::git::origin_matched("issue-2606-matched", head);
        let at = crate::git::last_origin_match("issue-2606-matched")
            .unwrap()
            .at;
        let mut recovery = Recovery::new(Stage::Ci, Preservation::Local);
        recovery.add_command_context(
            Continuation {
                branch: "issue-2606-matched".into(),
                ..context()
            },
            true,
        );
        let at = at.to_rfc3339_opts(SecondsFormat::Secs, true);
        assert_eq!(
            preserved(&recovery),
            format!(
                "Preserved: work may exist only locally on issue-2606-matched at /launch; push \
                 was not confirmed; origin last matched the local work at {at} (0123456)"
            )
        );
        assert!(
            recovery
                .comment("GitHub could not be reached", None, Some("night-host"))
                .contains(&format!(
                    "its push was not confirmed; origin last matched the local work at {at} \
                     (0123456)"
                )),
            "{}",
            recovery.comment("GitHub could not be reached", None, Some("night-host"))
        );
    }

    #[test]
    fn the_comment_names_the_cause_stop_preserved_branch_and_pull_request_machine_and_retry() {
        let mut recovery = Recovery::new(Stage::Ci, Preservation::Remote);
        recovery.add_command_context(context(), false);
        assert_eq!(
            recovery.comment(
                "CI failed",
                Some("https://github.com/acme/widgets/pull/3"),
                Some("night-host")
            ),
            "This comment was generated by AI.\n\n\
             thirdshift's Run on this issue failed, so it waits for the Day shift.\n\n\
             - Cause: CI failed\n\
             - Stopped at: CI watching\n\
             - Preserved: Issue branch `issue-21` on origin, with pull request \
             https://github.com/acme/widgets/pull/3\n\
             - Machine: night-host\n\n\
             Put `ready-for-agent` back to retry.\n"
        );
    }

    #[test]
    fn the_comment_leaves_out_local_paths_and_the_continue_command() {
        let mut recovery = Recovery::new(Stage::Push, Preservation::Local);
        recovery.add_command_context(context(), false);
        recovery.record_worktree("/worktrees/issue-21".into());
        recovery.add_child_work(["Ticket #22 kept at /kept/22".to_string()]);
        let comment = recovery.comment(
            "could not push (/worktrees/issue-21): see ~/.thirdshift/logs/a.jsonl,\nthen retry",
            None,
            Some("night-host"),
        );
        for local in [
            "/worktrees",
            "/kept",
            "~/",
            "/launch",
            "thirdshift https://",
        ] {
            assert!(!comment.contains(local), "{local}: {comment}");
        }
        assert!(
            comment
                .contains("- Cause: could not push (<local path>): see <local path>, then retry\n"),
            "{comment}"
        );
        assert!(
            comment.contains(
                "- Preserved: Issue branch `issue-21` may exist only locally on night-host; its \
                 push was not confirmed; some child work may exist only locally on night-host\n"
            ),
            "{comment}"
        );
    }

    #[test]
    fn a_comment_without_a_recovery_names_the_branch_and_pull_request_it_has() {
        let comment = comment(
            None,
            Some("issue-21"),
            "could not create the worktree",
            Some("https://github.com/acme/widgets/pull/3"),
            None,
        );
        assert!(
            comment.contains(
                "- Preserved: Issue branch `issue-21`, with pull request \
                 https://github.com/acme/widgets/pull/3\n- Machine: unknown\n"
            ),
            "{comment}"
        );
        assert!(
            comment.contains("- Stopped at: Start, before any work began\n"),
            "{comment}"
        );
    }

    #[test]
    fn a_comment_without_a_recovery_still_says_where_the_run_stopped() {
        let comment = comment(
            None,
            Some("issue-21"),
            "could not create the worktree",
            None,
            None,
        );
        assert!(comment.contains("- Stopped at: "), "{comment}");
    }

    #[test]
    fn a_comment_after_the_spec_pr_changed_says_to_decide_before_retrying() {
        let mut recovery = Recovery::new(Stage::Tickets, Preservation::Remote);
        recovery.add_command_context(context(), false);
        recovery.add_spec_pr_changed();
        let comment = recovery.comment("Spec PR closed", None, Some("night-host"));
        assert!(comment.contains("Spec PR changed"), "{comment}");
    }

    #[test]
    fn the_comment_scrubs_a_path_joined_by_an_equals_sign() {
        let comment = comment(
            None,
            None,
            "git --git-dir=/home/u/repo/.git failed",
            None,
            None,
        );
        assert!(!comment.contains("/home/u"), "{comment}");
    }

    #[test]
    fn the_comment_scrubs_a_path_after_a_colon_but_keeps_urls() {
        let comment = comment(
            None,
            None,
            "path:/home/u/x, see https://github.com/acme/widgets/pull/3",
            None,
            None,
        );
        assert!(
            comment.contains(
                "- Cause: path:<local path>, see https://github.com/acme/widgets/pull/3\n"
            ),
            "{comment}"
        );
    }
}
