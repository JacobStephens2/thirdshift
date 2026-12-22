//! The Run notification: saved beside the Command log when a Run, a Spec
//! run, a Pass or a Process ends, unless the Pass or Process was skipped,
//! and optionally emailed through the same checks and the same send as `email-test`.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::config::EmailSettings;
use crate::email::Resend;
use crate::github::GitHub;
use crate::harness::interpretation::event::ErrorKind;
use crate::harness::{Choice, Harness};
use crate::host;
use crate::issue::{IssueUrl, Repo};
use crate::launch;
use crate::logs;
use crate::progress;
use crate::review::PullRequestUrl;
use crate::run::ReviewHold;
use crate::run_ending::Account;

/// Whether a Run or a Pass emails its Run notification, by its command or,
/// without `email`, `email-unless-merged` or `no-email`, by the User config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationAsk {
    /// Send one, to this address, else to `email.to`.
    Send(Option<String>),
    /// Send one as [`NotificationAsk::Send`] does, unless the command ended
    /// merged: then save it without emailing it.
    SendUnlessMerged(Option<String>),
    /// Save it without emailing it.
    Skip,
}

/// What a Run notification is about, as a command starts.
pub enum About<'a> {
    /// A Run or a Spec run on this issue.
    Issue(&'a IssueUrl),
    /// An Architect run, from the Launch directory.
    ArchitectRun,
    /// A Pickup run, which is about the issue it takes, once it takes one.
    PickupRun,
    /// A Security run, from the Launch directory.
    SecurityRun,
    ScoringRun,
    StewardTick,
    ReviewRun,
    FixRun,
    ReleaseRun,
    TriageRun,
    /// A Custom process, named by its file, from the Launch directory.
    Process {
        name: &'a str,
    },
}

impl About<'_> {
    /// The repository whose Run notification defaults apply. A Pickup run
    /// knows its repository before it selects an issue or checks its gates.
    fn repo(&self) -> Option<Repo> {
        match self {
            About::Issue(issue) => Some(issue.repo()),
            About::ArchitectRun
            | About::PickupRun
            | About::SecurityRun
            | About::TriageRun
            | About::Process { .. } => launch::repo().ok(),
            About::ScoringRun | About::StewardTick => None,
            About::ReviewRun => launch::repo().ok(),
            About::FixRun => launch::repo().ok(),
            About::ReleaseRun => launch::repo().ok(),
        }
    }
}

/// What a Run notification's subject names.
enum Subject {
    /// The issue a Run or a Spec run is on, with its title if it is known:
    /// as GitHub gave it when the Run started, or as the Pickup run that
    /// took the issue listed it.
    Issue {
        issue: IssueUrl,
        title: Option<String>,
        picked_up: bool,
        is_spec: bool,
    },
    /// An Architect run, with the repository the Launch directory's `origin`
    /// names, if it names one.
    ArchitectRun(Option<Repo>),
    /// A Security run, with its repository if origin names one.
    SecurityRun(Option<Repo>),
    ScoringRun,
    StewardTick,
    ReviewRun(Option<Repo>),
    FixRun(Option<Repo>),
    ReleaseRun(Option<Repo>),
    TriageRun(Option<Repo>),
    /// A Pass whose notification subject has not been established yet.
    Pending,
    /// A Custom process, with the repository the Launch directory's `origin`
    /// names, if it names one.
    Process {
        name: String,
        repo: Option<Repo>,
    },
}

impl Subject {
    /// The Command a notification about an Architect or Security run is
    /// about, by name, with its repository if known.
    fn command(&self) -> Option<(String, Option<&Repo>)> {
        match self {
            Subject::ArchitectRun(repo) => Some(("Architect run".into(), repo.as_ref())),
            Subject::SecurityRun(repo) => Some(("Security run".into(), repo.as_ref())),
            Subject::ScoringRun => Some(("Scoring run".into(), None)),
            Subject::StewardTick => Some(("Steward tick".into(), None)),
            Subject::ReviewRun(repo) => Some(("Review run".into(), repo.as_ref())),
            Subject::FixRun(repo) => Some(("Fix run".into(), repo.as_ref())),
            Subject::ReleaseRun(repo) => Some(("Release run".into(), repo.as_ref())),
            Subject::TriageRun(repo) => Some(("Triage run".into(), repo.as_ref())),
            Subject::Process { name, repo } => Some((format!("Process {name}"), repo.as_ref())),
            Subject::Issue { .. } | Subject::Pending => None,
        }
    }
}

/// Input identity captured before sessions, independently of the owning Command.
struct CapturedInput {
    label: &'static str,
    url: String,
    number: u64,
    title: Option<String>,
}

/// A Run notification waiting for its command to end, with email checked
/// when requested.
pub struct RunNotification {
    resend: Option<Resend>,
    /// Whether the email is left unsent when the command ended merged.
    unless_merged: bool,
    started: Instant,
    started_at: chrono::DateTime<chrono::Utc>,
    subject: Subject,
    input: Option<CapturedInput>,
    /// The command's configured Harness, Model and Effort, once known.
    configured: Option<Choice>,
    /// Whether the User config asks every Command for an email, so a
    /// Steward tick that fails sends one as any failed Command would.
    every_command_emailed: bool,
}

impl RunNotification {
    /// The Run notification for a command about `about` starting now. If
    /// `ask` requests email, checks it before any work, as `email-test` does:
    /// an address is known and a Resend API key is found. Reads a Run's
    /// issue title and kind now, while someone
    /// may be watching, rather than after the Run, when a hung `gh` could
    /// keep the notification from ever going; and an Architect run's
    /// repository.
    pub fn new(ask: NotificationAsk, settings: &EmailSettings, about: About) -> Result<Self> {
        let started = Instant::now();
        let started_at = chrono::Utc::now();
        let repo = about.repo();
        let unless_merged = matches!(ask, NotificationAsk::SendUnlessMerged(_));
        let resend = match ask {
            NotificationAsk::Send(to) | NotificationAsk::SendUnlessMerged(to) => {
                let to = to.or_else(|| repo.as_ref().and_then(|repo| settings.to_for_repo(repo)));
                Some(Resend::new(to, settings)?)
            }
            NotificationAsk::Skip => None,
        };
        let subject = match about {
            About::Issue(issue) => Subject::Issue {
                issue: issue.clone(),
                picked_up: false,
                // Keep the kind even if launch or Harness preflight fails.
                // A failed read leaves the Run's own preflight to report why.
                is_spec: GitHub::new()
                    .tickets(issue)
                    .is_ok_and(|tickets| !tickets.is_empty()),
                // Left out of the subject if GitHub can't be asked; the Run's
                // own preflight reports why.
                title: GitHub::new().issue_title(issue).ok(),
            },
            // Left out of the subject if origin names none; the Architect
            // run's own preflight reports why.
            About::ArchitectRun => Subject::ArchitectRun(repo),
            About::PickupRun => Subject::Pending,
            About::SecurityRun => Subject::SecurityRun(repo),
            About::ScoringRun => Subject::ScoringRun,
            About::StewardTick => Subject::StewardTick,
            About::ReviewRun => Subject::ReviewRun(repo),
            About::FixRun => Subject::FixRun(repo),
            About::ReleaseRun => Subject::ReleaseRun(repo),
            About::TriageRun => Subject::TriageRun(repo),
            // Input is captured after the Process resolves it.
            About::Process { name } => Subject::Process {
                name: name.to_string(),
                repo,
            },
        };
        Ok(RunNotification {
            resend,
            unless_merged,
            started,
            started_at,
            subject,
            input: None,
            configured: None,
            every_command_emailed: settings.every_command_emailed(),
        })
    }

    /// Take note that the Pickup run took `issue`, titled `title`, as its
    /// search listed it. Its notification keeps the issue subject and names
    /// the Pickup run and the kind of run it dispatched in the body.
    pub fn took(&mut self, issue: &IssueUrl, title: String, is_spec: bool) {
        self.subject = Subject::Issue {
            issue: issue.clone(),
            title: Some(title),
            picked_up: true,
            is_spec,
        };
    }

    /// Capture a Custom process's issue before its Steps, keeping its Command name.
    /// A failed title read leaves the existing command subject intact.
    pub fn issue(&mut self, issue: &IssueUrl) {
        self.input = Some(CapturedInput {
            label: "Issue",
            url: issue.url.clone(),
            number: issue.number,
            title: GitHub::new().issue_title(issue).ok(),
        });
    }

    /// Reuse a Review or Fix snapshot; notification completion never reads GitHub.
    pub fn pull_request(&mut self, pr: &PullRequestUrl, title: &str) {
        self.input = Some(CapturedInput {
            label: "Pull request",
            url: pr.url.clone(),
            number: pr.issue.number,
            title: Some(title.to_string()),
        });
    }

    /// Name the configured Harness, Model and Effort without claiming
    /// that the Harness confirmed which Model executed.
    pub fn built_with(&mut self, harness: &Choice) {
        self.configured = Some(harness.clone());
    }

    /// Save the one notification for the command that ended as `account`
    /// tells, and email it if asked, unless asked only for a command that
    /// did not end merged and it merged with nothing waiting. A Pickup run that took no issue has
    /// nothing to tell, as a skipped pass, which has no account, does not
    /// either. A failed write or send is only a warning: it never changes
    /// the command's outcome.
    pub fn finish(self, account: &Account) {
        self.finish_with_additional_holds(account, []);
    }

    /// A Custom process can leave held deliveries alongside its own result.
    pub(crate) fn finish_with_additional_holds<'a>(
        self,
        account: &Account,
        holds: impl IntoIterator<Item = (&'a str, &'a ReviewHold)>,
    ) {
        let Some(subject) = subject_line(&self.subject, self.input.as_ref(), account.outcome)
        else {
            return;
        };
        let host = host::name();
        let subject = match account.steward {
            Some(steward) if steward.tells_the_day_shift() => {
                steward.subject(host.as_deref().unwrap_or("unknown host"))
            }
            _ => subject,
        };
        let command_log = logs::command_log_path();
        // Detection happens during sessions, after the choice was configured.
        let configured = self.configured.as_ref().map(|configured| {
            let choice = &logs::implemented_on(configured);
            if account.pre_audit_failure.is_some() {
                return format!("{choice} (configured)");
            }
            let version = crate::harness::version::detected(choice.harness, command_log.as_deref());
            let line = choice.built_with(&version);
            format!("{} (configured)", line.strip_prefix("Built with ").unwrap())
        });
        let mut text = body(
            &self.subject,
            self.input.as_ref(),
            account,
            configured.as_deref(),
            command_log.as_deref(),
            host.as_deref().unwrap_or("unknown host"),
            self.started.elapsed(),
        );
        let mut waiting = logs::dispatched_self_merge_check_holds();
        waiting.extend(
            holds
                .into_iter()
                .map(|(url, hold)| (url.into(), hold.to_string())),
        );
        if account.review_hold.is_some()
            && let Some(url) = account.pr_url
        {
            waiting.remove(url);
        }
        for (url, hold) in &waiting {
            text += &format!("\n{}\n", crate::run_ending::held_ready(url, hold));
        }
        match crate::github::quota::command::notification_line() {
            Ok(Some(line)) => text += &format!("\n{line}\n"),
            Ok(None) => {}
            Err(error) => progress::step(format!(
                "warning: could not read Command quota waits: {error:#}"
            )),
        }
        for line in logs::named_issue_author_lines() {
            text += &format!("\n{line}\n");
        }
        text += &silenced_sessions(command_log.as_deref());
        if account.pre_audit_failure.is_some() {
            text += &format!(
                "Started (UTC): {}\nDiagnostics:  Check this command's stderr on {} at that time (or the scheduler's captured stderr, if scheduled).\n",
                self.started_at.format("%Y-%m-%d %H:%M:%S UTC"),
                host.as_deref().unwrap_or("unknown host"),
            );
        }
        let lines = crate::session::recording::Recording::capture().notification_lines();
        if !lines.is_empty() {
            text += "\nSession models:\n";
            text += "Listed sessions launched the harness. Requested models are not confirmed by harness evidence.\n";
            for line in lines {
                text += &format!("{line}\n");
            }
        }
        if let Some(log) = command_log {
            let path = log.with_extension("notification.txt");
            if let Err(error) = std::fs::write(&path, format!("Subject: {subject}\n\n{text}")) {
                progress::step(format_args!(
                    "warning: could not save the Run notification to {}: {error}",
                    path.display()
                ));
            }
        }
        // A Paused Command a later Pickup run retakes needs no one, so it
        // is saved but not emailed when only unmerged runs are.
        let retaken = account.outcome == "paused" && crate::logs::recorded_handed_back_for_pickup();
        let quiet = (self.unless_merged
            && waiting.is_empty()
            && (account.merged_with_nothing_waiting() || retaken))
            || self.steward_quiet(account);
        if let Some(resend) = self.resend
            && !quiet
            && let Err(error) = resend.send(&subject, &text)
        {
            progress::step(format_args!(
                "warning: could not send the Run notification: {error:#}"
            ));
        }
    }
}

impl RunNotification {
    /// Whether a Steward tick's notification is saved without emailing it:
    /// a completed tick tells the Day shift only what is new, and one
    /// that failed follows what the User config asks of every Command.
    fn steward_quiet(&self, account: &Account) -> bool {
        if !matches!(self.subject, Subject::StewardTick) {
            return false;
        }
        match account.steward {
            Some(steward) => !steward.tells_the_day_shift(),
            None => !self.every_command_emailed,
        }
    }
}

/// The sessions this Command's Command log says thirdshift ended at the
/// Silence limit, each with how long it was quiet and what was still alive.
fn silenced_sessions(command_log: Option<&Path>) -> String {
    let lines = command_log.map(logs::silenced_sessions).unwrap_or_default();
    if lines.is_empty() {
        return String::new();
    }
    let mut text = "\nSessions ended at the Silence limit:\n".to_string();
    for line in lines {
        text += &format!("- {}\n", notification_field(&line));
    }
    text
}

/// The subject of a notification about `subject` for a command whose
/// outcome is `outcome`: none about a Pickup run that took no issue, and
/// none about a skipped Process.
fn subject_line(subject: &Subject, input: Option<&CapturedInput>, outcome: &str) -> Option<String> {
    if matches!(subject, Subject::Process { .. }) && outcome == "skipped" {
        return None;
    }
    if let Subject::Issue { issue, title, .. } = subject {
        return Some(issue_subject(issue, title.as_deref(), outcome));
    }
    subject.command().map(|(command, repo)| {
        let input = input
            .and_then(|input| {
                input
                    .title
                    .as_ref()
                    .map(|title| format!(" #{} {}", input.number, notification_field(title)))
            })
            .unwrap_or_default();
        command_subject(&format!("{command}{input}"), repo, outcome)
    })
}

/// One notification field. A captured issue or pull request title is chosen
/// by its author. A line break, another control, or a Unicode line separator
/// would start another subject line or another field, so each becomes a space.
pub(crate) fn notification_field(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control()
                || character == '\u{00a0}'
                || character == '\u{2028}'
                || character == '\u{2029}'
            {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// `[thirdshift] <owner>/<repo>#<n> <title>: <outcome>`, without the title
/// if it isn't known.
fn issue_subject(issue: &IssueUrl, title: Option<&str>, outcome: &str) -> String {
    let title = title.map(|title| format!(" {title}")).unwrap_or_default();
    format!(
        "[thirdshift] {}#{}{title}: {outcome}",
        issue.repo_slug(),
        issue.number
    )
}

/// `[thirdshift] <owner>/<repo> <command>: <outcome>`, without the
/// repository if it isn't known.
fn command_subject(command: &str, repo: Option<&Repo>, outcome: &str) -> String {
    let repo = repo
        .map(|repo| format!(" {}", repo.slug()))
        .unwrap_or_default();
    format!("[thirdshift]{repo} {command}: {outcome}")
}

/// The plain-text body of the notification for a command that ended as
/// `account` tells, about `subject`, with its `configured` Harness, Model and Effort, if known,
/// naming `command_log`, if the command keeps one,
/// and `host`, for a command that `took` so long. It starts with the command's
/// outcome, as the subject gives it, then the rest of what the subject
/// tells, so the body alone carries it: the original Issue URL and the
/// issue's title, if known, when the subject names an issue, else the
/// command and its repository, if known. An Architect run's then tells how its
/// review ended, and the outcome of the run it dispatched, if any. The cause
/// is left out of an interrupted command's, whose outcome says so.
fn body(
    subject: &Subject,
    input: Option<&CapturedInput>,
    account: &Account,
    configured: Option<&str>,
    command_log: Option<&Path>,
    host: &str,
    took: Duration,
) -> String {
    let mut text = format!("Result:       {}\n", account.outcome);
    if let Some(hold) = account.review_hold {
        text += &format!("Waiting for:  {hold}\n");
    }
    if let Subject::Issue {
        issue,
        title,
        picked_up,
        is_spec,
    } = subject
    {
        text += &format!("Issue:        {}\n", issue.url);
        if let Some(title) = title {
            text += &format!("Title:        {title}\n");
        }
        let command = match (*picked_up, *is_spec) {
            (false, false) => "Ticket run",
            (false, true) => "Spec run",
            (true, false) => "Pickup run, which dispatched a Ticket run",
            (true, true) => "Pickup run, which dispatched a Spec run",
        };
        text += &command_lines(command, None);
    }
    if let Some((command, repo)) = subject.command() {
        text += &command_lines(&command, repo);
    }
    if matches!(subject, Subject::ReleaseRun(_))
        && let Ok(line) = &account.ended
    {
        text += &format!("Details:      {line}\n");
    }
    if let Some(input) = input {
        text += &format!("{:<14}{}\n", format!("{}:", input.label), input.url);
        if let Some(title) = &input.title {
            let title = notification_field(title);
            text += &format!("Title:        {title}\n");
        }
    }
    if let Some(steward) = account.steward {
        text += &steward.notification();
    }
    if let Some(recommendation) = account.triage {
        text += &recommendation.notification;
    } else {
        for line in account.triage_publication_lines() {
            text += &format!("{line}\n");
        }
    }
    if let Err(cause) = &account.ended {
        if let Some(notification) = cause.private_triage_notification() {
            text += notification;
        }
        if let Some(author) = cause.trusted_triage_author() {
            text += &format!("{author}\n");
        }
    }
    if let Some(findings) = account.security_findings {
        // A fix's ending is told by the Result and Pull request lines.
        let audit = match (&account.security_fix, &account.ended) {
            (Some(fix), _) => fix.audit.as_deref().unwrap_or("not run"),
            (None, Err(_)) if account.pre_audit_failure.is_some() => "not started",
            (None, Err(_)) if account.failed_reproduction.is_some() => "audit complete",
            (None, Ok(line)) => line.as_str(),
            (None, Err(_)) => account.outcome,
        };
        text += &format!("Audit:        {audit}\n");
        if let Some(number) = account.failed_reproduction {
            let status = if account.interrupted {
                "interrupted"
            } else if account
                .ended
                .as_ref()
                .err()
                .and_then(|cause| cause.safeguard_refusal())
                .is_some()
            {
                "refused"
            } else {
                "failed"
            };
            text += &format!("Reproduction: {number} {status}\n");
        }
        // A dispatched fix addresses one finding; the audit's others are
        // listed apart from it.
        let sections = match &account.security_fix {
            Some(fix) => vec![
                (
                    if account.ended.is_ok() {
                        "Addressed by the pull request"
                    } else {
                        "Fix attempted, not fixed"
                    },
                    vec![fix.finding],
                ),
                ("Recorded, waiting for the Day shift", fix.waiting.clone()),
                ("Also recorded by the audit", fix.recorded.clone()),
            ],
            None => vec![("Security findings", findings.iter().collect())],
        };
        let mut listed = false;
        for (heading, findings) in sections {
            if findings.is_empty() {
                continue;
            }
            listed = true;
            text += &format!("\n{heading}:\n");
            for finding in findings {
                let severity = finding
                    .severity
                    .as_ref()
                    .map(|severity| format!("{severity}: "))
                    .unwrap_or_default();
                text += &format!("- {severity}{}: {}\n", finding.title, finding.url);
            }
        }
        if listed {
            text += "\n";
        }
        match &account.security_close {
            Some(crate::run_ending::SecurityClose::Closed { finding, pr_url }) => {
                text += &format!("Closed: {} by {}\n", finding.title, pr_url);
            }
            Some(crate::run_ending::SecurityClose::LeftOpen { finding, reason }) => {
                text += &format!("Close: {} left open: {reason}\n", finding.title);
            }
            None => {}
        }
    }
    if let Some(review) = &account.review {
        text += &format!("Review:       {review}\n");
        if let Some(recommendation) = review.recommendation() {
            if let Some(title) = recommendation.title() {
                text += &format!("Description:  {title}\n");
            }
            text += &format!("Strength:     {}\n", recommendation.strength());
        }
        if review.dispatched_url().is_some() {
            text += &format!("Dispatched:   {}\n", account.outcome);
        }
    }
    for label in account.merge_labels {
        text += &format!(
            "Self-merge:   {}\n",
            crate::merge_label::requested_by(&notification_field(&label.actor))
        );
    }
    if let Some(pr_url) = account.pr_url
        && input.is_none_or(|input| input.url != pr_url)
    {
        text += &format!("Pull request: {pr_url}\n");
    }
    if account.outcome == "bug not reproduced" {
        for url in &account.urls {
            text += &format!("Triage notes: {url}\n");
        }
    }
    if let Some(release_url) = account.release_url {
        text += &format!("Release:      {release_url}\n");
    }
    // Security failure causes can quote private verifier work or Harness
    // diagnostics. Only fixed operational and safeguard categories are safe to send.
    // Why a Steward tick's output was refused can quote what its session
    // wrote, which stays out of the message (#2551).
    if let Err(cause) = &account.ended
        && !account.interrupted
    {
        let cause = if cause.private_triage_notification().is_some() {
            Some("Private Security finding triage failed; details retained locally")
        } else if cause.steward_output_refused() {
            Some("thirdshift refused the steward session's output; why is in the Command log")
        } else if account.security_findings.is_some() {
            account
                .pre_audit_failure
                .or_else(|| cause.safeguard_refusal())
        } else {
            Some(cause.full())
        };
        if let Some(cause) = cause {
            text += &format!("Cause:        {cause}\n");
        }
    }
    if let Some(limit) = usage_limit(account) {
        text += &format!("Usage limit:  {limit}\n");
    }
    for line in account.advice {
        text += &format!("{:<14}{}\n", format!("{}:", line.label), line.value);
    }
    if let Some(base_fix) = account.base_fix {
        text += &format!("Base fix:     {base_fix}\n");
    }
    if let Some(log) = account.log {
        text += &format!("Session trace:  {}\n", log.display());
    }
    // A pre-audit notification uses the fixed cause. The Command log path
    // stays on this machine: the email goes through a third party.
    if account.pre_audit_failure.is_none()
        && let Some(log) = command_log
    {
        text += &format!("Command log:  {}\n", log.display());
    }
    if let Some(configured) = configured {
        if account.pre_audit_failure.is_some() {
            text += &format!("Configured:   {configured}\n");
        } else {
            text += &format!("Built with {configured}\n");
        }
    }
    text += "Sent by:      thirdshift\n";
    text += &format!("Host:         {host}\n");
    text += &format!("Took:         {}\n", progress::duration(took));
    if !account.ticket_lines.is_empty() {
        text += "\nTickets:\n";
        for line in account.ticket_lines {
            text += &format!("{line}\n");
        }
    }
    if let Some(recovery) = account.recovery {
        for line in recovery.lines() {
            text += &format!("{line}\n");
        }
    }
    // Questionnaires and retained failure analyses can repeat publication
    // records. Keep the first record for each published issue in this body.
    let published = account.triage_publication_lines().collect::<HashSet<_>>();
    if published.is_empty() {
        return text;
    }
    let mut shown = HashSet::new();
    text.split_inclusive('\n')
        .filter(|line| {
            let record = line.trim_end_matches('\n');
            !published.contains(record) || shown.insert(record)
        })
        .collect()
}

/// Promote usage exhaustion out of a Spec's Ticket details without replacing
/// its other failure causes. Read only failed Harness diagnostics and paused
/// Tickets, never log paths or successful sessions that may have recovered
/// from a limit.
fn usage_limit(account: &Account) -> Option<String> {
    let cause = account.ended.as_ref().err()?;
    if account.interrupted {
        return None;
    }
    let limited = |cause: &str| {
        let diagnostic = cause.split(" (session trace: ").next().unwrap_or(cause);
        Harness::ALL.iter().any(|harness| {
            let name = harness.name();
            (diagnostic.contains(&format!("{name} exited "))
                || diagnostic.contains(&format!("{name}'s turn failed:")))
                && ErrorKind::from_text(diagnostic) == ErrorKind::UsageLimit
        })
    };
    // A Ticket whose child Run paused, by its exit code, had no route with
    // Plan usage.
    let paused = format!(" paused: {}", crate::session::limits::NO_ROUTE);
    let tickets: Vec<_> = account
        .ticket_lines
        .iter()
        .filter_map(|line| {
            line.split_once(" failed: ")
                .filter(|(_, cause)| limited(cause))
                .map(|(ticket, _)| ticket)
                .or_else(|| line.strip_suffix(paused.as_str()))
        })
        .collect();
    let affected = if tickets.is_empty() {
        if !limited(cause.full()) {
            return None;
        }
        String::new()
    } else {
        format!(" in Tickets {}", tickets.join(", "))
    };
    Some(format!(
        "Harness usage allowance exhausted{affected}. Retry when usage is available."
    ))
}

/// The body lines naming the `command` a notification is about, and its
/// `repo`, if known, as its subject does.
fn command_lines(command: &str, repo: Option<&Repo>) -> String {
    let mut text = format!("Command:      {command}\n");
    if let Some(repo) = repo {
        text += &format!("Repository:   {}\n", repo.slug());
    }
    text
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::*;
    use crate::base_fix::Advice;
    use crate::run_ending::{Cause, Review};

    const PR: &str = "https://github.com/acme/widgets/pull/1";
    const PLAN: &str = "https://github.com/acme/widgets/issues/8";
    const LOG: &str = "/logs/x.jsonl";

    fn issue() -> IssueUrl {
        IssueUrl::parse("https://github.com/acme/widgets/issues/123").unwrap()
    }

    fn about_issue() -> Subject {
        Subject::Issue {
            issue: issue(),
            title: Some("Add export button".to_string()),
            picked_up: false,
            is_spec: false,
        }
    }

    fn about_architect_run() -> Subject {
        Subject::ArchitectRun(Repo::of_origin("https://github.com/acme/widgets.git"))
    }

    #[test]
    fn a_release_notification_is_quiet_unless_merged_only_after_publication_and_merge() {
        let subject = Subject::ReleaseRun(Repo::of_origin("https://github.com/acme/widgets.git"));
        let ending = crate::command::Ending::Release(Ok(crate::release::Ended {
            pr_url: PR.into(),
            release_url: "https://github.com/acme/widgets/releases/tag/v1.2.3".into(),
            version: "1.2.3".into(),
        }));
        let account = crate::run_ending::read(&ending).ok().unwrap();
        assert!(account.merged_with_nothing_waiting());
        let (line, text) = told(&subject, &account).unwrap();
        assert_eq!(line, "[thirdshift] acme/widgets Release run: merged");
        assert!(text.contains("Command:      Release run"), "{text}");
        assert!(text.contains("Release 1.2.3 published"), "{text}");
        assert!(
            text.contains(&format!(
                "Pull request: {PR}\nRelease:      https://github.com/acme/widgets/releases/tag/v1.2.3\n"
            )),
            "{text}"
        );

        let ending = crate::command::Ending::Release(Err(crate::failed_run::FailedRun {
            pr_url: Some(PR.into()),
            release_url: Some("https://github.com/acme/widgets/releases/tag/v1.2.3".into()),
            ..anyhow!("published, but merge failed").into()
        }));
        let account = crate::run_ending::read(&ending).ok().unwrap();
        assert!(!account.merged_with_nothing_waiting());
        let (line, text) = told(&subject, &account).unwrap();
        assert_eq!(line, "[thirdshift] acme/widgets Release run: failed");
        assert!(text.contains("published, but merge failed"), "{text}");
        assert!(
            text.contains(&format!(
                "Pull request: {PR}\nRelease:      https://github.com/acme/widgets/releases/tag/v1.2.3\n"
            )),
            "{text}"
        );

        let ending = crate::command::Ending::Release(Err(crate::failed_run::FailedRun {
            pr_url: Some(PR.into()),
            release_url: None,
            ..anyhow!("bump checks failed").into()
        }));
        let account = crate::run_ending::read(&ending).ok().unwrap();
        let (_, text) = told(&subject, &account).unwrap();
        assert!(text.contains(PR), "{text}");
        assert!(!text.contains("Release:"), "{text}");
    }

    /// A merged Run's account.
    fn merged() -> Account<'static> {
        Account {
            outcome: "merged",
            ended: Ok(format!("PR {PR} is merged")),
            interrupted: false,
            pr_url: Some(PR),
            release_url: None,
            advice: &[],
            base_fix: None,
            log: Some(Path::new(LOG)),
            merge_labels: &[],
            ticket_lines: &[],
            review: None,
            triage: None,
            steward: None,
            security_findings: None,
            security_findings_waiting: false,
            security_fix: None,
            security_close: None,
            failed_reproduction: None,
            review_hold: None,
            pre_audit_failure: None,
            recovery: None,
            urls: vec![PR],
        }
    }

    /// The account of a Run that failed as `cause`, with nothing else to
    /// tell.
    fn failed(cause: &str) -> Account<'static> {
        Account {
            outcome: "failed",
            ended: Err(Cause::of(&anyhow!("{cause}"))),
            interrupted: false,
            pr_url: None,
            release_url: None,
            advice: &[],
            base_fix: None,
            log: None,
            merge_labels: &[],
            ticket_lines: &[],
            review: None,
            triage: None,
            steward: None,
            security_findings: None,
            security_findings_waiting: false,
            security_fix: None,
            security_close: None,
            failed_reproduction: None,
            review_hold: None,
            pre_audit_failure: None,
            recovery: None,
            urls: Vec::new(),
        }
    }

    /// The subject and body of the notification about `subject` for a
    /// command that ended as `account` tells, if it sends one.
    fn told(subject: &Subject, account: &Account) -> Option<(String, String)> {
        subject_line(subject, None, account.outcome).map(|line| (line, body_of(subject, account)))
    }

    /// The body for a command that ended as `account` tells, run on
    /// `droplet-1` for 4s with no Command log.
    fn body_of(subject: &Subject, account: &Account) -> String {
        body(
            subject,
            None,
            account,
            None,
            None,
            "droplet-1",
            Duration::from_secs(4),
        )
    }

    #[test]
    fn a_runs_notification_tells_how_the_run_ended() {
        assert_eq!(
            told(&about_issue(), &merged()),
            Some((
                "[thirdshift] acme/widgets#123 Add export button: merged".to_string(),
                format!(
                    "Result:       merged\n\
                     Issue:        https://github.com/acme/widgets/issues/123\n\
                     Title:        Add export button\n\
                     Command:      Ticket run\n\
                     Pull request: {PR}\n\
                     Session trace:  {LOG}\n\
                     Sent by:      thirdshift\n\
                     Host:         droplet-1\n\
                     Took:         4s\n"
                )
            ))
        );
        let base_fix = format!("{PLAN} not merged");
        let account = Account {
            base_fix: Some(&base_fix),
            log: Some(Path::new(LOG)),
            ..failed("claude exited 1")
        };
        assert_eq!(
            told(&about_issue(), &account),
            Some((
                "[thirdshift] acme/widgets#123 Add export button: failed".to_string(),
                format!(
                    "Result:       failed\n\
                     Issue:        https://github.com/acme/widgets/issues/123\n\
                     Title:        Add export button\n\
                     Command:      Ticket run\n\
                     Cause:        claude exited 1\n\
                     Base fix:     {PLAN} not merged\n\
                     Session trace:  {LOG}\n\
                     Sent by:      thirdshift\n\
                     Host:         droplet-1\n\
                     Took:         4s\n"
                )
            ))
        );
    }

    #[test]
    fn an_interrupted_runs_notification_says_so_and_leaves_out_the_cause() {
        let account = Account {
            outcome: "interrupted",
            interrupted: true,
            ..failed("interrupted")
        };
        assert_eq!(
            told(&about_issue(), &account),
            Some((
                "[thirdshift] acme/widgets#123 Add export button: interrupted".to_string(),
                "Result:       interrupted\n\
                 Issue:        https://github.com/acme/widgets/issues/123\n\
                 Title:        Add export button\n\
                 Command:      Ticket run\n\
                 Sent by:      thirdshift\n\
                 Host:         droplet-1\n\
                 Took:         4s\n"
                    .to_string()
            ))
        );
    }

    #[test]
    fn an_architect_runs_notification_with_its_plan_dispatched_tells_how_both_ended() {
        let plan = crate::architect::Reviewed::PlanReady(IssueUrl::parse(PLAN).unwrap(), None);
        let account = Account {
            review: Some(Review::Completed {
                recommendation: &plan,
                dispatched: true,
            }),
            ..merged()
        };
        assert_eq!(
            told(&about_architect_run(), &account),
            Some((
                "[thirdshift] acme/widgets Architect run: merged".to_string(),
                format!(
                    "Result:       merged\n\
                     Command:      Architect run\n\
                     Repository:   acme/widgets\n\
                     Review:       plan published: {PLAN}\n\
                     Strength:     Strong\n\
                     Dispatched:   merged\n\
                     Pull request: {PR}\n\
                     Session trace:  {LOG}\n\
                     Sent by:      thirdshift\n\
                     Host:         droplet-1\n\
                     Took:         4s\n"
                )
            ))
        );
    }

    #[test]
    fn an_architect_runs_notification_with_nothing_dispatched_tells_how_its_review_ended() {
        let idea =
            crate::architect::Reviewed::IdeaFiled(IssueUrl::parse(PLAN).unwrap(), None, None);
        let account = Account {
            outcome: "idea filed",
            ended: Ok(format!(
                "no Strong candidate: the Architecture review filed the idea {PLAN}"
            )),
            pr_url: None,
            log: None,
            review: Some(Review::Completed {
                recommendation: &idea,
                dispatched: false,
            }),
            recovery: None,
            urls: vec![PLAN],
            ..merged()
        };
        assert_eq!(
            told(&about_architect_run(), &account),
            Some((
                "[thirdshift] acme/widgets Architect run: idea filed".to_string(),
                format!(
                    "Result:       idea filed\n\
                     Command:      Architect run\n\
                     Repository:   acme/widgets\n\
                     Review:       idea filed: {PLAN}\n\
                     Strength:     not reported\n\
                     Sent by:      thirdshift\n\
                     Host:         droplet-1\n\
                     Took:         4s\n"
                )
            ))
        );
    }

    #[test]
    fn an_architect_runs_notification_tells_how_its_review_failed() {
        let account = Account {
            outcome: "review failed",
            log: Some(Path::new(LOG)),
            review: Some(Review::OutcomeLine("failed")),
            ..failed("claude exited 1")
        };
        assert_eq!(
            told(&Subject::ArchitectRun(None), &account),
            Some((
                "[thirdshift] Architect run: review failed".to_string(),
                format!(
                    "Result:       review failed\n\
                     Command:      Architect run\n\
                     Review:       failed\n\
                     Cause:        claude exited 1\n\
                     Session trace:  {LOG}\n\
                     Sent by:      thirdshift\n\
                     Host:         droplet-1\n\
                     Took:         4s\n"
                )
            ))
        );
    }

    #[test]
    fn the_body_tells_everything_the_subject_does() {
        let repo = || Repo::of_origin("https://github.com/acme/widgets.git");
        let subjects = [
            about_issue(),
            Subject::Issue {
                issue: issue(),
                title: None,
                picked_up: false,
                is_spec: false,
            },
            about_architect_run(),
            Subject::ArchitectRun(None),
            Subject::SecurityRun(repo()),
            Subject::SecurityRun(None),
        ];
        for subject in &subjects {
            let (line, body) = told(subject, &merged()).unwrap();
            // Past the tag, the subject is `<about>: <outcome>`; each word of
            // what it is about is in the body.
            let about = line
                .strip_prefix("[thirdshift]")
                .and_then(|rest| rest.strip_suffix(": merged"))
                .unwrap();
            for word in about.split([' ', '#']).filter(|word| !word.is_empty()) {
                assert!(body.contains(word), "{word:?} of {line:?} not in:\n{body}");
            }
            assert!(body.starts_with("Result:       merged\n"), "{body}");
        }
    }

    #[test]
    fn the_body_names_thirdshift_as_the_subject_does() {
        for subject in [
            about_issue(),
            about_architect_run(),
            Subject::SecurityRun(None),
        ] {
            let (line, body) = told(&subject, &merged()).unwrap();
            assert!(line.starts_with("[thirdshift]"));
            assert!(body.contains("thirdshift"), "{body}");
        }
    }

    #[test]
    fn a_security_runs_body_names_the_command_and_repository() {
        let account = Account {
            security_findings: Some(&[]),
            ..merged()
        };
        assert!(
            body_of(
                &Subject::SecurityRun(Repo::of_origin("https://github.com/acme/widgets.git")),
                &account
            )
            .starts_with(
                "Result:       merged\n\
                     Command:      Security run\n\
                     Repository:   acme/widgets\n\
                     Audit:"
            )
        );
    }

    #[test]
    fn a_security_fix_notification_names_the_finding_its_pull_request_closed() {
        use crate::security::RecordedFinding;
        let findings = [RecordedFinding {
            severity: Some("high".to_string()),
            title: "Bound input".to_string(),
            url: "https://github.com/acme/widgets/security/advisories/GHSA-first".to_string(),
        }];
        let subject = Subject::SecurityRun(Repo::of_origin("https://github.com/acme/widgets.git"));
        let closed = crate::run_ending::SecurityClose::Closed {
            finding: &findings[0],
            pr_url: PR,
        };
        let account = Account {
            security_findings: Some(&findings),
            security_close: Some(closed),
            ..merged()
        };
        let body = body_of(&subject, &account);
        assert!(
            body.contains("Closed: Bound input by https://github.com/acme/widgets/pull/1"),
            "{body}"
        );
        assert!(!body.contains("Private"), "{body}");
        let left_open = crate::run_ending::SecurityClose::LeftOpen {
            finding: &findings[0],
            reason: "the proof-of-concept still fails",
        };
        let account = Account {
            security_findings: Some(&findings),
            security_close: Some(left_open),
            ..merged()
        };
        let body = body_of(&subject, &account);
        assert!(
            body.contains("Close: Bound input left open: the proof-of-concept still fails"),
            "{body}"
        );
    }

    #[test]
    fn a_pickup_run_that_took_nothing_has_no_notification() {
        assert_eq!(told(&Subject::Pending, &merged()), None);
    }

    #[test]
    fn the_subject_names_the_issue_its_title_if_known_and_the_outcome() {
        assert_eq!(
            issue_subject(&issue(), Some("Add export button"), "ready for review"),
            "[thirdshift] acme/widgets#123 Add export button: ready for review"
        );
        assert_eq!(
            issue_subject(&issue(), None, "failed"),
            "[thirdshift] acme/widgets#123: failed"
        );
    }

    #[test]
    fn the_body_leaves_out_what_the_run_does_not_have() {
        assert_eq!(
            body_of(&Subject::Pending, &failed("origin mismatch")),
            "Result:       failed\n\
             Cause:        origin mismatch\n\
             Sent by:      thirdshift\n\
             Host:         droplet-1\n\
             Took:         4s\n"
        );
        let account = Account {
            log: Some(Path::new("/home/me/.thirdshift/logs/sessions/x.jsonl")),
            ..merged()
        };
        assert_eq!(
            body(
                &Subject::Pending,
                None,
                &account,
                Some("claude · opus · high"),
                Some(Path::new("/home/me/.thirdshift/logs/commands/issue/x.log")),
                "droplet-1",
                Duration::from_secs(4)
            ),
            "Result:       merged\n\
             Pull request: https://github.com/acme/widgets/pull/1\n\
             Session trace:  /home/me/.thirdshift/logs/sessions/x.jsonl\n\
             Command log:  /home/me/.thirdshift/logs/commands/issue/x.log\n\
             Built with claude · opus · high\n\
             Sent by:      thirdshift\n\
             Host:         droplet-1\n\
             Took:         4s\n"
        );
    }

    #[test]
    fn the_body_reports_the_base_fix_after_the_cause() {
        let account = Account {
            pr_url: Some(PR),
            base_fix: Some("https://github.com/acme/widgets/issues/8 merged"),
            ..failed("claude exited 1")
        };
        assert_eq!(
            body_of(&Subject::Pending, &account),
            "Result:       failed\n\
             Pull request: https://github.com/acme/widgets/pull/1\n\
             Cause:        claude exited 1\n\
             Base fix:     https://github.com/acme/widgets/issues/8 merged\n\
             Sent by:      thirdshift\n\
             Host:         droplet-1\n\
             Took:         4s\n"
        );
    }

    #[test]
    fn the_body_gives_the_advice_after_the_cause_laid_out_like_its_other_lines() {
        let advice = [
            Advice {
                label: "Base check",
                value: "test: https://ci.example/main/test".to_string(),
            },
            Advice {
                label: "Or set",
                value: "base.fix = true".to_string(),
            },
        ];
        let account = Account {
            pr_url: Some(PR),
            advice: &advice,
            log: Some(Path::new("/home/me/.thirdshift/logs/x.jsonl")),
            ..failed("CI red on test, which also fails on main at 362b9ca; fix main first")
        };
        assert_eq!(
            body_of(&Subject::Pending, &account),
            "Result:       failed\n\
             Pull request: https://github.com/acme/widgets/pull/1\n\
             Cause:        CI red on test, which also fails on main at 362b9ca; fix main first\n\
             Base check:   test: https://ci.example/main/test\n\
             Or set:       base.fix = true\n\
             Session trace:  /home/me/.thirdshift/logs/x.jsonl\n\
             Sent by:      thirdshift\n\
             Host:         droplet-1\n\
             Took:         4s\n"
        );
    }

    #[test]
    fn a_spec_runs_body_ends_with_a_line_per_ticket() {
        let tickets = [
            "#21 failed: claude exited 1".to_string(),
            "#22 blocked by #21".to_string(),
        ];
        let account = Account {
            ticket_lines: &tickets,
            ..failed("Tickets not done: #21, #22")
        };
        assert_eq!(
            body_of(&Subject::Pending, &account),
            "Result:       failed\n\
             Cause:        Tickets not done: #21, #22\n\
             Sent by:      thirdshift\n\
             Host:         droplet-1\n\
             Took:         4s\n\
             \n\
             Tickets:\n\
             #21 failed: claude exited 1\n\
             #22 blocked by #21\n"
        );
    }

    #[test]
    fn usage_exhaustion_is_prominent_without_hiding_other_ticket_failures() {
        let tickets = [
            "#1190 landed with https://github.com/acme/widgets/pull/1".to_string(),
            "#1191 failed: muse exited 1: Subscription quota exhausted. Your usage window resets at 2026-10-24T03:28:16Z.".to_string(),
            "#1192 blocked by #1191".to_string(),
            "#1194 failed: muse's turn failed: stream protocol error".to_string(),
            "#1195 failed: claude exited 1: You've hit your monthly spend limit".to_string(),
        ];
        let account = Account {
            ticket_lines: &tickets,
            ..failed("Tickets not done: #1191, #1192, #1194, #1195")
        };
        let text = body_of(&Subject::Pending, &account);
        let (summary, details) = text.split_once("\nTickets:\n").unwrap();
        assert!(
            summary.contains("Cause:        Tickets not done:"),
            "{text}"
        );
        assert!(
            summary.contains("Usage limit:  Harness usage allowance exhausted in Tickets #1191, #1195. Retry when usage is available.\n"),
            "{text}"
        );
        for ticket in &tickets {
            assert!(details.contains(ticket), "{text}");
        }
    }

    #[test]
    fn a_failed_session_can_report_exhausted_usage_for_any_harness() {
        for diagnostic in [
            "claude exited 1: You've hit your monthly spend limit",
            "codex's turn failed: usage_limit_reached",
            "agy exited 1: usage limit exceeded",
            "grok's turn failed: quota exceeded",
            "muse exited 1: Subscription quota exhausted. Your usage window resets at 2026-10-24T03:28:16Z.",
            "opencode's turn failed: insufficient_quota",
            "claude's turn failed: Provider's limit message.\napi_error: usage_limit_reached",
        ] {
            let text = body_of(&Subject::Pending, &failed(diagnostic));
            assert!(
                text.contains("Usage limit:  Harness usage allowance exhausted. Retry when usage is available.\n"),
                "{text}"
            );
            assert!(text.contains(diagnostic), "{text}");
        }
    }

    #[test]
    fn usage_is_not_inferred_from_throttling_other_failures_or_trace_paths() {
        for cause in [
            "muse exited 1: API error 429: rate_limit_error",
            "claude's turn failed: temporarily rate limited",
            "muse's turn failed: stream protocol error",
            "git push failed: disk quota exceeded",
            "claude exited 1",
        ] {
            let tickets = [format!(
                "#21 failed: {cause} (session trace: /logs/usage_limit/session.jsonl)"
            )];
            for account in [
                failed(cause),
                Account {
                    ticket_lines: &tickets,
                    ..failed("Tickets not done: #21")
                },
            ] {
                let text = body_of(&Subject::Pending, &account);
                assert!(!text.contains("Usage limit:"), "{text}");
            }
        }
    }

    #[test]
    fn successful_and_interrupted_runs_do_not_report_usage_exhaustion() {
        let tickets = ["#21 failed: muse exited 1: quota exhausted".to_string()];
        for account in [
            Account {
                ticket_lines: &tickets,
                ..merged()
            },
            Account {
                interrupted: true,
                ticket_lines: &tickets,
                ..failed("muse exited 1: quota exhausted")
            },
        ] {
            let text = body_of(&Subject::Pending, &account);
            assert!(!text.contains("Usage limit:"), "{text}");
        }
    }

    #[test]
    fn an_architect_runs_subject_names_the_repository_if_known_and_the_outcome() {
        let repo = Repo::of_origin("https://github.com/acme/widgets.git").unwrap();
        assert_eq!(
            command_subject("Architect run", Some(&repo), "plan published"),
            "[thirdshift] acme/widgets Architect run: plan published"
        );
        assert_eq!(
            command_subject("Architect run", None, "review failed"),
            "[thirdshift] Architect run: review failed"
        );
    }

    fn about_process(outcome: &'static str) -> (Subject, Account<'static>) {
        let subject = Subject::Process {
            name: "notes".into(),
            repo: Repo::of_origin("https://github.com/acme/widgets.git"),
        };
        let account = Account {
            outcome,
            interrupted: outcome == "interrupted",
            ..failed("exit status 1")
        };
        (subject, account)
    }

    #[test]
    fn a_skipped_process_sends_nothing() {
        let (subject, skipped) = about_process("skipped");
        assert_eq!(told(&subject, &skipped), None);
        let (subject, failed_process) = about_process("failed");
        let (line, text) = told(&subject, &failed_process).unwrap();
        assert_eq!(line, "[thirdshift] acme/widgets Process notes: failed");
        assert!(text.contains("Command:      Process notes\n"), "{text}");
        assert!(text.contains("Cause:        exit status 1\n"), "{text}");
        let (subject, interrupted) = about_process("interrupted");
        let (_, text) = told(&subject, &interrupted).unwrap();
        assert!(!text.contains("Cause:"), "{text}");
    }
}
