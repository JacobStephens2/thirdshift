//! Page choices for the existing structured start API.
use anyhow::Result;
use askama::Template;
use axum::{
    Extension,
    http::StatusCode,
    response::{Html, IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    args, asks::Flags, config::UserConfig, harness::Harness, notification::NotificationAsk,
};

use super::{PageContext, api, auth::Viewer, fleet_control, start::Request};

#[derive(Template)]
#[template(path = "console/start_page.html")]
struct StartPage {
    page: PageContext,
    start: Option<Form>,
    csrf: String,
    fleet_refresh_ms: u128,
}

pub(super) async fn show(Extension(viewer): Extension<Viewer>) -> Response {
    api::read(api::Format::Html, move || {
        let config = UserConfig::load()?;
        let targets = fleet_control::controls(&config, &viewer);
        let can_start = !targets.is_empty();
        let page = StartPage {
            page: PageContext::with_start_access(&config, &viewer, can_start),
            start: can_start.then(|| Form::fleet(&config, &viewer, &targets)),
            csrf: viewer.csrf,
            fleet_refresh_ms: if config.console.fleet.is_empty() {
                0
            } else {
                super::fleet_inbox::poll_interval().as_millis()
            },
        };
        let status = if can_start {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        Ok((status, Html(page.render()?)).into_response())
    })
    .await
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Repository {
    pub repository: String,
    pub machine: String,
    pub label: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Form {
    pub repositories: Vec<Repository>,
    #[serde(default)]
    pub release_repositories: Vec<Repository>,
    pub harness: String,
    pub harnesses: Vec<String>,
    pub error: Option<String>,
}

pub(super) struct Fix {
    pub request: String,
    pub machine: String,
}

impl Form {
    /// The existing row eligibility and current destination choices both apply.
    pub fn fix(&self, row: &crate::logs::status::Row) -> Option<Fix> {
        if row.fix_command.is_none() || row.account.is_some() || row.stale {
            return None;
        }
        let pr = crate::review::PullRequestUrl::parse(&row.pull_request).ok()?;
        let repository = pr.issue.repo().slug();
        let machine = if row.console.is_empty() {
            ""
        } else {
            &row.machine
        };
        self.repositories
            .iter()
            .any(|choice| {
                choice.repository.eq_ignore_ascii_case(&repository) && choice.machine == machine
            })
            .then(|| Fix {
                request: json!({"command":"fix", "repository":repository, "pull_request":pr.url})
                    .to_string(),
                machine: machine.into(),
            })
    }

    pub fn load(config: &UserConfig) -> Self {
        match crate::launch_directories::Captured::capture(config) {
            Ok(captured) => Self::from_directories(config, captured.directories()),
            Err(error) => Self::from_directories(config, Err(error)),
        }
    }

    fn from_directories(
        config: &UserConfig,
        directories: Result<&crate::launch_directories::Inventory>,
    ) -> Self {
        let mut form = Self {
            repositories: Vec::new(),
            release_repositories: Vec::new(),
            harness: config
                .harness
                .default
                .unwrap_or(Harness::Claude)
                .name()
                .into(),
            harnesses: Harness::ALL
                .into_iter()
                .map(|harness| harness.name().to_owned())
                .collect(),
            error: None,
        };
        match directories {
            Ok(inventory) => {
                let mut repositories: Vec<_> = inventory
                    .directories
                    .iter()
                    .map(|d| d.repository.clone())
                    .collect();
                repositories.sort();
                repositories.dedup();
                form.repositories = repositories
                    .into_iter()
                    .map(|repository| Repository {
                        label: format!(
                            "{repository} · {}",
                            super::fleet_control::local_name(config)
                        ),
                        repository,
                        machine: String::new(),
                    })
                    .collect();
                form.release_repositories = form
                    .repositories
                    .iter()
                    .filter(|repository| {
                        repository
                            .repository
                            .eq_ignore_ascii_case("JacobStephens2/thirdshift")
                    })
                    .cloned()
                    .collect();
            }
            Err(error) => form.error = Some(error.to_string()),
        }
        form
    }

    fn restrict(&mut self, scopes: &[super::Scope]) {
        if !scopes.contains(&super::Scope::Run) {
            self.repositories.clear();
        }
        if !scopes.contains(&super::Scope::Admin) {
            self.release_repositories.clear();
        }
    }

    pub fn fleet(
        config: &UserConfig,
        viewer: &super::auth::Viewer,
        targets: &[super::fleet_control::Target],
    ) -> Self {
        let mut form = Self::load(config);
        form.restrict(&viewer.scopes);
        for target in targets
            .iter()
            .filter(|target| (target.run || target.admin) && !target.machine.is_empty())
        {
            let result = super::fleet::read::Remote::select(
                config,
                &target.machine,
                viewer.fleet_person().map(str::to_owned),
            )
            .and_then(|remote| remote.unwrap().get("/start-options"))
            .and_then(|value| Ok(serde_json::from_value::<Options>(value)?));
            match result {
                Ok(options) => {
                    let label = |mut repository: Repository| {
                        repository.label = format!("{} · {}", repository.repository, target.name);
                        repository.machine = target.machine.clone();
                        repository
                    };
                    if target.run {
                        form.repositories
                            .extend(options.form.repositories.into_iter().map(label));
                    }
                    if target.admin {
                        form.release_repositories
                            .extend(options.form.release_repositories.into_iter().map(label));
                    }
                }
                Err(error) => form.error = Some(error.to_string()),
            }
        }
        form
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Pass {
    pub command: String,
    pub request: String,
    pub harness: String,
}

/// Start choices for `run`. Cron inventory stays on the read-scoped cronjobs API.
#[derive(Serialize, Deserialize)]
pub(super) struct Options {
    pub form: Form,
    pub passes: Vec<Pass>,
}

impl Options {
    pub fn load(config: &UserConfig) -> Result<Self> {
        let captured = crate::launch_directories::Captured::capture(config)?;
        Ok(Self {
            form: Form::from_directories(config, captured.directories()),
            passes: passes(config, &captured)?,
        })
    }
}

pub(super) async fn options(
    axum::Extension(viewer): axum::Extension<super::auth::Viewer>,
) -> axum::response::Response {
    super::api::read(super::api::Format::Json, move || {
        use axum::response::IntoResponse;
        let mut options = Options::load(&UserConfig::load()?)?;
        options.form.restrict(&viewer.scopes);
        if !viewer.scopes.contains(&super::Scope::Run) {
            options.passes.clear();
        }
        Ok(axum::Json(options).into_response())
    })
    .await
}

/// Preserve the cron Pass's CLI options, while the API still decides admission.
pub(super) fn passes(
    config: &UserConfig,
    captured: &crate::launch_directories::Captured,
) -> Result<Vec<Pass>> {
    Ok(pass_choices(config, captured)?
        .into_iter()
        .map(|(_, pass)| pass)
        .collect())
}

/// The local Cron jobs page has always presented controls in repository order.
pub(super) fn cron_passes(
    config: &UserConfig,
    captured: &crate::launch_directories::Captured,
) -> Result<Vec<Pass>> {
    let mut choices = pass_choices(config, captured)?;
    choices.sort_by_key(|(repository, _)| *repository);
    Ok(choices.into_iter().map(|(_, pass)| pass).collect())
}

fn with_skip_authors(mut request: Value, authors: &crate::skip_authors::SkipAuthors) -> Value {
    if !authors.0.is_empty() {
        request["skip_authors"] = json!(authors.0);
    }
    request
}

fn pass_choices<'a>(
    config: &UserConfig,
    captured: &'a crate::launch_directories::Captured,
) -> Result<Vec<(&'a str, Pass)>> {
    captured.directories()?;
    let mut passes = Vec::new();
    for entry in captured.entries()? {
        let Some(directory) = &entry.directory else {
            continue;
        };
        let Some(parsed) = entry
            .launch
            .as_ref()
            .and_then(|launch| launch.command.as_ref())
        else {
            continue;
        };
        let (mut request, flags, security) = match parsed {
            args::Command::Pickup(pass) => {
                let request = json!({"command":"pickup", "base":pass.base, "order":pass.order.map(|o| match o {
                    crate::ready::PickupOrder::LowestFirst => "lowest-first",
                    crate::ready::PickupOrder::HighestFirst => "highest-first",
                })});
                (
                    with_skip_authors(request, &pass.skip_authors),
                    pass.flags.clone(),
                    false,
                )
            }
            args::Command::Secure(pass) => (
                with_skip_authors(
                    json!({"command":"secure", "base":pass.base}),
                    &pass.skip_authors,
                ),
                pass.flags.clone(),
                true,
            ),
            args::Command::Architect(pass) => (
                with_skip_authors(
                    json!({"command":"architect", "base":pass.base, "focus":pass.focus, "plan_only":pass.plan_only}),
                    &pass.skip_authors,
                ),
                pass.flags.clone(),
                false,
            ),
            args::Command::Review(review) => {
                let crate::review::Target::Author(author) = &review.target else {
                    continue;
                };
                (
                    json!({"command":"review", "author":author, "recommend_only":review.mode == crate::review::Mode::RecommendOnly}),
                    review.flags.clone(),
                    false,
                )
            }
            args::Command::Fix(fix) => {
                let crate::fix::Target::Pass { base, author } = &fix.target else {
                    continue;
                };
                let mut request = json!({"command":"fix", "base":base, "author":author});
                if let Some(behind) = fix.behind {
                    request["behind"] = json!(behind);
                }
                (request, fix.flags.clone(), false)
            }
            args::Command::Process(args::ProcessAction::Run(process))
                if process.issue.is_none() && process.pull_request.is_none() =>
            {
                (
                    json!({"command":"process", "name":process.name, "plan_only":process.plan_only}),
                    Flags {
                        goal: process.goal,
                        email: process.email.clone(),
                        harness: process.asked.clone(),
                        security_review: process.security_review,
                        security_fix: process.security_fix,
                        security_close: process.security_close,
                        ..Flags::default()
                    },
                    false,
                )
            }
            args::Command::Help
            | args::Command::Version
            | args::Command::Update { .. }
            | args::Command::Setup
            | args::Command::Config { .. }
            | args::Command::Score
            | args::Command::Scores { .. }
            | args::Command::BugOrigins(_)
            | args::Command::Evals(_)
            | args::Command::Experiment(_)
            | args::Command::Experiments(_)
            | args::Command::Recheck(_)
            | args::Command::CronJobs { .. }
            | args::Command::LaunchDirectories { .. }
            | args::Command::Resources { .. }
            | args::Command::StewardCheck { .. }
            | args::Command::StewardTick { .. }
            | args::Command::PlanUsage(_)
            | args::Command::TrustedApps(_)
            | args::Command::Console { .. }
            | args::Command::ConsoleInstall { .. }
            | args::Command::ConsolePassword(_)
            | args::Command::ConsoleSignOut { .. }
            | args::Command::ConsoleLog { .. }
            | args::Command::ConsoleToken(_)
            | args::Command::ConsoleFleet(_)
            | args::Command::ConsoleReport(_)
            | args::Command::ConsoleScopes(_)
            | args::Command::ConsoleWhoami { .. }
            | args::Command::ConsoleOpenApi
            | args::Command::ConsoleTheme { .. }
            | args::Command::ConsoleThemeImport(_)
            | args::Command::ConsoleOtherAccounts { .. }
            | args::Command::ConsoleThemeExport(_)
            | args::Command::ConsoleSections { .. }
            | args::Command::Status { .. }
            | args::Command::Show { .. }
            | args::Command::RemoteDetails { .. }
            | args::Command::FleetControl(_)
            | args::Command::Metrics(_)
            | args::Command::Spans { .. }
            | args::Command::Stop { .. }
            | args::Command::Dismiss { .. }
            | args::Command::Logs { .. }
            | args::Command::LogsList { .. }
            | args::Command::LogsExport { .. }
            | args::Command::LogFile { .. }
            | args::Command::Release(_)
            | args::Command::Skill { .. }
            | args::Command::Process(_)
            | args::Command::Trial(_)
            | args::Command::OomExec { .. }
            | args::Command::EmailTest(_)
            | args::Command::Triage(_)
            | args::Command::Run(_) => continue,
        };
        request["repository"] = json!(directory.repository);
        add_flags(&mut request, &flags);
        // The same parser used at submission rejects unsupported combinations.
        let Ok(request_value) = serde_json::from_value::<Request>(request.clone()) else {
            continue;
        };
        if request_value.arguments().is_err() {
            continue;
        }
        let harness = if security {
            flags.security_harness(config)
        } else {
            flags.harness(config)
        };
        passes.push((
            directory.repository.as_str(),
            Pass {
                command: entry.job.command.clone(),
                request: serde_json::to_string(&request)?,
                harness: harness.harness.name().into(),
            },
        ));
    }
    Ok(passes)
}

pub(super) fn add_flags(request: &mut Value, flags: &Flags) {
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            request[key] = value;
        }
    };
    put(
        "merge",
        flags.goal.map(|g| json!(g == crate::run::Goal::Merged)),
    );
    put(
        "email",
        flags.email.as_ref().map(|email| match email {
            NotificationAsk::Send(address) => json!({"mode":"always", "address":address}),
            NotificationAsk::SendUnlessMerged(address) => {
                json!({"mode":"unless_merged", "address":address})
            }
            NotificationAsk::Skip => json!({"mode":"never"}),
        }),
    );
    put("parallel", flags.parallel.map(|n| json!(n.get())));
    put(
        "base_fix",
        flags
            .base_fix
            .as_ref()
            .map(|ask| json!(matches!(ask, crate::base_fix::BaseFixAsk::Allow))),
    );
    put(
        "security_review",
        flags
            .security_review
            .map(|ask| json!(ask == crate::security::review::Ask::Allow)),
    );
    put(
        "security_fix",
        flags
            .security_fix
            .map(|ask| json!(ask == crate::security::FixAsk::Allow)),
    );
    put(
        "security_close",
        flags
            .security_close
            .map(|ask| json!(ask == crate::security::CloseAsk::Allow)),
    );
    put("harness", flags.harness.harness.map(|h| json!(h.name())));
    put(
        "model",
        flags
            .harness
            .model_and_effort
            .model
            .as_ref()
            .map(|m| json!(m)),
    );
    put(
        "effort",
        flags
            .harness
            .model_and_effort
            .effort
            .as_ref()
            .map(|e| json!(e)),
    );
}
