//! The machine's Console. Async execution is confined to this module.
mod account_commands;
mod accounts;
mod api;
mod assets;
mod auth;
mod bug_origins;
pub(crate) mod conversation;
mod cronjobs;
mod experiments;
mod filters;
pub(crate) mod fleet;
pub(crate) mod fleet_actions;
pub(crate) mod fleet_control;
mod fleet_inbox;
mod github;
pub(crate) use account_commands::Scopes;
pub use account_commands::{password, print_log, sign_out};
mod install;
pub use install::{install, install_to};
mod identity;
pub use identity::whoami;
mod live;
mod logs;
mod look;
mod metrics;
mod plan_usage;
pub use look::{export_theme, import_theme, sections, theme};
mod openapi;
pub use openapi::print as openapi;
mod changes;
mod commands;
mod dismiss;
mod evals;
#[cfg(test)]
mod parity;
mod peek;
pub(crate) mod report;
mod resources;
mod restart;
mod scoring;
mod start;
pub(crate) use start::{Started, detached as start_detached};
mod start_controls;
mod stop;
mod subscription;
mod time;
mod update;
mod user_config;
pub use user_config::command as config;
pub(crate) mod tokens;
mod watching;
mod waterfall;

use std::io::Write;
use std::net::Ipv4Addr;

use anyhow::{Context, Result, ensure};
use askama::Template;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, RawQuery};
use axum::http::{Method, StatusCode, header};
use axum::middleware;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use include_dir::{Dir, include_dir};

use crate::config::UserConfig;
use crate::github::InboxCi;
use crate::logs::status::{self, Inbox, Row};

static ASSETS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/src/console/assets");

/// Add what the steward did to this machine's Console log, naming `actor`,
/// the steward in its tick, as the one who asked.
pub(crate) fn record_steward_action(
    actor: &crate::logs::Actor,
    message: &str,
) -> anyhow::Result<()> {
    let who = actor
        .steward_name()
        .context("only the steward's actions are recorded this way")?;
    let root = crate::config::home()?.join(".thirdshift");
    std::fs::create_dir_all(&root)?;
    accounts::record_steward_action(&root, &who, message)
}

fn hostname() -> String {
    crate::host::name().unwrap_or_else(|| "unknown".into())
}

/// The machine identity and look shared by the Console's reader pages.
struct PageContext {
    scopes: Vec<Scope>,
    start_access: bool,
    hostname: String,
    consoles: Vec<crate::config::console::fleet::Entry>,
    theme: String,
    resources: resources::Status,
    /// Any configured route on this machine used up or at its ceiling.
    plan_usage: Option<plan_usage::Warning>,
}

impl PageContext {
    fn new(config: &UserConfig, viewer: &auth::Viewer) -> Self {
        let start_access = viewer.scopes.contains(&Scope::Run)
            || viewer.scopes.contains(&Scope::Admin)
            || !fleet_control::controls(config, viewer).is_empty();
        Self::with_start_access(config, viewer, start_access)
    }

    fn with_start_access(config: &UserConfig, viewer: &auth::Viewer, start_access: bool) -> Self {
        Self {
            scopes: viewer.scopes.clone(),
            start_access,
            hostname: hostname(),
            consoles: config.console.fleet.clone(),
            theme: config.console.theme.clone(),
            resources: resources::Status::new(config),
            plan_usage: plan_usage::Warning::new(config),
        }
    }

    fn with_machine_controls(
        config: &UserConfig,
        viewer: &auth::Viewer,
        permitted: impl FnMut(&fleet_control::Target) -> bool,
    ) -> (Self, Vec<fleet_control::Target>) {
        let mut targets = fleet_control::controls(config, viewer);
        let page = Self::with_start_access(config, viewer, !targets.is_empty());
        targets.retain(permitted);
        (page, targets)
    }

    fn can_act(&self) -> bool {
        self.scopes.contains(&Scope::Act)
    }
    fn can_read(&self) -> bool {
        self.scopes.contains(&Scope::Read)
    }
    fn can_admin(&self) -> bool {
        self.scopes.contains(&Scope::Admin)
    }
    fn can_start(&self) -> bool {
        self.start_access
    }
    fn can_security(&self) -> bool {
        self.scopes.contains(&Scope::Security)
    }
}

// All page/action routes are registered here, beside their CLI equivalent.
// Static resources carry no view or action and have their own fallback route.
#[derive(Clone)]
struct PageRoute {
    path: &'static str,
    api: &'static str,
    scope: Option<Scope>,
    cli: &'static [&'static str],
    method: Method,
    view: View,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    Read,
    Security,
    Act,
    Run,
    Admin,
    /// Upload only the token holder's own Run metrics summary and Plan
    /// usage; never a person's scope (ADR 0026, #2036 Q4.2).
    Report,
}

impl Scope {
    /// The five scopes a person on the sign-in list can hold.
    pub(crate) const PERSON: [Self; 5] = [
        Self::Read,
        Self::Security,
        Self::Act,
        Self::Run,
        Self::Admin,
    ];

    /// Every scope a token can carry: a person's five and `report`.
    pub(crate) const TOKEN: [Self; 6] = [
        Self::Read,
        Self::Security,
        Self::Act,
        Self::Run,
        Self::Admin,
        Self::Report,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Security => "security",
            Self::Act => "act",
            Self::Run => "run",
            Self::Admin => "admin",
            Self::Report => "report",
        }
    }

    /// A person's scopes, from a comma-separated list.
    pub(crate) fn parse(value: &str) -> Result<Vec<Self>> {
        Self::parse_from(value, &Self::PERSON)
    }

    /// A token's scopes: a person's, or `report` alone.
    pub(crate) fn parse_token(value: &str) -> Result<Vec<Self>> {
        let scopes = Self::parse_from(value, &Self::TOKEN)?;
        ensure!(
            !scopes.contains(&Self::Report) || scopes.len() == 1,
            "the report scope cannot be combined with other scopes"
        );
        Ok(scopes)
    }

    fn parse_from(value: &str, known: &[Self]) -> Result<Vec<Self>> {
        let expected = known
            .iter()
            .map(|scope| scope.name())
            .collect::<Vec<_>>()
            .join(",");
        let mut scopes = Vec::new();
        for name in value.split(',').filter(|_| !value.is_empty()) {
            let scope = known
                .iter()
                .copied()
                .find(|scope| scope.name() == name)
                .with_context(|| format!("unknown scope {name:?}; expected {expected}"))?;
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        Ok(scopes)
    }
}

#[derive(Clone, Copy)]
enum View {
    Help,
    Version,
    Processes,
    Process,
    CheckProcess,
    Evals,
    TouchedEvals,
    VerifyEval,
    CheckRunner,
    OtherAccounts,
    SetOtherAccounts,
    EmailTest,
    RenameExperiment,
    RecordDifficulty,
    PendingRechecks,
    Recheck,
    DecideLeak,
    Update,
    RunUpdate,
    ImportReplays,
    ProposeProcess,
    Config,
    ConfigSetting,
    SetConfig,
    Whoami,
    OpenApi,
    BugOrigins,
    SettleBugOrigin,
    Scores,
    HumanScores,
    Experiments,
    Experiment,
    ExperimentSession,
    ExperimentPair,
    MergeCalls,
    PairPreference,
    ApproveEvalTask,
    CronJobs,
    LaunchDirectories,
    StartPage,
    StartRun,
    StartOptions,
    FleetRun,
    Resources,
    ResourceStatus,
    StewardCheck,
    StewardAction,
    Metrics,
    ReportMetrics,
    PlanUsage,
    ClearPlanUsage,
    ReportPlanUsage,
    Inbox,
    Inspect,
    Spans,
    Log,
    Changes,
    Logs,
    CommandLogs,
    Reader,
    LogStream,
    ConsoleLog,
    Account,
    SignOut,
    SignInPage,
    SignIn,
    Look,
    Themes,
    Theme,
    ThemeImport,
    ThemeExport,
    Sections,
    StopPage,
    Stop,
    Dismiss,
    UndoDismissal,
    SetPasswordPage,
    SendCode,
    SetPassword,
}

impl PageRoute {
    // Account setup stays CLI/page-only; streaming is not part of v1.
    fn serves_api(&self) -> bool {
        matches!(
            self.view,
            View::Help
                | View::Version
                | View::Processes
                | View::Process
                | View::CheckProcess
                | View::Evals
                | View::TouchedEvals
                | View::VerifyEval
                | View::CheckRunner
                | View::OtherAccounts
                | View::SetOtherAccounts
                | View::EmailTest
                | View::RenameExperiment
                | View::RecordDifficulty
                | View::PendingRechecks
                | View::Recheck
                | View::DecideLeak
                | View::Whoami
                | View::Update
                | View::RunUpdate
                | View::ImportReplays
                | View::ProposeProcess
                | View::Config
                | View::ConfigSetting
                | View::SetConfig
                | View::BugOrigins
                | View::OpenApi
                | View::Scores
                | View::Experiments
                | View::Experiment
                | View::ExperimentSession
                | View::ExperimentPair
                | View::MergeCalls
                | View::PairPreference
                | View::CronJobs
                | View::LaunchDirectories
                | View::StartRun
                | View::StartOptions
                | View::Resources
                | View::ResourceStatus
                | View::StewardCheck
                | View::StewardAction
                | View::Metrics
                | View::ReportMetrics
                | View::PlanUsage
                | View::ClearPlanUsage
                | View::ReportPlanUsage
                | View::Inbox
                | View::Inspect
                | View::Spans
                | View::Log
                | View::Logs
                | View::CommandLogs
                | View::Reader
                | View::ConsoleLog
                | View::Look
                | View::Themes
                | View::ThemeImport
                | View::ThemeExport
                | View::Stop
                | View::Dismiss
                | View::UndoDismissal
                | View::HumanScores
                | View::SettleBugOrigin
                | View::ApproveEvalTask
                | View::Theme
                | View::Sections
        )
    }
}

const PAGES: &[PageRoute] = &[
    PageRoute {
        path: "/api/v1/help",
        api: "/api/v1/help",
        scope: Some(Scope::Read),
        cli: &["thirdshift help"],
        method: Method::GET,
        view: View::Help,
    },
    PageRoute {
        path: "/api/v1/version",
        api: "/api/v1/version",
        scope: Some(Scope::Read),
        cli: &["thirdshift version"],
        method: Method::GET,
        view: View::Version,
    },
    PageRoute {
        path: "/api/v1/processes",
        api: "/api/v1/processes",
        scope: Some(Scope::Read),
        cli: &["thirdshift process list"],
        method: Method::GET,
        view: View::Processes,
    },
    PageRoute {
        path: "/api/v1/processes/{name}",
        api: "/api/v1/processes/{name}",
        scope: Some(Scope::Read),
        cli: &["thirdshift process show inspect"],
        method: Method::GET,
        view: View::Process,
    },
    PageRoute {
        path: "/api/v1/processes/check",
        api: "/api/v1/processes/check",
        scope: Some(Scope::Run),
        cli: &["thirdshift process check inspect"],
        method: Method::POST,
        view: View::CheckProcess,
    },
    PageRoute {
        path: "/api/v1/evals",
        api: "/api/v1/evals",
        scope: Some(Scope::Read),
        cli: &["thirdshift evals list --json"],
        method: Method::GET,
        view: View::Evals,
    },
    PageRoute {
        path: "/api/v1/evals/touched",
        api: "/api/v1/evals/touched",
        scope: Some(Scope::Read),
        cli: &["thirdshift evals touched src/main.rs"],
        method: Method::POST,
        view: View::TouchedEvals,
    },
    PageRoute {
        path: "/api/v1/evals/verify",
        api: "/api/v1/evals/verify",
        scope: Some(Scope::Read),
        cli: &["thirdshift evals verify repository 0123456789012345678901234567890123456789"],
        method: Method::POST,
        view: View::VerifyEval,
    },
    PageRoute {
        path: "/api/v1/evals/check-runner",
        api: "/api/v1/evals/check-runner",
        scope: Some(Scope::Run),
        cli: &[
            "thirdshift evals check-runner fixture --json",
            "thirdshift evals check-runner fixture --suite process --task fixture --json",
        ],
        method: Method::POST,
        view: View::CheckRunner,
    },
    PageRoute {
        path: "/api/v1/other-accounts",
        api: "/api/v1/other-accounts",
        scope: Some(Scope::Read),
        cli: &["thirdshift console other-accounts --json"],
        method: Method::GET,
        view: View::OtherAccounts,
    },
    PageRoute {
        path: "/api/v1/other-accounts",
        api: "/api/v1/other-accounts",
        scope: Some(Scope::Admin),
        cli: &["thirdshift console other-accounts readable --json"],
        method: Method::POST,
        view: View::SetOtherAccounts,
    },
    PageRoute {
        path: "/api/v1/email-test",
        api: "/api/v1/email-test",
        scope: Some(Scope::Admin),
        cli: &["thirdshift email-test"],
        method: Method::POST,
        view: View::EmailTest,
    },
    PageRoute {
        path: "/api/v1/experiments/{id}/name",
        api: "/api/v1/experiments/{id}/name",
        scope: Some(Scope::Admin),
        cli: &["thirdshift experiments id --name name --json"],
        method: Method::POST,
        view: View::RenameExperiment,
    },
    PageRoute {
        path: "/api/v1/experiments/{id}/difficulty",
        api: "/api/v1/experiments/{id}/difficulty",
        scope: Some(Scope::Admin),
        cli: &["thirdshift experiments id --record-difficulty --json"],
        method: Method::POST,
        view: View::RecordDifficulty,
    },
    PageRoute {
        path: "/api/v1/experiments/{id}/rechecks",
        api: "/api/v1/experiments/{id}/rechecks",
        scope: Some(Scope::Read),
        cli: &["thirdshift recheck id --pending --json"],
        method: Method::GET,
        view: View::PendingRechecks,
    },
    PageRoute {
        path: "/api/v1/experiments/{id}/rechecks",
        api: "/api/v1/experiments/{id}/rechecks",
        scope: Some(Scope::Act),
        cli: &[
            "thirdshift recheck id trial pass --reason reviewed --json",
            "thirdshift recheck id --batch fingerprint fail --reason reviewed --json",
        ],
        method: Method::POST,
        view: View::Recheck,
    },
    PageRoute {
        path: "/api/v1/runs",
        api: "/api/v1/runs",
        scope: Some(Scope::Run),
        cli: &[
            "thirdshift https://github.com/acme/widgets/issues/7",
            "thirdshift architect",
            "thirdshift pickup",
            "thirdshift secure",
            "thirdshift review https://github.com/acme/widgets/pull/1",
            "thirdshift fix https://github.com/acme/widgets/pull/1",
            "thirdshift process inspect issue 7",
            "thirdshift skill to-spec",
            "thirdshift score",
            "thirdshift triage",
            "thirdshift experiment HEAD",
            "thirdshift release 1.2.3",
        ],
        method: Method::POST,
        view: View::StartRun,
    },
    PageRoute {
        path: "/api/v1/start",
        api: "/api/v1/start",
        scope: Some(Scope::Run),
        cli: &["thirdshift experiment HEAD", "thirdshift release 1.2.3"],
        method: Method::POST,
        view: View::StartRun,
    },
    PageRoute {
        path: "/experiments/{id}/leaks/{hit}",
        api: "/api/v1/experiments/{id}/leaks/{hit}",
        scope: Some(Scope::Act),
        cli: &["thirdshift experiments id --leak hit confirm --reason reviewed --json"],
        method: Method::POST,
        view: View::DecideLeak,
    },
    PageRoute {
        path: "/api/v1/launch-directories",
        api: "/api/v1/launch-directories",
        scope: Some(Scope::Read),
        cli: &["thirdshift launch-directories --json"],
        method: Method::GET,
        view: View::LaunchDirectories,
    },
    PageRoute {
        path: "/start",
        api: "",
        scope: None,
        cli: &[
            "thirdshift start acme/widgets 7",
            "thirdshift release 1.2.3",
        ],
        method: Method::GET,
        view: View::StartPage,
    },
    PageRoute {
        path: "/api/v1/start-options",
        api: "/api/v1/start-options",
        scope: Some(Scope::Run),
        cli: &["thirdshift start --options --json"],
        method: Method::GET,
        view: View::StartOptions,
    },
    PageRoute {
        path: "/fleet/runs",
        api: "",
        scope: None,
        cli: &["thirdshift start acme/widgets 7 --machine server"],
        method: Method::POST,
        view: View::FleetRun,
    },
    PageRoute {
        path: "/update",
        api: "/api/v1/update",
        scope: Some(Scope::Admin),
        cli: &["thirdshift update --check --json"],
        method: Method::GET,
        view: View::Update,
    },
    PageRoute {
        path: "/update",
        api: "/api/v1/update",
        scope: Some(Scope::Admin),
        cli: &["thirdshift update --json"],
        method: Method::POST,
        view: View::RunUpdate,
    },
    PageRoute {
        path: "/evals/import-replays",
        api: "/api/v1/evals/import-replays",
        scope: Some(Scope::Admin),
        cli: &["thirdshift evals import-replays"],
        method: Method::POST,
        view: View::ImportReplays,
    },
    PageRoute {
        path: "/evals/propose-process",
        api: "/api/v1/evals/propose-process",
        scope: Some(Scope::Admin),
        cli: &["thirdshift evals propose-process repository"],
        method: Method::POST,
        view: View::ProposeProcess,
    },
    PageRoute {
        path: "/config",
        api: "/api/v1/config",
        scope: Some(Scope::Admin),
        cli: &["thirdshift config --json"],
        method: Method::GET,
        view: View::Config,
    },
    PageRoute {
        path: "/config/{key}",
        api: "/api/v1/config/{key}",
        scope: Some(Scope::Admin),
        cli: &["thirdshift config spec.parallel --json"],
        method: Method::GET,
        view: View::ConfigSetting,
    },
    PageRoute {
        path: "/config/{key}",
        api: "/api/v1/config/{key}",
        scope: Some(Scope::Admin),
        cli: &["thirdshift config spec.parallel 3 --json"],
        method: Method::POST,
        view: View::SetConfig,
    },
    PageRoute {
        path: "/whoami",
        api: "/api/v1/whoami",
        scope: None,
        cli: &["thirdshift console whoami --json"],
        method: Method::GET,
        view: View::Whoami,
    },
    PageRoute {
        path: "/api/v1/openapi.json",
        api: "/api/v1/openapi.json",
        scope: Some(Scope::Read),
        cli: &["thirdshift console openapi"],
        method: Method::GET,
        view: View::OpenApi,
    },
    PageRoute {
        path: "/metrics",
        api: "/api/v1/metrics",
        scope: Some(Scope::Read),
        cli: &["thirdshift metrics --json"],
        method: Method::GET,
        view: View::Metrics,
    },
    // The receiving end of `metrics --push`: a `report` token uploads its
    // holder's own summary, and nothing else (ADR 0026, #2036 Q4.2).
    PageRoute {
        path: "/api/v1/metrics/report",
        api: "/api/v1/metrics/report",
        scope: Some(Scope::Report),
        cli: &["thirdshift metrics --push"],
        method: Method::POST,
        view: View::ReportMetrics,
    },
    PageRoute {
        path: "/plan-usage",
        api: "/api/v1/plan-usage",
        scope: Some(Scope::Read),
        cli: &[
            "thirdshift plan-usage --json",
            "thirdshift plan-usage --fleet --json",
            "thirdshift plan-usage --machine other --json",
            "thirdshift plan-usage --local --json",
        ],
        method: Method::GET,
        view: View::PlanUsage,
    },
    PageRoute {
        path: "/plan-usage/clear",
        api: "/api/v1/plan-usage/clear",
        scope: Some(Scope::Act),
        cli: &[
            "thirdshift plan-usage --clear --json",
            "thirdshift plan-usage --clear agy --json",
        ],
        method: Method::POST,
        view: View::ClearPlanUsage,
    },
    // The receiving end of `plan-usage --push` and the push after each
    // Command: a `report` token uploads its holder's own Plan usage view.
    PageRoute {
        path: "/api/v1/plan-usage/report",
        api: "/api/v1/plan-usage/report",
        scope: Some(Scope::Report),
        cli: &["thirdshift plan-usage --push"],
        method: Method::POST,
        view: View::ReportPlanUsage,
    },
    PageRoute {
        path: "/bug-origins",
        api: "/api/v1/bug-origins",
        scope: Some(Scope::Read),
        cli: &["thirdshift bug-origins --json"],
        method: Method::GET,
        view: View::BugOrigins,
    },
    PageRoute {
        path: "/bug-origins/settle",
        api: "/api/v1/bug-origins/settle",
        scope: Some(Scope::Act),
        cli: &[
            "thirdshift bug-origins 8 --confirm --json",
            "thirdshift bug-origins 8 --correct 24 --json",
            "thirdshift bug-origins 8 --none --json",
        ],
        method: Method::POST,
        view: View::SettleBugOrigin,
    },
    PageRoute {
        path: "/scores",
        api: "/api/v1/scores",
        scope: Some(Scope::Read),
        cli: &["thirdshift scores --json", "thirdshift scores 23 --json"],
        method: Method::GET,
        view: View::Scores,
    },
    PageRoute {
        path: "/scores/mine",
        api: "/api/v1/scores/mine",
        scope: Some(Scope::Act),
        cli: &["thirdshift scores 23 --mine --json"],
        method: Method::POST,
        view: View::HumanScores,
    },
    PageRoute {
        path: "/experiments/proposals/{suite}/{task}/approve",
        api: "/api/v1/experiments/proposals/{suite}/{task}/approve",
        scope: Some(Scope::Act),
        cli: &["thirdshift evals approve suite task --json"],
        method: Method::POST,
        view: View::ApproveEvalTask,
    },
    PageRoute {
        path: "/experiments/{id}/sessions/{session}",
        api: "/api/v1/experiments/{id}/sessions/{session}",
        scope: Some(Scope::Read),
        cli: &["thirdshift experiments id --session session --json"],
        method: Method::GET,
        view: View::ExperimentSession,
    },
    PageRoute {
        path: "/experiments/{id}/pairs/{pair}",
        api: "/api/v1/experiments/{id}/pairs/{pair}",
        scope: Some(Scope::Read),
        cli: &["thirdshift experiments id --pair pair --json"],
        method: Method::GET,
        view: View::ExperimentPair,
    },
    PageRoute {
        path: "/experiments/{id}/pairs/{pair}/merge",
        api: "/api/v1/experiments/{id}/pairs/{pair}/merge",
        scope: Some(Scope::Act),
        cli: &["thirdshift experiments id --pair pair --merge ready not-ready --json"],
        method: Method::POST,
        view: View::MergeCalls,
    },
    PageRoute {
        path: "/experiments/{id}/pairs/{pair}/preference",
        api: "/api/v1/experiments/{id}/pairs/{pair}/preference",
        scope: Some(Scope::Act),
        cli: &["thirdshift experiments id --pair pair --prefer a --rubric scope=tie --json"],
        method: Method::POST,
        view: View::PairPreference,
    },
    PageRoute {
        path: "/experiments",
        api: "/api/v1/experiments",
        scope: Some(Scope::Read),
        cli: &["thirdshift experiments --json"],
        method: Method::GET,
        view: View::Experiments,
    },
    PageRoute {
        path: "/experiments/{id}",
        api: "/api/v1/experiments/{id}",
        scope: Some(Scope::Read),
        cli: &["thirdshift experiments id --json"],
        method: Method::GET,
        view: View::Experiment,
    },
    PageRoute {
        path: "/dismiss",
        api: "/api/v1/dismiss",
        scope: Some(Scope::Act),
        cli: &[
            "thirdshift dismiss widgets#7",
            "thirdshift dismiss widgets#7 --json",
        ],
        method: Method::POST,
        view: View::Dismiss,
    },
    PageRoute {
        path: "/dismiss/undo",
        api: "/api/v1/dismiss/undo",
        scope: Some(Scope::Act),
        cli: &[
            "thirdshift dismiss widgets#7 --undo",
            "thirdshift dismiss widgets#7 --undo --json",
        ],
        method: Method::POST,
        view: View::UndoDismissal,
    },
    PageRoute {
        path: "/resources",
        api: "/api/v1/resources",
        scope: Some(Scope::Read),
        cli: &["thirdshift resources --json"],
        method: Method::GET,
        view: View::Resources,
    },
    PageRoute {
        path: "/resources/status",
        api: "/api/v1/resources/status",
        scope: Some(Scope::Read),
        cli: &["thirdshift resources --json"],
        method: Method::GET,
        view: View::ResourceStatus,
    },
    PageRoute {
        path: "/api/v1/steward/check",
        api: "/api/v1/steward/check",
        scope: Some(Scope::Read),
        cli: &["thirdshift steward --check --json"],
        method: Method::GET,
        view: View::StewardCheck,
    },
    PageRoute {
        path: "/api/v1/steward/action",
        api: "/api/v1/steward/action",
        scope: Some(Scope::Read),
        cli: &[],
        method: Method::POST,
        view: View::StewardAction,
    },
    PageRoute {
        path: "/cronjobs",
        api: "/api/v1/cronjobs",
        scope: Some(Scope::Read),
        cli: &["thirdshift cronjobs --json"],
        method: Method::GET,
        view: View::CronJobs,
    },
    PageRoute {
        path: "/themes",
        api: "/api/v1/themes",
        scope: Some(Scope::Read),
        cli: &["thirdshift console theme list --json"],
        method: Method::GET,
        view: View::Themes,
    },
    PageRoute {
        path: "/themes",
        api: "/api/v1/themes",
        scope: Some(Scope::Admin),
        cli: &["thirdshift console theme import theme.json"],
        method: Method::POST,
        view: View::ThemeImport,
    },
    PageRoute {
        path: "/themes/{name}",
        api: "/api/v1/themes/{name}",
        scope: Some(Scope::Read),
        cli: &["thirdshift console theme export focus-auto"],
        method: Method::GET,
        view: View::ThemeExport,
    },
    PageRoute {
        path: "/look",
        api: "/api/v1/look",
        scope: Some(Scope::Read),
        cli: &["thirdshift console sections --json"],
        method: Method::GET,
        view: View::Look,
    },
    PageRoute {
        path: "/theme",
        api: "/api/v1/theme",
        scope: Some(Scope::Act),
        cli: &["thirdshift console theme focus-auto --json"],
        method: Method::POST,
        view: View::Theme,
    },
    PageRoute {
        path: "/sections",
        api: "/api/v1/sections",
        scope: Some(Scope::Act),
        cli: &["thirdshift console sections --hide done --json"],
        method: Method::POST,
        view: View::Sections,
    },
    PageRoute {
        path: "/stop",
        api: "/api/v1/stop",
        scope: Some(Scope::Act),
        cli: &[
            "thirdshift stop widgets#7",
            "thirdshift stop widgets#7 --requeue",
            "thirdshift stop widgets#7 --json",
            "thirdshift stop widgets#7 --requeue --json",
        ],
        method: Method::GET,
        view: View::StopPage,
    },
    PageRoute {
        path: "/stop",
        api: "/api/v1/stop",
        scope: Some(Scope::Act),
        cli: &[
            "thirdshift stop widgets#7",
            "thirdshift stop widgets#7 --requeue",
            "thirdshift stop widgets#7 --json",
            "thirdshift stop widgets#7 --requeue --json",
        ],
        method: Method::POST,
        view: View::Stop,
    },
    PageRoute {
        path: "/set-password",
        api: "/api/v1/set-password",
        scope: Some(Scope::Act),
        cli: &["thirdshift console password"],
        method: Method::GET,
        view: View::SetPasswordPage,
    },
    PageRoute {
        path: "/set-password/code",
        api: "/api/v1/set-password/code",
        scope: Some(Scope::Act),
        cli: &["thirdshift console password"],
        method: Method::POST,
        view: View::SendCode,
    },
    PageRoute {
        path: "/set-password",
        api: "/api/v1/set-password",
        scope: Some(Scope::Act),
        cli: &["thirdshift console password"],
        method: Method::POST,
        view: View::SetPassword,
    },
    PageRoute {
        path: "/waterfall",
        api: "/api/v1/waterfall",
        scope: Some(Scope::Read),
        cli: &[
            "thirdshift show widgets#7 --spans --json",
            "thirdshift show widgets#7 --json",
            "thirdshift logs widgets#7",
        ],
        method: Method::GET,
        view: View::Inbox,
    },
    PageRoute {
        path: "/spans",
        api: "/api/v1/spans",
        scope: Some(Scope::Read),
        cli: &[
            "thirdshift show widgets#7 --spans --json",
            "thirdshift show widgets#7 --span id --json",
        ],
        method: Method::GET,
        view: View::Spans,
    },
    PageRoute {
        path: "/lanes",
        api: "/api/v1/lanes",
        scope: Some(Scope::Read),
        cli: &["thirdshift status --local --all --json"],
        method: Method::GET,
        view: View::Inbox,
    },
    PageRoute {
        path: "/stages",
        api: "/api/v1/stages",
        scope: Some(Scope::Read),
        cli: &["thirdshift status --local --all --json"],
        method: Method::GET,
        view: View::Inbox,
    },
    PageRoute {
        path: "/",
        api: "/api/v1/status",
        scope: Some(Scope::Read),
        cli: &[
            "thirdshift status --local",
            "thirdshift status --local --json",
            "thirdshift status --local --group needs-you --json",
        ],
        method: Method::GET,
        view: View::Inbox,
    },
    PageRoute {
        path: "/events",
        api: "/api/v1/events",
        scope: Some(Scope::Read),
        cli: &["thirdshift status --local"],
        method: Method::GET,
        view: View::Changes,
    },
    PageRoute {
        path: "/history",
        api: "/api/v1/history",
        scope: Some(Scope::Read),
        cli: &["thirdshift status --local --all --json"],
        method: Method::GET,
        view: View::Inbox,
    },
    PageRoute {
        path: "/security",
        api: "/api/v1/security",
        scope: Some(Scope::Security),
        cli: &["thirdshift status --local --all --json"],
        method: Method::GET,
        view: View::Inbox,
    },
    PageRoute {
        path: "/peek",
        api: "/api/v1/peek",
        scope: Some(Scope::Read),
        cli: &["thirdshift show widgets#7 --json"],
        method: Method::GET,
        view: View::Inspect,
    },
    PageRoute {
        path: "/log",
        api: "/api/v1/log",
        scope: Some(Scope::Read),
        cli: &[
            "thirdshift logs widgets#7 --json",
            "thirdshift logs widgets#7 --session implement --json",
            "thirdshift logs widgets#7 --tail --json",
        ],
        method: Method::GET,
        view: View::Log,
    },
    PageRoute {
        path: "/logs",
        api: "/api/v1/logs",
        scope: Some(Scope::Read),
        cli: &["thirdshift logs --json"],
        method: Method::GET,
        view: View::Logs,
    },
    PageRoute {
        path: "/logs/command/{id}",
        api: "/api/v1/logs/command/{id}",
        scope: Some(Scope::Read),
        cli: &["thirdshift logs --command id --json"],
        method: Method::GET,
        view: View::CommandLogs,
    },
    PageRoute {
        path: "/logs/{id}",
        api: "/api/v1/logs/{id}",
        scope: Some(Scope::Read),
        cli: &["thirdshift logs --file id --json"],
        method: Method::GET,
        view: View::Reader,
    },
    PageRoute {
        path: "/logs/{id}/stream/{offset}",
        api: "/api/v1/logs/{id}/stream/{offset}",
        scope: Some(Scope::Read),
        cli: &["thirdshift logs --file id --follow"],
        method: Method::GET,
        view: View::LogStream,
    },
    PageRoute {
        path: "/console-log",
        api: "/api/v1/console-log",
        scope: Some(Scope::Read),
        cli: &["thirdshift console log --json"],
        method: Method::GET,
        view: View::ConsoleLog,
    },
    PageRoute {
        path: "/account",
        api: "/api/v1/account",
        scope: None,
        cli: &["thirdshift console sign-out"],
        method: Method::GET,
        view: View::Account,
    },
    PageRoute {
        path: "/sign-out",
        api: "/api/v1/sign-out",
        scope: None,
        cli: &["thirdshift console sign-out"],
        method: Method::POST,
        view: View::SignOut,
    },
    // CLI account access is authorized by the terminal's Unix account. HTTP
    // establishes that access with the password set by this paired command.
    PageRoute {
        path: "/sign-in",
        api: "/api/v1/sign-in",
        scope: Some(Scope::Act),
        cli: &["thirdshift console password"],
        method: Method::GET,
        view: View::SignInPage,
    },
    PageRoute {
        path: "/sign-in",
        api: "/api/v1/sign-in",
        scope: Some(Scope::Act),
        cli: &["thirdshift console password"],
        method: Method::POST,
        view: View::SignIn,
    },
];

pub fn serve(no_sign_in: bool) -> Result<()> {
    crate::config::console::set_theme_warning_reporter(look::log_theme_fallback);
    let config = UserConfig::load()?;
    ensure!(
        no_sign_in || !config.console.allowed_emails.is_empty(),
        "console.allowed_emails is empty; configure allowed addresses or use --no-sign-in on localhost"
    );
    if !no_sign_in {
        accounts::Accounts::load()?;
    }
    let executable = restart::Executable::current()?;
    let assets = assets::Development::from_environment()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, config.console.port))
            .await
            .context("can't listen for the Console on localhost")?;
        let watched = executable.clone();
        let (changes, notifier, observer) = changes::observe(&config, &executable, &assets)?;
        let github = github::follow();
        let fleet = fleet_inbox::Fleet::new(notifier.clone());
        let fleet_poller = fleet.follow();
        let mut control = changes.clone();
        println!("http://{}", listener.local_addr()?);
        std::io::stdout().flush()?;
        axum::serve(
            listener,
            router(no_sign_in, changes)
                .layer(axum::Extension(notifier))
                .layer(axum::Extension(assets))
                .layer(axum::Extension(fleet))
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let mut accounts_revision = 0;
            loop {
                if control.changed().await.is_err() {
                    break;
                }
                if watched.changed() {
                    break;
                }
                // Revoke removed accounts even when nobody makes a request,
                // so re-adding an address cannot revive its old sessions.
                let revision = control.borrow_and_update().accounts;
                if !no_sign_in && revision != accounts_revision {
                    accounts_revision = revision;
                    match tokio::task::spawn_blocking(|| accounts::Accounts::load().map(drop)).await
                    {
                        Ok(Ok(())) => {}
                        error => {
                            eprintln!("thirdshift Console: can't reconcile allowlist: {error:?}")
                        }
                    }
                }
            }
            // Dropping the sole sender closes every SSE response before
            // graceful shutdown waits for the connections to finish.
            crate::interrupt::request();
            observer.abort();
            let _ = observer.await;
            github.abort();
            let _ = github.await;
            fleet_poller.abort();
            let _ = fleet_poller.await;
        })
        .await
        .context("Console server failed")?;
        Ok::<_, anyhow::Error>(())
    })?;
    // Drop the runtime (and its sockets) before replacing the process.
    drop(runtime);
    executable.exec()
}

fn router(no_sign_in: bool, changes: changes::Receiver) -> Router {
    let mut router = Router::new();
    for page in PAGES {
        let path = page.path;
        let handler = match (&page.view, page.method.clone()) {
            (View::Help, Method::GET) => get(commands::help),
            (View::Version, Method::GET) => get(commands::version),
            (View::Processes, Method::GET) => get(commands::processes),
            (View::Process, Method::GET) => get(commands::process),
            (View::CheckProcess, Method::POST) => post(start::check_process),
            (View::Evals, Method::GET) => get(commands::evals),
            (View::TouchedEvals, Method::POST) => post(commands::touched),
            (View::VerifyEval, Method::POST) => post(commands::verify),
            (View::CheckRunner, Method::POST) => post(evals::check_runner),
            (View::OtherAccounts, Method::GET) => get(commands::other_accounts),
            (View::SetOtherAccounts, Method::POST) => post(commands::set_other_accounts),
            (View::EmailTest, Method::POST) => post(commands::email_test),
            (View::RenameExperiment, Method::POST) => post(commands::rename),
            (View::RecordDifficulty, Method::POST) => post(commands::difficulty),
            (View::PendingRechecks, Method::GET) => get(commands::pending),
            (View::Recheck, Method::POST) => post(commands::recheck),
            (View::DecideLeak, Method::POST) => post(experiments::decide_leak),
            (View::Update, Method::GET) => get(update::show),
            (View::RunUpdate, Method::POST) => post(update::run),
            (View::ImportReplays, Method::POST) => post(evals::import_replays),
            (View::ProposeProcess, Method::POST) => post(evals::propose_process),
            (View::Config, Method::GET) => get(user_config::show),
            (View::ConfigSetting, Method::GET) => get(user_config::one),
            (View::SetConfig, Method::POST) => post(user_config::set),
            (View::Whoami, Method::GET) => get(identity::show),
            (View::OpenApi, Method::GET) => get(openapi::serve),
            (View::Experiments, Method::GET) => get(experiments::index),
            (View::Experiment, Method::GET) => get(experiments::detail),
            (View::ExperimentSession, Method::GET) => get(experiments::session),
            (View::ExperimentPair, Method::GET) => get(experiments::pair),
            (View::MergeCalls, Method::POST) => post(experiments::merge_calls),
            (View::PairPreference, Method::POST) => post(experiments::preference),
            (View::ApproveEvalTask, Method::POST) => post(experiments::approve),
            (View::CronJobs, Method::GET) => get(cronjobs::show),
            (View::LaunchDirectories, Method::GET) => get(known_launch_directories),
            (View::StartPage, Method::GET) => get(start_controls::show),
            (View::StartRun, Method::POST) => post(start::submit),
            (View::StartOptions, Method::GET) => get(start_controls::options),
            (View::FleetRun, Method::POST) => post(fleet_control::submit),
            (View::Scores, Method::GET) => get(scoring::show),
            (View::HumanScores, Method::POST) => post(scoring::submit),
            (View::BugOrigins, Method::GET) => get(bug_origins::show),
            (View::SettleBugOrigin, Method::POST) => post(bug_origins::submit),
            (View::Resources, Method::GET) => get(resources::show),
            (View::ResourceStatus, Method::GET) => get(resources::status),
            (View::StewardCheck, Method::GET) => get(commands::steward_check),
            (View::StewardAction, Method::POST) => post(commands::steward_action),
            (View::Metrics, Method::GET) => get(metrics::show),
            // A summary outgrows the Console's 16 KiB form limit.
            (View::ReportMetrics, Method::POST) => {
                post(metrics::receive).layer(DefaultBodyLimit::max(metrics::REPORT_LIMIT))
            }
            (View::PlanUsage, Method::GET) => get(plan_usage::show),
            (View::ClearPlanUsage, Method::POST) => post(plan_usage::clear),
            (View::ReportPlanUsage, Method::POST) => {
                post(plan_usage::receive).layer(DefaultBodyLimit::max(plan_usage::REPORT_LIMIT))
            }
            (View::Inbox, Method::GET) => {
                get(move |viewer, format, fleet, query| inbox(path, viewer, format, fleet, query))
            }
            (View::Inspect, Method::GET) => get(inspect),
            (View::Spans, Method::GET) => get(waterfall::data),
            (View::Log, Method::GET) => get(log),
            (View::Changes, Method::GET) => get(live::events),
            (View::Logs, Method::GET) => get(logs::index),
            (View::CommandLogs, Method::GET) => get(logs::command),
            (View::Reader, Method::GET) => get(logs::reader),
            (View::LogStream, Method::GET) => get(logs::stream),
            (View::ConsoleLog, Method::GET) => get(auth::log),
            (View::Account, Method::GET) => get(auth::account),
            (View::SignOut, Method::POST) => post(auth::sign_out),
            (View::SignInPage, Method::GET) => get(auth::sign_in_page),
            (View::SignIn, Method::POST) => post(auth::sign_in),
            (View::Look, Method::GET) => get(look::get),
            (View::Themes, Method::GET) => get(look::list_themes),
            (View::Theme, Method::POST) => post(look::set_theme),
            (View::ThemeImport, Method::POST) => post(look::import_document),
            (View::ThemeExport, Method::GET) => get(look::export_document),
            (View::Sections, Method::POST) => post(look::set_sections),
            (View::StopPage, Method::GET) => get(stop::show),
            (View::Stop, Method::POST) => post(stop::submit),
            (View::Dismiss, Method::POST) => post(dismiss::submit),
            (View::UndoDismissal, Method::POST) => post(dismiss::undo),
            (View::SetPasswordPage, Method::GET) => get(auth::set_password_page),
            (View::SendCode, Method::POST) => post(auth::code),
            (View::SetPassword, Method::POST) => post(auth::set_password),
            _ => unreachable!("unknown Console page method"),
        }
        .route_layer(middleware::from_fn(auth::csrf_guard));
        if page.serves_api() {
            assert!(
                page.scope.is_some() || matches!(page.view, View::Whoami),
                "API route needs a scope"
            );
            let api_handler = handler.clone().layer(axum::Extension(api::Format::Json));
            let api_handler = if matches!(page.view, View::StartRun | View::StartOptions) {
                // The request's Command chooses run or admin after this shared gate.
                api_handler.layer(middleware::from_fn(auth::require_start_scope))
            } else if let Some(scope) = page.scope {
                api_handler.layer(middleware::from_fn_with_state(scope, auth::require_scope))
            } else {
                api_handler
            };
            router = router.route(page.api, api_handler);
            if page.api == page.path {
                continue;
            }
        }
        let handler = if matches!(
            page.view,
            View::Config | View::SetConfig | View::Update | View::RunUpdate
        ) {
            // The API is admin-only; a person with read may see the page.
            handler.layer(middleware::from_fn(auth::require_config_view))
        } else if matches!(page.view, View::Look | View::Themes | View::ThemeExport) {
            handler.layer(middleware::from_fn(auth::require_look_view))
        } else if let Some(scope) = page.scope {
            handler.layer(middleware::from_fn_with_state(scope, auth::require_scope))
        } else {
            handler
        };
        router = router.route(page.path, handler);
    }
    router = router.route("/assets/{*path}", get(asset));
    router = router
        .fallback(|request: axum::extract::Request| async move {
            if api::is_path(request.uri().path()) {
                api::error(StatusCode::NOT_FOUND, "Unknown Console API endpoint.")
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        })
        .method_not_allowed_fallback(|request: axum::extract::Request| async move {
            if api::is_path(request.uri().path()) {
                api::error(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "Method not allowed for this API endpoint.",
                )
            } else {
                StatusCode::METHOD_NOT_ALLOWED.into_response()
            }
        });
    let access = auth::Access::new(no_sign_in);
    router
        .layer(axum::Extension(api::Format::Html))
        .layer(axum::Extension(changes.clone()))
        .with_state(changes)
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(access.clone(), auth::guard))
        .layer(axum::Extension(access))
        .layer(middleware::from_fn(auth::headers))
}

#[derive(Default)]
struct ReadyReview {
    hide_problems: bool,
    sort: ReadyReviewSort,
    empty_after_filter: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ReadyReviewSort {
    #[default]
    MostRecent,
    Oldest,
    ProblemsFirst,
    CiGreenFirst,
}

impl ReadyReviewSort {
    const OPTIONS: [(Self, &'static str, &'static str); 4] = [
        (Self::MostRecent, "", "Most recent first"),
        (Self::Oldest, "oldest-first", "Oldest first"),
        (
            Self::ProblemsFirst,
            "problems-first",
            "CI red or Merge conflict first",
        ),
        (Self::CiGreenFirst, "ci-green-first", "CI green first"),
    ];
}

impl ReadyReview {
    const FILTER_PARAM: &'static str = "ready_filter";
    const SORT_PARAM: &'static str = "ready_sort";
    const HIDE_PROBLEMS: &'static str = "hide-problems";

    fn from_query(query: &Option<String>) -> Self {
        let sort_value = query_value(query, Self::SORT_PARAM);
        Self {
            hide_problems: query_value(query, Self::FILTER_PARAM) == Self::HIDE_PROBLEMS,
            sort: ReadyReviewSort::OPTIONS
                .into_iter()
                .find_map(|(sort, value, _)| (value == sort_value).then_some(sort))
                .unwrap_or_default(),
            ..Self::default()
        }
    }

    fn query_pairs(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        [
            self.hide_problems
                .then_some((Self::FILTER_PARAM, Self::HIDE_PROBLEMS)),
            ReadyReviewSort::OPTIONS
                .into_iter()
                .find_map(|(sort, value, _)| {
                    (sort == self.sort && !value.is_empty()).then_some((Self::SORT_PARAM, value))
                }),
        ]
        .into_iter()
        .flatten()
    }

    fn apply(&mut self, sections: &mut [status::DisplaySection<'_>]) {
        let Some(section) = sections
            .iter_mut()
            .find(|section| section.is_ready_for_review())
        else {
            return;
        };
        if self.hide_problems {
            let had_rows = !section.rows.is_empty();
            section.rows.retain(|row| !row.needs_fix());
            self.empty_after_filter = had_rows && section.rows.is_empty();
        }
        match self.sort {
            ReadyReviewSort::Oldest => {
                section
                    .rows
                    .sort_by_key(status::DisplayRow::completion_time);
            }
            ReadyReviewSort::ProblemsFirst if !self.hide_problems => {
                section.rows.sort_by_key(|row| !row.needs_fix());
            }
            ReadyReviewSort::CiGreenFirst => {
                section
                    .rows
                    .sort_by_key(|row| row.heading_ci() != InboxCi::Green);
            }
            ReadyReviewSort::MostRecent | ReadyReviewSort::ProblemsFirst => {}
        }
    }
}

#[derive(Template)]
#[template(path = "console/inbox.html")]
struct InboxPage<'a> {
    page: PageContext,
    targets: Vec<fleet_control::Target>,
    start: Option<start_controls::Form>,
    csrf: String,
    hidden_sections: Vec<String>,
    cli: &'static str,
    inbox: &'a Inbox,
    sections: Vec<status::DisplaySection<'a>>,
    title: &'static str,
    archive: Option<status::Archive>,
    outcome: String,
    repository: String,
    repositories: Vec<String>,
    /// How many Failed Commands a Metrics failure link chose, if it chose any.
    chosen: Option<usize>,
    /// That link's query pairs, kept when History's own filters change.
    drilldown: Vec<(String, String)>,
    /// The `section` the URL asked for, as its slug.
    section: String,
    machine: String,
    group_machine_args: Option<String>,
    machines: Vec<fleet_inbox::Machine>,
    ready_review: ReadyReview,
}

impl InboxPage<'_> {
    fn hidden(&self, group: &str) -> bool {
        self.hidden_sections
            .iter()
            .any(|section| section == &slug(group))
    }

    /// An explicit visible section filters the Inbox; otherwise show Overview.
    fn folder(&self) -> &'static str {
        self.sections
            .iter()
            .find(|section| !self.hidden(section.group) && slug(section.group) == self.section)
            .map_or("overview", |section| section.group)
    }

    /// Finished sections sit folded below Working in Overview, until opened.
    fn folded_in_overview(&self, group: &str) -> bool {
        matches!(group, "done" | "resolved")
    }

    /// Without a browser choice, a section opens unless Overview folds it.
    fn opens(&self, group: &str) -> bool {
        !(self.folder() == "overview" && self.folded_in_overview(group))
    }

    /// Overview shows every visible section, so a switch needs no request.
    fn shown(&self, group: &str) -> bool {
        !self.hidden(group) && (self.folder() == group || self.folder() == "overview")
    }

    fn slug(&self, group: &str) -> String {
        slug(group)
    }

    fn group_command(&self, section: &status::DisplaySection<'_>) -> Option<String> {
        let group = section.status_group()?;
        let machine = self.group_machine_args.as_deref()?;
        Some(format!("thirdshift status --group {group}{machine}"))
    }

    fn folder_url(&self, group: &str) -> String {
        let mut url = reqwest::Url::parse("http://localhost/").expect("fixed URL");
        let mut query = url.query_pairs_mut();
        query.append_pair("section", &slug(group));
        if !self.machine.is_empty() {
            query.append_pair("machine", &self.machine);
        }
        if !self.repository.is_empty() {
            query.append_pair("repository", &self.repository);
        }
        query.extend_pairs(self.ready_review.query_pairs());
        drop(query);
        format!(
            "/{}",
            url.query()
                .map(|query| format!("?{query}"))
                .unwrap_or_default()
        )
    }
    fn needs_you(&self) -> usize {
        self.sections[0].rows.len()
    }

    fn idle(&self) -> bool {
        self.inbox.active_runs == 0
    }

    fn active_runs(&self) -> String {
        status::active_runs_text(self.inbox.active_runs)
    }

    fn waiting_review_group(&self) -> Option<&'static str> {
        self.sections
            .iter()
            .find(|section| {
                section.is_ready_for_review()
                    && (self.ready_review.empty_after_filter || !section.rows.is_empty())
            })
            .map(|section| section.group)
    }

    fn review_owners(&self, members: &[&Row]) -> Vec<String> {
        let mut owners = std::collections::BTreeSet::new();
        for member in members {
            owners.insert(match &member.account {
                Some(account) => format!("{} · {account}", member.machine),
                None => member.machine.clone(),
            });
        }
        owners.into_iter().collect()
    }

    fn review_warnings(&self, members: &[&Row]) -> Vec<&'static str> {
        let mut warnings = Vec::new();
        for ci in [InboxCi::Red, InboxCi::Unknown] {
            if members
                .iter()
                .filter_map(|member| member.pr_checks.as_ref())
                .any(|checks| checks.ci() == ci)
            {
                warnings.push(ci.label());
            }
        }
        if members
            .iter()
            .filter_map(|member| member.pr_checks.as_ref())
            .any(crate::logs::github::PullRequestChecks::has_merge_conflict)
        {
            warnings.push("Merge conflict");
        }
        if members.iter().any(|member| {
            member.stale
                || member.stale_github
                || member
                    .pr_checks
                    .as_ref()
                    .is_some_and(|checks| checks.stale_ci.is_some())
        }) {
            warnings.push("Stale or unavailable facts");
        }
        warnings
    }

    fn urgent(&self) -> bool {
        self.needs_you() > 0
    }

    fn row<'a>(&'a self, row: &'a Row, can_copy: bool) -> RowTemplate<'a> {
        RowTemplate {
            row,
            id: &row.id,
            review_member: false,
            subject_links_in_new_tab: self.archive.is_none(),
            start: self.start.as_ref(),
            csrf: &self.csrf,
            can_copy,
            can_act: self.page.can_act(),
            can_security: self.page.can_security(),
        }
    }

    fn review_single<'a>(&'a self, row: &'a Row, id: &'a str) -> RowTemplate<'a> {
        RowTemplate {
            id,
            ..self.row(row, true)
        }
    }

    fn review_member<'a>(&'a self, row: &'a Row) -> RowTemplate<'a> {
        RowTemplate {
            review_member: true,
            ..self.row(row, true)
        }
    }
}

#[derive(Template)]
#[template(path = "console/row.html")]
struct RowTemplate<'a> {
    row: &'a Row,
    id: &'a str,
    review_member: bool,
    subject_links_in_new_tab: bool,
    start: Option<&'a start_controls::Form>,
    csrf: &'a str,
    can_copy: bool,
    can_act: bool,
    can_security: bool,
}

impl RowTemplate<'_> {
    fn fix_start(&self) -> Option<start_controls::Fix> {
        self.start?.fix(self.row)
    }

    fn gist(&self) -> String {
        if !self.can_security && !self.row.findings.is_empty() {
            self.row.now_line.clone()
        } else {
            self.row.gist()
        }
    }

    fn child<'a>(&'a self, row: &'a Row) -> RowTemplate<'a> {
        RowTemplate {
            row,
            id: &row.id,
            review_member: false,
            subject_links_in_new_tab: self.subject_links_in_new_tab,
            start: self.start,
            csrf: self.csrf,
            can_copy: false,
            can_act: self.can_act,
            can_security: self.can_security,
        }
    }
}

/// A section's name as config and URLs spell it: `needs you` is `needs-you`.
fn slug(group: &str) -> String {
    group.replace(' ', "-")
}

/// How long ago `at` was, roughly, as of now.
fn age(at: &chrono::DateTime<chrono::Utc>) -> String {
    let seconds = (chrono::Utc::now() - *at).num_seconds().max(0);
    let (count, unit) = match seconds {
        0..60 => return "just now".into(),
        60..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

fn query_url(query: &Option<String>) -> reqwest::Url {
    reqwest::Url::parse(&format!(
        "http://localhost/?{}",
        query.as_deref().unwrap_or_default()
    ))
    .expect("fixed URL")
}

/// A repository filter leaves out a Command that belongs to the machine.
fn same_repository(row: Option<&str>, chosen: &str) -> bool {
    row.is_some_and(|row| row.eq_ignore_ascii_case(chosen))
}

/// A Console interval or deadline, which tests may shorten in debug builds.
fn timing(variable: &str, seconds: u64) -> std::time::Duration {
    std::env::var(variable)
        .ok()
        .filter(|_| cfg!(debug_assertions))
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|millis| *millis > 0)
        .map(std::time::Duration::from_millis)
        .unwrap_or(std::time::Duration::from_secs(seconds))
}

fn query_value(query: &Option<String>, key: &str) -> String {
    query_url(query)
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

async fn known_launch_directories() -> Response {
    api::read(api::Format::Json, || {
        Ok(axum::Json(crate::launch_directories::load()?).into_response())
    })
    .await
}

async fn inbox(
    path: &'static str,
    axum::Extension(viewer): axum::Extension<auth::Viewer>,
    axum::Extension(format): axum::Extension<api::Format>,
    axum::Extension(fleet): axum::Extension<fleet_inbox::Fleet>,
    RawQuery(query): RawQuery,
) -> Response {
    let mut requested_page = if format == api::Format::Html {
        query_value(&query, "page")
    } else {
        String::new()
    };
    if requested_page.is_empty() {
        requested_page = path.trim_start_matches('/').into();
    }
    if matches!(requested_page.as_str(), "logs" | "6") {
        return logs::index(axum::Extension(viewer), axum::Extension(format)).await;
    }
    if matches!(requested_page.as_str(), "waterfall" | "4") {
        return waterfall::show(viewer, format, query).await;
    }
    if matches!(requested_page.as_str(), "lanes" | "2" | "stages" | "3") {
        return time::show(
            viewer,
            format,
            matches!(requested_page.as_str(), "stages" | "3"),
            query,
        )
        .await;
    }
    let archive_page = match requested_page.as_str() {
        "history" | "5" => Some(status::ArchivePage::History),
        "security" | "7" => Some(status::ArchivePage::Security),
        "" | "inbox" | "1" => None,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    if matches!(archive_page, Some(status::ArchivePage::Security))
        && !viewer.scopes.contains(&Scope::Security)
    {
        return api::error(StatusCode::FORBIDDEN, "Missing scope: security");
    }
    render_page(format, archive_page, query, viewer, fleet).await
}

async fn render_page(
    format: api::Format,
    archive_page: Option<status::ArchivePage>,
    query: Option<String>,
    viewer: auth::Viewer,
    fleet: fleet_inbox::Fleet,
) -> Response {
    // The shared observations and templates stay blocking, off the async executor.
    api::read(format, move || {
        let mut groups = status::GroupFilter::default();
        if format == api::Format::Json && archive_page.is_none() {
            for (_, value) in query_url(&query)
                .query_pairs()
                .filter(|(name, _)| name == "group")
            {
                if let Err(error) = groups.add(&value) {
                    return Ok(api::error(StatusCode::BAD_REQUEST, error));
                }
            }
        }
        let config = UserConfig::load()?;
        let read = status::Read::capture(&config, false)?;
        let chosen = metrics::chosen(&config, &query)?;
        if format == api::Format::Json {
            let all = archive_page.is_some() || query_value(&query, "all") == "true";
            let mut document = read.json_with_groups(&config, all, &groups)?;
            // Only the Inbox is what an older Fleet machine reads.
            if archive_page.is_none() && query_value(&query, "machine_commands") != "true" {
                status::omit_machine_commands(&mut document);
            }
            return Ok(axum::Json(document).into_response());
        }
        let outcome = query_value(&query, "outcome");
        let repository = query_value(&query, "repository");
        let (title, cli) = match archive_page {
            Some(status::ArchivePage::History) => {
                ("History", "thirdshift status --local --all --json")
            }
            Some(status::ArchivePage::Security) => (
                "Security",
                "thirdshift status --local --all --json · thirdshift show <command> --json",
            ),
            None => ("Inbox", "thirdshift status"),
        };
        let mut inbox = read.inbox(&config)?;
        let machine = query_value(&query, "machine");
        let machines = if archive_page.is_none() {
            fleet.merge(&config, &mut inbox, &machine, viewer.fleet_person())
        } else {
            Vec::new()
        };
        // Choices include every section on the selected Machine, before
        // narrowing rows. The active-run total stays Machine-wide.
        let mut repositories: Vec<_> = inbox
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .filter_map(|row| row.repository.clone())
            .collect();
        repositories.sort_by_cached_key(|repository| repository.to_ascii_lowercase());
        repositories.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        if archive_page.is_none() && !repository.is_empty() {
            for section in &mut inbox.sections {
                section
                    .rows
                    .retain(|row| same_repository(row.repository.as_deref(), &repository));
                section.references.retain(|reference| {
                    same_repository(reference.repository.as_deref(), &repository)
                });
            }
        }
        let mut sections = inbox.display_sections();
        let mut ready_review = ReadyReview::default();
        if archive_page.is_none() {
            ready_review = ReadyReview::from_query(&query);
            ready_review.apply(&mut sections);
        }
        let targets = fleet_control::controls(&config, &viewer);
        let page = PageContext::with_start_access(&config, &viewer, !targets.is_empty());
        let group_machine_args = match machine.as_str() {
            "" => Some(String::new()),
            name if name == page.hostname => Some(" --local".into()),
            name if archive_page.is_none() && fleet::PairedMachine::load(&config, name).is_ok() => {
                shlex::try_quote(name)
                    .ok()
                    .map(|name| format!(" --machine {name}"))
            }
            _ => None,
        };
        let html = InboxPage {
            page,
            start: (archive_page.is_none() && targets.iter().any(|target| target.run))
                .then(|| start_controls::Form::fleet(&config, &viewer, &targets)),
            csrf: viewer.csrf,
            targets,
            hidden_sections: config.console.hidden_sections.clone(),
            cli,
            inbox: &inbox,
            sections,
            title,
            archive: archive_page
                .map(|page| read.archive(&config, page, &outcome, &repository, chosen.as_deref()))
                .transpose()?,
            outcome,
            repository,
            repositories,
            chosen: chosen.map(|commands| commands.len()),
            drilldown: metrics::drilldown(&query)?,
            section: query_value(&query, "section"),
            machine,
            group_machine_args,
            machines,
            ready_review,
        }
        .render()?;
        Ok(Html(html).into_response())
    })
    .await
}

async fn inspect(
    axum::Extension(viewer): axum::Extension<auth::Viewer>,
    axum::Extension(format): axum::Extension<api::Format>,
    RawQuery(query): RawQuery,
) -> Response {
    if let Some(response) = format.owning_machine(&query) {
        return response;
    }
    let command = query_value(&query, "command");
    let machine = format.fleet_machine(&query);
    let response = api::read(format, move || {
        let config = UserConfig::load()?;
        if let Some(remote) = fleet::read::Remote::select(
            &config,
            &machine,
            viewer.fleet_person().map(str::to_owned),
        )? {
            let document = remote.get(&status::inspect::url("/peek", &command, None))?;
            return format.render(document, |document| {
                let output = remote.preview(&command).ok();
                Ok(
                    peek::Peek::remote(command, document["command"].clone(), output, &remote)
                        .render()?,
                )
            });
        }
        let mut details = crate::logs::stop::inspect(&config, &command)?;
        if details.security_details && !viewer.scopes.contains(&Scope::Security) {
            return Ok(api::error(StatusCode::FORBIDDEN, "Missing scope: security"));
        }
        let document = status::inspect::envelope(details.details.clone());
        if !viewer.scopes.contains(&Scope::Act) {
            details.can_stop = false;
            details.dismissal = None;
        }
        format.render(document, |_| {
            Ok(peek::Peek::new(command, details, viewer.csrf, &config).render()?)
        })
    })
    .await;
    if format == api::Format::Html
        && !response.status().is_success()
        && response.status() != StatusCode::FORBIDDEN
        && format.fleet_machine(&query).is_empty()
    {
        (StatusCode::NOT_FOUND, "Command details are unavailable.").into_response()
    } else {
        response
    }
}

fn machine_is_local(query: &Option<String>) -> bool {
    let machine = query_value(query, "machine");
    machine.is_empty() || machine == hostname()
}

async fn log(
    axum::Extension(viewer): axum::Extension<auth::Viewer>,
    axum::Extension(format): axum::Extension<api::Format>,
    RawQuery(query): RawQuery,
) -> Response {
    if let Some(response) = format.owning_machine(&query) {
        return response;
    }
    let command = query_value(&query, "command");
    let session = query_value(&query, "session");
    let tail = query_value(&query, "tail") == "true";
    let machine = format.fleet_machine(&query);
    if !machine.is_empty() {
        return api::read(format, move || {
            let config = UserConfig::load()?;
            let remote = fleet::read::Remote::select(
                &config,
                &machine,
                viewer.fleet_person().map(str::to_owned),
            )?
            .expect("remote machine");
            logs::remote(&remote, &config, &viewer, format, &command, &session)
        })
        .await;
    }
    if format == api::Format::Json {
        if !viewer.scopes.contains(&Scope::Security) {
            let command_for_check = command.clone();
            let session_for_check = session.clone();
            match tokio::task::spawn_blocking(move || -> Result<bool> {
                let config = UserConfig::load()?;
                let path = status::inspect::log_path(
                    &config,
                    &command_for_check,
                    (!session_for_check.is_empty()).then_some(session_for_check.as_str()),
                )?;
                Ok(crate::logs::owner::security_session(&path)
                    || api::security_command(&config, &command_for_check)?)
            })
            .await
            {
                Ok(Ok(true)) => {
                    return api::error(StatusCode::FORBIDDEN, "Missing scope: security");
                }
                Ok(Ok(false)) => {}
                Ok(Err(error)) => return api::error(StatusCode::UNPROCESSABLE_ENTITY, error),
                Err(_) => {
                    return api::error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Can't read this view; check the Console's stderr.",
                    );
                }
            }
        }
        return api::read(format, move || {
            let config = UserConfig::load()?;
            Ok(axum::Json(status::inspect::read_log(
                &config,
                &command,
                (!session.is_empty()).then_some(session.as_str()),
                tail,
            )?)
            .into_response())
        })
        .await;
    }
    logs::reader_for_command(command, (!session.is_empty()).then_some(session), viewer).await
}

fn page(result: std::result::Result<Result<String>, tokio::task::JoinError>) -> Response {
    match result {
        Ok(Ok(html)) => Html(html).into_response(),
        error => {
            eprintln!("thirdshift Console: can't read page: {error:?}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Can't read this page; check the Console's stderr.",
            )
                .into_response()
        }
    }
}

async fn asset(
    axum::Extension(assets): axum::Extension<assets::Development>,
    Path(path): Path<String>,
) -> Response {
    if path == "user-themes.css" || path.starts_with("user-fonts/") {
        return match tokio::task::spawn_blocking(move || user_asset(&path)).await {
            Ok(response) => response,
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }
    let body = if assets.directory().is_some() {
        let requested = path.clone();
        match tokio::task::spawn_blocking(move || assets.read(&requested)).await {
            Ok(Ok(bytes)) => axum::body::Body::from(bytes),
            Ok(Err(_)) => return StatusCode::NOT_FOUND.into_response(),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        let Some(file) = ASSETS.get_file(&path) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        axum::body::Body::from(file.contents())
    };
    let content_type = match std::path::Path::new(&path)
        .extension()
        .and_then(|ext| ext.to_str())
    {
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("woff2") => "font/woff2",
        _ => "text/plain; charset=utf-8",
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response()
}

fn user_asset(path: &str) -> Response {
    use crate::config::console::themes::{self, Theme};
    if let Some(name) = path.strip_prefix("user-fonts/") {
        return match (themes::font_type(name), themes::font(name)) {
            (Some(kind), Ok(bytes)) => ([(header::CONTENT_TYPE, kind)], bytes).into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        };
    }
    let css: String = look::available_theme_names()
        .iter()
        .filter(|name| !crate::config::console::is_builtin_theme(name))
        .filter_map(|name| Theme::export(name).ok())
        .map(|theme| theme.stylesheet())
        .collect();
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        css,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use axum::{
        Router,
        routing::{Route, get, post},
    };
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;
    use tower_layer::Layer;

    fn router() -> Router {
        let (_, changes) = tokio::sync::watch::channel(super::changes::Revision::default());
        super::router(false, changes)
    }

    // Router::route_layer walks every registered method service, including
    // routes added directly instead of through PAGES. Nothing is dispatched.
    #[derive(Clone)]
    struct Routes(Arc<Mutex<Vec<Route>>>);

    impl Layer<Route> for Routes {
        type Service = Route;
        fn layer(&self, route: Route) -> Route {
            self.0.lock().unwrap().push(route.clone());
            route
        }
    }

    fn registered_methods(router: Router) -> usize {
        let routes = Routes(Arc::default());
        let _router = router.route_layer(routes.clone());
        routes.0.lock().unwrap().len()
    }

    fn assert_cli_parity(router: Router) {
        assert_parity(router, super::openapi::document());
    }

    fn assert_routed_operations(
        router: Router,
        operations: &std::collections::BTreeSet<(&str, String)>,
    ) {
        // Stop before authentication and handlers. A method fallback also
        // passes through the layer, but axum identifies it with an Allow header.
        let router = router
            .fallback(|| async { axum::http::StatusCode::NOT_FOUND })
            .method_not_allowed_fallback(|| async { axum::http::StatusCode::METHOD_NOT_ALLOWED })
            .route_layer(axum::middleware::from_fn(
                |_: axum::extract::Request, _: axum::middleware::Next| async {
                    axum::http::StatusCode::NO_CONTENT
                },
            ));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for (path, method) in operations {
            let uri = path
                .split('/')
                .map(|segment| {
                    if segment.starts_with('{') {
                        "parity-fixture"
                    } else {
                        segment
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
            let request = axum::http::Request::builder()
                .uri(uri)
                .method(method.as_str())
                .body(axum::body::Body::empty())
                .unwrap();
            let response = runtime.block_on(router.clone().oneshot(request)).unwrap();
            assert_eq!(
                response.status(),
                axum::http::StatusCode::NO_CONTENT,
                "registered routes must all have a CLI pair: {method} {path} is not routed"
            );
            assert!(
                !response.headers().contains_key(axum::http::header::ALLOW),
                "registered routes must all have a CLI pair: {method} {path} used a method fallback"
            );
        }
    }

    fn assert_parity(router: Router, description: serde_json::Value) {
        let described = description["paths"]
            .as_object()
            .unwrap()
            .iter()
            .flat_map(|(path, methods)| {
                methods
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(move |method| (path.as_str(), method.to_ascii_uppercase()))
            })
            .collect::<std::collections::BTreeSet<_>>();
        let routed = super::PAGES
            .iter()
            .filter(|route| route.serves_api())
            .map(|route| (route.api, route.method.as_str().to_owned()))
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            described, routed,
            "OpenAPI operations must match API routes"
        );
        // Measure the GET registration footprint through axum's public layer
        // interface after attaching state, as the production router does, so
        // this does not depend on its implicit HEAD/fallback count.
        let (_, changes) = tokio::sync::watch::channel(0_u64);
        let get_methods = registered_methods(
            Router::<tokio::sync::watch::Receiver<u64>>::new()
                .route("/known", get(|| async {}))
                .with_state(changes.clone()),
        );
        let post_methods = registered_methods(
            Router::<tokio::sync::watch::Receiver<u64>>::new()
                .route("/known", post(|| async {}))
                .with_state(changes),
        );
        // Each unique path has one fallback; merged methods share it.
        let mut registrations = Vec::new();
        for page in super::PAGES {
            let is_get = page.method == axum::http::Method::GET;
            registrations.push((page.path, is_get));
            if page.serves_api() && page.api != page.path {
                registrations.push((page.api, is_get));
            }
        }
        let unique_paths = registrations
            .iter()
            .map(|(path, _)| path)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let shared_fallbacks = registrations.len() - unique_paths;
        let expected = registrations
            .iter()
            .map(
                |(_, is_get)| {
                    if *is_get { get_methods } else { post_methods }
                },
            )
            .sum::<usize>()
            + get_methods
            - shared_fallbacks;
        assert_eq!(
            registered_methods(router.clone()),
            expected,
            "registered routes must all have a CLI pair; only static resources are exempt"
        );
        assert_routed_operations(router, &described);
        for route in super::PAGES {
            if route.serves_api() {
                assert_api_metadata(route);
            }
            if matches!(route.view, super::View::StewardAction) {
                // ADR 0026 treats this peer transport as part of a tick,
                // whose own CLI entry point stays on the scheduling machine.
                assert!(route.cli.is_empty());
            } else {
                assert!(
                    !route.cli.is_empty(),
                    "{} has no paired CLI command",
                    route.path
                );
            }
            for cli in route.cli {
                assert!(cli.starts_with("thirdshift "), "{cli}");
                let arguments = cli
                    .split_whitespace()
                    .skip(1)
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                assert!(
                    crate::args::parse(&arguments).is_ok(),
                    "{} is not a CLI command",
                    cli
                );
            }
        }
    }

    fn assert_api_metadata(route: &super::PageRoute) {
        assert!(
            route.api.starts_with("/api/v1/"),
            "{} has no versioned API path",
            route.path
        );
        assert!(
            route.scope.is_some() || matches!(route.view, super::View::Whoami),
            "{} has no API scope",
            route.path
        );
    }

    #[test]
    #[should_panic(expected = "has no versioned API path")]
    fn parity_rejects_a_route_without_an_api_path() {
        assert_api_metadata(&super::PageRoute {
            api: "",
            ..super::PAGES[0].clone()
        });
    }

    #[test]
    #[should_panic(expected = "has no API scope")]
    fn parity_rejects_a_route_without_a_scope() {
        assert_api_metadata(&super::PageRoute {
            scope: None,
            ..super::PAGES[0].clone()
        });
    }

    #[test]
    fn every_console_route_has_a_cli_equivalent() {
        assert_cli_parity(router());
    }

    #[test]
    fn token_management_has_no_http_routes() {
        for route in super::PAGES {
            assert!(
                !route
                    .api
                    .split('/')
                    .any(|part| matches!(part, "token" | "tokens"))
            );
            assert!(
                route
                    .cli
                    .iter()
                    .all(|cli| !cli.starts_with("thirdshift console token "))
            );
        }
    }

    #[test]
    #[should_panic(expected = "OpenAPI operations must match API routes")]
    fn parity_rejects_an_api_route_missing_from_openapi() {
        let mut description = super::openapi::document();
        description["paths"]
            .as_object_mut()
            .unwrap()
            .remove("/api/v1/metrics");
        assert_parity(router(), description);
    }

    #[test]
    #[should_panic(expected = "OpenAPI operations must match API routes")]
    fn parity_rejects_an_openapi_operation_without_a_route() {
        let mut description = super::openapi::document();
        description["paths"]["/api/v1/status"]["post"] = serde_json::json!({});
        assert_parity(router(), description);
    }

    #[test]
    #[should_panic(expected = "registered routes must all have a CLI pair")]
    fn parity_rejects_an_api_route_registered_outside_the_table() {
        assert_cli_parity(router().route("/api/v1/undocumented", get(|| async {})));
    }

    #[test]
    #[should_panic(expected = "registered routes must all have a CLI pair")]
    fn parity_rejects_api_routes_mounted_under_wrong_prefix() {
        assert_cli_parity(Router::new().nest("/wrong", router()));
    }

    #[test]
    #[should_panic(expected = "used a method fallback")]
    fn parity_rejects_a_different_method_at_the_described_path() {
        assert_routed_operations(
            Router::new().route("/api/v1/status", post(|| async {})),
            &std::collections::BTreeSet::from([("/api/v1/status", "GET".to_owned())]),
        );
    }

    #[test]
    #[should_panic(expected = "registered routes must all have a CLI pair")]
    fn parity_rejects_a_route_registered_without_a_cli_pair() {
        assert_cli_parity(router().route("/unpaired", get(|| async { "page with no CLI pair" })));
    }
}
