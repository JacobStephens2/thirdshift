//! Durable Command facts shared by the recorder and status reader.

use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

use super::Work;
use super::effects::{OnMachine, Outside};
use crate::harness::Choice;
use crate::issue::IssueUrl;
use crate::run::ReviewHold;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReviewHoldKind {
    SignOff,
    SelfMergeCheck,
}

/// A Pass owns its dispatched work in the same process and atomic record.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CommandTree {
    #[serde(flatten, deserialize_with = "read_command")]
    pub command: CommandRecord,
    #[serde(default)]
    pub dispatched: Vec<CommandRecord>,
}

/// Unlike a plain `Option`, the field must be present, if only as `null`.
fn named_or_null<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(reader)
}

fn read_command<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<CommandRecord, D::Error> {
    // With arbitrary_precision, Serde's flattened buffer represents fractional
    // numbers as maps. Value restores them before typed metrics read their f64s.
    let value = serde_json::Value::deserialize(reader)?;
    serde_json::from_value(value).map_err(serde::de::Error::custom)
}

impl CommandTree {
    fn active_dispatch_index(&self) -> Option<usize> {
        self.dispatched
            .iter()
            .rposition(|dispatched| dispatched.outcome.is_none())
    }

    /// Completing a nested dispatch restores the unfinished outer run.
    pub fn active(&mut self) -> &mut CommandRecord {
        match self.active_dispatch_index() {
            Some(index) => &mut self.dispatched[index],
            None => &mut self.command,
        }
    }

    pub fn active_ref(&self) -> &CommandRecord {
        self.active_dispatch_ref().unwrap_or(&self.command)
    }

    pub fn active_dispatch_ref(&self) -> Option<&CommandRecord> {
        let index = self.active_dispatch_index()?;
        Some(&self.dispatched[index])
    }

    pub fn active_dispatch(&mut self) -> Option<&mut CommandRecord> {
        let index = self.active_dispatch_index()?;
        Some(&mut self.dispatched[index])
    }
}

/// A human recheck changes the Verdict, without changing when the Command ran.
/// The Experiment's exclusive lock serializes this with completion and rechecks.
pub(crate) fn experiment_rechecked(log: &Path, id: &str, outcome: &str) -> Result<()> {
    let path = log.with_extension("command.json");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut tree: CommandTree = serde_json::from_slice(&bytes)?;
    ensure!(
        tree.command.kind == "Experiment"
            && tree
                .command
                .experiment
                .as_ref()
                .is_some_and(|experiment| experiment.id == id)
            && tree.command.outcome.is_some(),
        "Command record does not belong to the completed Experiment"
    );
    tree.command.outcome = Some(outcome.into());
    OnMachine.replace_record(&path, &serde_json::to_vec_pretty(&tree)?)
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct CommandRecord {
    pub version: u32,
    pub kind: String,
    /// None for a Command that belongs to the machine, not a repository.
    /// It is written as `null`, so no reader invents a repository for it;
    /// a record without the field is unreadable, as it always was.
    #[serde(deserialize_with = "named_or_null")]
    pub repository: Option<String>,
    #[serde(default)]
    pub name: String,
    pub issue: Option<Issue>,
    /// The validated issue the Architecture review ended on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture_review_issue: Option<Issue>,
    pub hostname: String,
    pub process_id: u32,
    /// The `thirdshift` release that started this Command. Older records
    /// lack it; readers recover it from their Session traces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thirdshift_version: Option<String>,
    /// Reader-only provenance: the version came from a Session trace, not this record.
    #[serde(skip)]
    pub version_recovered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<super::Actor>,
    pub process_start: String,
    pub harness: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub started_at: String,
    #[serde(default)]
    pub ended_at: Option<String>,
    /// Reader-only provenance: legacy retention estimates are not recorded finishes.
    #[serde(skip)]
    pub end_time_estimated: bool,
    pub stages: Vec<Stage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_wait_until: Option<String>,
    pub session_log: Option<PathBuf>,
    pub outcome: Option<String>,
    #[serde(default)]
    pub run_metrics: Option<super::run_metrics::RunMetrics>,
    pub cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_hold: Option<ReviewHoldKind>,
    /// The stage a failure ending stopped at, in Command record stage words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_category: Option<FailureCategory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_for: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<crate::session::limits::Limit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_command: Option<String>,
    /// Temporary files survive only a pause or a failure with Recovery.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scratch_retained: bool,
    /// A Paused Command's Claim put `ready-for-agent` back, so a later
    /// Pickup run retakes its issue: it sits in Done, not Needs you.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub handed_back_for_pickup: bool,
    pub issue_branch: Option<String>,
    /// The selected Base branch for a Fix Pass repairing its CI, not its repair branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    pub pull_request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request_title: Option<String>,
    #[serde(default)]
    pub parent_record: Option<PathBuf>,
    #[serde(default)]
    pub parent_dispatch: Option<String>,
    #[serde(default)]
    pub tickets: Vec<TicketRecord>,
    /// Local knowledge at completion; the Inbox overlays its kept GitHub answer.
    #[serde(default)]
    pub security_findings_waiting: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub security_findings: Vec<crate::security::RecordedFinding>,
    /// Findings this dispatched Security fix addresses, kept before launch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub security_fix_findings: Vec<crate::security::RecordedFinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experiment: Option<crate::evals::experiment::Description>,
    /// Process provenance is independent of the run type and Command selector.
    #[serde(flatten)]
    pub process: crate::processes::Identity,
}

/// What text calls where a Command belongs: its repository, or the machine.
pub(crate) fn place(repository: Option<&str>) -> &str {
    repository.unwrap_or("the machine")
}

/// `owner/repo#n`, or `#n` for a Command that belongs to the machine.
pub(crate) fn issue_reference(repository: Option<&str>, number: u64) -> String {
    format!("{}#{number}", repository.unwrap_or_default())
}

/// How a failure ending stopped, decided from its typed error, never from
/// its cause's text. A Command that died never ended, so it has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureCategory {
    /// A policy, security or merge hold held its Self-merge.
    Held,
    /// A Spec run ended only waiting on a person or on other work.
    Waiting,
    /// A Harness Session failed: it exited non-zero, by signal, or its turn failed.
    Crashed,
    /// Any other failure of the stage it stopped at.
    StageFailed,
}

impl FailureCategory {
    pub(crate) const ALL: [Self; 4] = [Self::Held, Self::Waiting, Self::Crashed, Self::StageFailed];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::Waiting => "waiting",
            Self::Crashed => "crashed",
            Self::StageFailed => "stage_failed",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Issue {
    pub number: u64,
    pub url: String,
    pub title: Option<String>,
}

impl From<&IssueUrl> for Issue {
    fn from(issue: &IssueUrl) -> Self {
        Self {
            number: issue.number,
            url: issue.url.clone(),
            title: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct TicketRecord {
    pub issue: Issue,
    pub state: TicketState,
    pub blockers: Vec<Issue>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TicketState {
    Running,
    Merged,
    Failed,
    Waiting,
    #[serde(rename = "not started")]
    NotStarted,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Stage {
    pub name: String,
    pub began_at: String,
    pub session_log: Option<PathBuf>,
    /// The Harness, Model and Effort the stage's latest session ran on: a
    /// Step Plan usage routed runs on another route than the Command's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub suspended_seconds: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suspensions: Vec<Suspension>,
}

/// The sampled end of a suspension locates it relative to log activity.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Suspension {
    pub resumed_at: DateTime<FixedOffset>,
    pub seconds: u64,
}

impl Stage {
    pub fn suspended_between(
        &self,
        since: DateTime<FixedOffset>,
        until: DateTime<FixedOffset>,
    ) -> u64 {
        // Older aggregate-only records can locate their Suspended time only
        // when the quiet interval covers the whole stage.
        if self.suspensions.is_empty() {
            return DateTime::parse_from_rfc3339(&self.began_at)
                .ok()
                .filter(|began| since <= *began)
                .map_or(0, |_| self.suspended_seconds);
        }
        self.suspensions
            .iter()
            .filter_map(|suspension| {
                let duration =
                    chrono::Duration::try_seconds(i64::try_from(suspension.seconds).ok()?)?;
                let began = suspension.resumed_at.checked_sub_signed(duration)?;
                Some(
                    (suspension.resumed_at.min(until) - began.max(since))
                        .num_seconds()
                        .max(0) as u64,
                )
            })
            .fold(0, u64::saturating_add)
            .min(self.suspended_seconds)
    }
}

fn is_zero(seconds: &u64) -> bool {
    *seconds == 0
}

/// A retained stage interval, optionally extended to an observation of live work.
pub(super) struct StageTime<'a> {
    pub stage: &'a Stage,
    pub began: Option<DateTime<FixedOffset>>,
    pub ended: Option<DateTime<FixedOffset>>,
}

impl StageTime<'_> {
    pub fn seconds(&self) -> Option<f64> {
        let (began, ended) = self.began.zip(self.ended)?;
        let milliseconds = ended.signed_duration_since(began).num_milliseconds();
        (milliseconds >= 0).then_some(milliseconds as f64 / 1000.0)
    }
}

// Keep typed stages, persisted names and display order in one declaration.
macro_rules! stage_names {
    ($($(#[$meta:meta])* $stage:ident => $name:literal,)*) => {
        /// Internal transitions are typed; persisted names stay tolerant of new stages.
        #[derive(Clone, Copy)]
        pub enum StageName {
            $($(#[$meta])* $stage,)*
        }

        impl StageName {
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$stage => $name,)*
                }
            }

            /// Declaration order, with unfamiliar persisted names after every known stage.
            pub(super) fn order(name: &str) -> usize {
                match name {
                    $($name => Self::$stage as usize,)*
                    _ => usize::MAX,
                }
            }
        }
    };
}

stage_names! {
    ProcessStep => "Process Step",
    Implement => "implement",
    CodeReview => "Code review",
    Resume => "Resume",
    SecurityReview => "Security review",
    PullRequest => "pull request",
    CiWatch => "CI watch",
    Repair => "Repair",
    SelfMerge => "Self-merge",
    Cleanup => "cleanup",
    ArchitectureReview => "Architecture review",
    Tickets => "Tickets",
    SpecReview => "Spec review",
    SecurityAudit => "Security audit",
    SecurityReproduction => "Security reproduction",
    SecurityFixPublishing => "Security fix publishing",
    /// A fixed finding's proof-of-concept recheck against the merged Base
    /// branch, before its private record is closed.
    SecurityCloseCheck => "Security close check",
    WaitingForCommands => "Waiting for Commands",
    ArmBuilds => "Arm builds",
    EvalTasks => "Eval tasks",
    Trials => "Trials",
    Sampling => "sampling",
    Grading => "grading",
    Triage => "Triage",
    ReleaseSummary => "Release summary",
    /// A steward tick's one read-only session.
    Steward => "steward",
    /// A Pickup run or Security run waiting on the Run it dispatched.
    DispatchedRun => "dispatched Run",
    /// A Pickup run or Security run waiting on the Spec run it dispatched.
    DispatchedSpecRun => "dispatched Spec run",
}

impl StageName {
    /// The stage a pass enters while `work`, the Command it dispatched, runs.
    pub(super) fn dispatched(work: Work<'_>) -> Self {
        match work {
            Work::Starting { .. } => Self::ProcessStep,
            Work::SpecRun(_) => Self::DispatchedSpecRun,
            Work::Run(_)
            | Work::BaseFix(_)
            | Work::PickupRun(_)
            | Work::ArchitectRun(_)
            | Work::SecurityRun(_)
            | Work::ScoringRun(_)
            | Work::ReviewRun(_)
            | Work::FixRun(_)
            | Work::ReleaseRun(_)
            | Work::TriageRun { .. }
            | Work::Experiment(_)
            | Work::Process { .. }
            | Work::StewardTick => Self::DispatchedRun,
        }
    }

    /// Whether the stage named `name` is a pass's dispatch stage. Such a
    /// stage has no Usual range and is never Silent: the dispatched
    /// Command's own stages carry its health.
    pub(super) fn is_dispatch(name: &str) -> bool {
        [Self::DispatchedRun, Self::DispatchedSpecRun]
            .into_iter()
            .any(|stage| stage.name() == name)
    }

    /// Stages entered by Sessions, as distinct from delivery or dispatch work.
    pub(super) fn is_session(name: &str) -> bool {
        [
            Self::Implement,
            Self::CodeReview,
            Self::Resume,
            Self::Repair,
            Self::SpecReview,
            Self::SecurityReview,
            Self::ArchitectureReview,
            Self::Triage,
            Self::ReleaseSummary,
            Self::SecurityAudit,
            Self::SecurityReproduction,
            Self::SecurityFixPublishing,
        ]
        .into_iter()
        .any(|stage| stage.name() == name)
    }

    pub(super) fn known(name: &str) -> bool {
        Self::order(name) != usize::MAX
    }
}

impl CommandRecord {
    /// The Custom process's own name. An older record with no `process_name`
    /// falls back to the selector in `name`.
    pub(super) fn process_label(&self) -> Option<&str> {
        (self.kind == "Process").then(|| self.process.name.as_deref().unwrap_or(self.name.as_str()))
    }

    /// `Process <name> on <repo>`, or `Process <name> · <repo>#<n>` when the
    /// record names an issue. Status text adds the kind word itself.
    pub(super) fn process_heading(&self) -> Option<String> {
        let name = self.process_label()?;
        Some(match self.issue.as_ref() {
            Some(issue) => format!("Process {name} · {}", self.issue_reference(issue.number)),
            None => format!("Process {name} on {}", self.place()),
        })
    }

    /// The repository this Command belongs to, or `the machine` in text.
    pub(super) fn place(&self) -> &str {
        place(self.repository.as_deref())
    }

    /// Both belong to the same repository, ignoring case, or both to the machine.
    pub(super) fn same_place(&self, other: &Self) -> bool {
        match (&self.repository, &other.repository) {
            (Some(mine), Some(theirs)) => mine.eq_ignore_ascii_case(theirs),
            (None, None) => true,
            _ => false,
        }
    }

    /// See [`issue_reference`].
    pub(super) fn issue_reference(&self, number: u64) -> String {
        issue_reference(self.repository.as_deref(), number)
    }

    /// The next transition closes a stage; only a recorded outcome closes the
    /// final stage. A live caller can supply its single sampled observation time.
    pub fn stage_times(
        &self,
        live_until: Option<DateTime<FixedOffset>>,
    ) -> impl Iterator<Item = StageTime<'_>> {
        self.stages.iter().enumerate().map(move |(index, stage)| {
            let ended = if let Some(next) = self.stages.get(index + 1) {
                DateTime::parse_from_rfc3339(&next.began_at).ok()
            } else if self.outcome.is_some() {
                self.ended_at
                    .as_deref()
                    .and_then(|end| DateTime::parse_from_rfc3339(end).ok())
            } else {
                live_until
            };
            StageTime {
                stage,
                began: DateTime::parse_from_rfc3339(&stage.began_at).ok(),
                ended,
            }
        })
    }

    /// Exact retained Session references, including earlier stages. Callers
    /// decide whether they need a deduplicated inventory.
    pub fn session_references(&self) -> impl Iterator<Item = &PathBuf> {
        self.stages
            .iter()
            .filter_map(|stage| stage.session_log.as_ref())
            .chain(self.session_log.as_ref())
    }

    pub(super) fn self_merge_check_hold(&self) -> Option<&str> {
        self.cause.as_deref().filter(|cause| {
            self.outcome.as_deref() == Some("ready for review")
                && match self.review_hold {
                    Some(ReviewHoldKind::SelfMergeCheck) => true,
                    Some(ReviewHoldKind::SignOff) => false,
                    // Older records identified the hold in their cause text.
                    None => cause.starts_with("Self-merge check held: "),
                }
        })
    }

    pub(super) fn record_review_hold(&mut self, hold: Option<&ReviewHold>) {
        self.review_hold = hold.map(|hold| match hold {
            ReviewHold::SignOff(_) => ReviewHoldKind::SignOff,
            ReviewHold::SelfMergeCheck(_) => ReviewHoldKind::SelfMergeCheck,
        });
    }

    pub fn finish(
        &mut self,
        account: &crate::run_ending::Account<'_>,
        outside: &mut impl super::effects::Outside,
        ranges: &super::usual_range::UsualRanges,
        unaddressed_findings: Option<crate::pull_request::UnaddressedFindings>,
    ) {
        self.ended_at = Some(outside.now().to_rfc3339());
        self.outcome = Some(account.outcome.into());
        self.record_review_hold(account.review_hold);
        self.scratch_retained = account.outcome == "paused"
            || account
                .recovery
                .is_some_and(|recovery| recovery.command().is_some());
        // A Quota wait may already have opened this record. Pre-audit GitHub
        // diagnostics stay on the terminal; the record keeps the fixed cause.
        self.cause = account
            .pre_audit_failure
            .map(str::to_owned)
            .or_else(|| {
                account
                    .ended
                    .as_ref()
                    .err()
                    .map(|cause| cause.full().to_owned())
            })
            .or_else(|| account.review_hold.map(ToString::to_string));
        // A plan limit pauses work; it is not a failure to attribute.
        let failure = account
            .ended
            .as_ref()
            .err()
            .filter(|_| account.outcome != "paused");
        self.stopped_at = failure.and_then(|_| {
            account
                .recovery
                .and_then(|recovery| recovery.stage().recorded())
                .map(|stage| stage.name().to_owned())
                .or_else(|| self.stopped_stage().map(str::to_owned))
        });
        self.failure_category = failure.map(|cause| cause.category(account.interrupted));
        if let Some(pr_url) = account.pr_url {
            self.pull_request = Some(pr_url.into());
        }
        if let Some(release_url) = account.release_url {
            self.release_url = Some(release_url.into());
        }
        self.architecture_review_issue = account
            .review
            .as_ref()
            .and_then(|review| review.recommendation())
            .map(|reviewed| Issue {
                title: reviewed.title().map(str::to_owned),
                ..Issue::from(reviewed.issue())
            });
        self.security_findings_waiting = account.security_findings_waiting;
        self.security_findings = account.security_findings.unwrap_or_default().to_vec();
        if matches!(
            self.kind.as_str(),
            "Run"
                | "Spec run"
                | "Base fix"
                | "Review run"
                | "Triage run"
                | "Fix run"
                | "Release run"
        ) {
            self.run_metrics = Some(super::run_metrics::RunMetrics::of(
                self,
                ranges,
                outside,
                unaddressed_findings,
            ));
        }
    }

    pub fn live(&self, outside: &mut impl super::effects::Outside) -> bool {
        self.outcome.is_none()
            && !self.process_start.is_empty()
            && outside.process_start(self.process_id).as_deref() == Some(&self.process_start)
    }

    pub fn new(work: Work<'_>, stamp: &str, harness: &Choice, now: DateTime<FixedOffset>) -> Self {
        let issue = work.issue_url().map(|issue| Issue {
            number: issue.number,
            url: issue.url.clone(),
            // The Ready issue listing named a Pickup run's issue before it started.
            title: match work {
                Work::PickupRun(listed) => Some(listed.title.clone()),
                Work::Starting { .. }
                | Work::Run(_)
                | Work::BaseFix(_)
                | Work::SpecRun(_)
                | Work::ArchitectRun(_)
                | Work::SecurityRun(_)
                | Work::ScoringRun(_)
                | Work::ReviewRun(_)
                | Work::FixRun(_)
                | Work::ReleaseRun(_)
                | Work::TriageRun { .. }
                | Work::Experiment(_)
                | Work::Process { .. }
                | Work::StewardTick => None,
            },
        });
        let name = match work {
            Work::Starting { command, issue, .. } => match issue {
                Some(issue) => format!("{}#{}", issue.repo_slug(), issue.number),
                None => format!("{}-{stamp}", command.folder()),
            },
            Work::ArchitectRun(_) => format!("architect-{stamp}"),
            Work::SecurityRun(_) => format!("secure-{stamp}"),
            Work::ScoringRun(_) => format!("scoring-{stamp}"),
            Work::ReviewRun(_) => format!("review-{stamp}"),
            Work::FixRun(_) => format!("fix-{stamp}"),
            Work::ReleaseRun(_) => format!("release-{stamp}"),
            Work::TriageRun { .. } => format!("triage-{stamp}"),
            Work::PickupRun(_) => format!("pickup-{stamp}"),
            Work::Experiment(_) => format!("experiment-{stamp}"),
            Work::Process { name, .. } => format!("process-{name}-{stamp}"),
            Work::StewardTick => steward_tick_name(stamp),
            Work::Run(issue) | Work::BaseFix(issue) | Work::SpecRun(issue) => {
                format!("{}#{}", issue.repo_slug(), issue.number)
            }
        };
        Self {
            version: 2,
            kind: if matches!(work, Work::BaseFix(_)) {
                "Base fix".into()
            } else {
                work.kind().to_string()
            },
            repository: work.repo().map(|repo| repo.slug()),
            name,
            issue,
            architecture_review_issue: None,
            hostname: String::new(),
            process_id: std::process::id(),
            thirdshift_version: Some(env!("CARGO_PKG_VERSION").into()),
            version_recovered: false,
            started_by: super::Actor::starting(),
            process_start: String::new(),
            harness: harness.harness.name().into(),
            model: harness.model.clone(),
            effort: harness.effort.clone(),
            started_at: now.to_rfc3339(),
            ended_at: None,
            end_time_estimated: false,
            stages: Vec::new(),
            quota_wait_until: None,
            session_log: None,
            outcome: None,
            run_metrics: None,
            cause: None,
            review_hold: None,
            stopped_at: None,
            failure_category: None,
            waiting_for: Vec::new(),
            limit: None,
            resume_command: None,
            scratch_retained: false,
            handed_back_for_pickup: false,
            issue_branch: None,
            base_branch: None,
            pull_request: None,
            release_url: None,
            pull_request_title: None,
            parent_record: None,
            parent_dispatch: None,
            tickets: Vec::new(),
            security_findings_waiting: false,
            security_findings: Vec::new(),
            security_fix_findings: Vec::new(),
            experiment: None,
            process: work.process(),
        }
    }

    /// Where a failure stopped when nothing recorded it: the stage entered
    /// last, by its persisted name, known or not. A Worktree dropped while the
    /// failure unwinds enters cleanup after the stage that failed, so trailing
    /// cleanup is passed over unless it is the only stage.
    pub fn stopped_stage(&self) -> Option<&str> {
        let names = || self.stages.iter().rev().map(|stage| stage.name.as_str());
        names()
            .find(|name| *name != StageName::Cleanup.name())
            .or_else(|| names().next())
    }

    /// Unknown stages are deliberately not used to interpret a newer record.
    pub fn current_stage(&self) -> Option<&Stage> {
        self.stages
            .iter()
            .rev()
            .find(|stage| StageName::known(&stage.name))
    }
}

/// The Command name of the Steward tick stamped `stamp`, which names the
/// steward wherever it asked.
pub(crate) fn steward_tick_name(stamp: &str) -> String {
    format!("steward-{stamp}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(repository: Option<serde_json::Value>) -> serde_json::Value {
        let mut record = serde_json::json!({
            "version": 2, "kind": "Process", "name": "process-20261215T100000-0500",
            "issue": null, "hostname": "fixture", "process_id": 0,
            "process_start": "gone", "harness": "claude", "model": null,
            "effort": null, "started_at": "2026-12-15T10:00:00-05:00",
            "stages": [], "session_log": null, "outcome": null, "cause": null,
            "issue_branch": null, "pull_request": null
        });
        if let Some(repository) = repository {
            record["repository"] = repository;
        }
        record
    }

    #[test]
    fn a_record_names_its_repository_or_null_and_writes_null_back() {
        let named: CommandRecord =
            serde_json::from_value(record(Some("acme/widgets".into()))).unwrap();
        assert_eq!(named.repository.as_deref(), Some("acme/widgets"));
        let machine: CommandRecord =
            serde_json::from_value(record(Some(serde_json::Value::Null))).unwrap();
        assert_eq!(machine.repository, None);
        assert_eq!(machine.place(), "the machine");
        assert!(serde_json::to_value(&machine).unwrap()["repository"].is_null());
        assert!(serde_json::from_value::<CommandRecord>(record(None)).is_err());
    }
}
