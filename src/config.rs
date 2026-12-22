//! The User config: `~/.thirdshift/config.toml`, this machine's defaults for
//! every Run and release summary. Runs, release summaries, `email-test` and
//! `setup` read it; a broken one can't block `update`, `version` or `help`.
//! Only a Run offers Setup
//! when there is none.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::TimeDelta;
use toml::{Table, Value};
use toml_edit::{DocumentMut, Item};

use crate::harness::{self, Harness, ModelAndEffort};
use crate::issue::Repo;
use crate::ready::PickupOrder;

pub mod console;
pub mod review;
pub mod scoring;
pub mod settings;
pub mod steward;
pub(crate) mod triage;
mod trust;
pub use console::{ConsoleAccess, ConsoleSettings};

/// `inbox.silence_limit_minutes` unless set: two hours, longer than the
/// longest healthy quiet command seen and than a Claude session's longest
/// scheduled wakeup.
pub(crate) const DEFAULT_SILENCE_LIMIT: Duration = Duration::from_secs(120 * 60);

/// The settings a User config can hold. Each is what a Run does when its
/// command says nothing about it.
#[derive(Debug, PartialEq, Eq)]
pub struct UserConfig {
    /// Additional known Launch directories for Console API starts.
    pub launch_directories: Vec<PathBuf>,
    pub review: review::Settings,
    pub scoring: scoring::Settings,
    pub console: ConsoleSettings,
    pub resources: crate::resources::Limits,
    /// `merge.always`: every Run is a Merge run unless told `no-merge`.
    pub merge_always: bool,
    /// `merge.label_from`: logins allowed to request Self-merge per repository.
    pub merge_label_from: BTreeMap<String, Vec<String>>,
    /// `merge.self_merge_check` keyed by lowercase owner/repo.
    pub self_merge_checks: BTreeMap<String, crate::self_merge_check::Check>,
    /// `base.fix`: every Run may start a Base fix unless told `no-base-fix`.
    pub base_fix: bool,
    /// `delivery.sign_off_hold` keyed by lowercase owner/repo.
    pub sign_off_holds: BTreeMap<String, SignOffHold>,
    /// `launch.pull`: every Run fast-forwards the Launch directory's
    /// checkout of the Base branch to `origin`.
    pub launch_pull: bool,
    /// `logs.dir`, with a leading `~` expanded: the root of the logs, with
    /// each repository's in `<owner>/<repo>/`, by default
    /// `~/.thirdshift/logs`.
    pub logs_dir: PathBuf,
    /// `otlp.endpoint`: optional full OTLP/HTTP traces URL; blank disables export.
    pub otlp_endpoint: Option<String>,
    /// `logs.waiting_line_minutes`: time between unchanged waiting lines,
    /// including running Trials', by default five minutes.
    pub waiting_line_interval: Duration,
    /// `inbox.silent_minutes`: how long both logs may be quiet, default ten minutes.
    pub silent_interval: Duration,
    /// `inbox.silence_limit_minutes`: the Silence limit, how long a session
    /// may stay quiet before thirdshift ends it, by default two hours;
    /// `None` when set to 0, which turns it off.
    pub silence_limit: Option<Duration>,
    /// `inbox.days`: retention of Resolved and rows GitHub cannot speak for, default seven days.
    pub inbox_days: i64,
    /// `activity.quiet_skips`: a skipped Pass prints
    /// nothing, its Activity log line its only trace.
    pub quiet_skips: bool,
    /// The `[email]` section.
    pub email: EmailSettings,
    /// `fix.behind`: minimum commits behind for each repository, with no
    /// threshold by default. A Fix Pass can override it on the command line.
    pub fix_behind: BTreeMap<String, u64>,
    /// `spec.parallel`: how many Tickets a Spec run runs at once, by
    /// default 3.
    pub spec_parallel: NonZeroUsize,
    /// `pickup.failure_limit`: the Failure limit, how many open issues
    /// labelled `agent-failed` stop a Pickup run from taking another, by
    /// default 3.
    pub pickup_failure_limit: NonZeroUsize,
    /// `pass.command_limit`: the Command limit, how many live Commands on
    /// one repository on this machine skip a Pass there, by default 1.
    pub command_limit: NonZeroUsize,
    /// `pickup.wait_minutes`: how long after its latest shaping event an
    /// issue becomes a Ready issue, by default 5 minutes. Zero disables
    /// the settling window.
    pub pickup_wait: TimeDelta,
    /// `pickup.order`: which end of the issue numbers a Pickup run takes
    /// its Ready issue from, by default the lowest-numbered one.
    pub pickup_order: PickupOrder,
    /// The `[harness]` section: the Harness every Command runs its sessions
    /// on, and a Model and Effort for each Harness.
    pub harness: harness::Settings,
    /// `security.harness`: the Harness a Security run uses ahead of
    /// `harness.default`, unless its command names one, and every Security
    /// review uses, whatever its command names.
    pub security_harness: Option<Harness>,
    /// `harness.routes`, `harness.max_utilization` and `security.routes`:
    /// the ordered routes Plan usage chooses among, and their ceilings.
    pub routing: crate::plan_usage::Routing,
    /// `harness.issue_routes`: the routes a Trusted account can select on an issue.
    pub(crate) issue_routes: crate::issue_route::IssueRoutes,
    /// `security.fix`: off by default; None leaves the decision unmade.
    pub security_fix: Option<bool>,
    /// `security.close`: on by default; None leaves the decision unmade.
    /// It takes effect only when fixing is also allowed.
    pub security_close: Option<bool>,
    /// `security.close_unreproduced`: close after two completed attempts.
    pub security_close_unreproduced: bool,
    pub security_review: bool,
    /// `triage.allow_ready_for_agent`: filing may keep recommended readiness.
    pub triage_allow_ready_for_agent: bool,
    /// `triage.read_machine`: repositories, as lowercase `owner/repo`, whose
    /// Triage runs read the whole machine as `--read-machine` lets them.
    pub triage_read_machine: BTreeSet<String>,
    /// `triage.read_token_file`: paths to fleet GitHub App installation tokens.
    pub triage_read_token_files: triage::ReadTokenFiles,
    /// The `[trust]` section, for existing-issue Triage exceptions.
    trust: trust::Settings,
    /// The `[trial]` memory caps for each Trial and Grader scope.
    pub trial_caps: crate::scope::Caps,
    /// The `[steward]` section: what `steward --check` reads.
    pub steward: steward::Settings,
    /// What every Command warns of about the file: a setting it accepts
    /// but ignores, such as the old `pickup.limit`.
    pub warnings: Vec<String>,
}

/// The `[email]` section: where email goes and who it comes from. The Resend
/// API key is never here, only in `RESEND_API_KEY` or the Credentials, so the
/// file holds no secret.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EmailSettings {
    /// `email.always`: every Run, and every Architect run, sends a Run
    /// notification unless told `no-email`.
    pub always: bool,
    /// `email.unless_merged`: every Run, and every Architect run, sends a
    /// Run notification as if told `email-unless-merged`, with or without
    /// `email.always`, unless told `email` or `no-email`.
    pub unless_merged: bool,
    /// `email.to`: the address email goes to when the command names none.
    pub to: Option<String>,
    /// `email.from`: the sender, in place of Resend's shared test sender.
    pub from: Option<String>,
    /// `email.to_by_repo`: Run notification recipients keyed by lowercase
    /// `owner/repo`, ahead of `email.to` and behind an explicit address.
    pub to_by_repo: BTreeMap<String, String>,
}

impl EmailSettings {
    /// Whether every Command is asked for its Run notification, with or
    /// without `email.unless_merged`'s exception.
    pub fn every_command_emailed(&self) -> bool {
        self.always || self.unless_merged
    }

    /// The Run notification recipient configured for this repository, if
    /// any. GitHub repository identity is case-insensitive.
    pub fn to_for_repo(&self, repo: &Repo) -> Option<String> {
        self.to_by_repo
            .get(&repo.slug().to_ascii_lowercase())
            .cloned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignOffHold {
    pub check: String,
    pub label: String,
}

impl SignOffHold {
    pub(crate) const CAUSE_PREFIX: &'static str = "Sign-off hold for ";

    /// Read the quoted check and label written to existing Command records.
    pub(crate) fn from_cause(cause: &str) -> Option<Self> {
        use syn::parse::Parser;
        let parse = |input: syn::parse::ParseStream<'_>| {
            let check = input.parse::<syn::LitStr>()?.value();
            let details;
            syn::parenthesized!(details in input);
            if details.parse::<syn::Ident>()? != "label" {
                return Err(details.error("expected the Sign-off hold label"));
            }
            let label = details.parse::<syn::LitStr>()?.value();
            Ok(Self { check, label })
        };
        let hold = parse
            .parse_str(cause.strip_prefix(Self::CAUSE_PREFIX)?)
            .ok()?;
        (hold.to_string() == cause).then_some(hold)
    }
}

impl std::fmt::Display for SignOffHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}{:?} (label {:?})",
            Self::CAUSE_PREFIX,
            self.check,
            self.label
        )
    }
}

impl UserConfig {
    pub fn implementation_authors(&self, repo: &Repo, additional: &[String]) -> Vec<String> {
        self.trust
            .configured_authors(repo)
            .iter()
            .chain(additional)
            .map(|login| login.to_ascii_lowercase())
            .collect()
    }

    pub fn triage_authors(
        &self,
        repo: &Repo,
        additional: &[String],
    ) -> crate::trust::TriageAuthors {
        self.trust
            .for_triage(repo, additional, self.triage_allow_ready_for_agent)
    }

    pub fn sign_off_hold(&self, repo: &Repo) -> Option<&SignOffHold> {
        self.sign_off_holds.get(&repo.slug().to_ascii_lowercase())
    }

    pub(crate) fn self_merge_check(&self, repo: &Repo) -> Option<&crate::self_merge_check::Check> {
        self.self_merge_checks
            .get(&repo.slug().to_ascii_lowercase())
    }

    pub(crate) fn fix_behind(&self, repo: &Repo) -> Option<u64> {
        self.fix_behind
            .get(&repo.slug().to_ascii_lowercase())
            .copied()
    }

    /// Whether `triage.read_machine` opts this repository's Triage runs into
    /// reading the whole machine. GitHub repository identity is case-insensitive.
    pub fn triage_reads_machine(&self, repo: &Repo) -> bool {
        self.triage_read_machine
            .contains(&repo.slug().to_ascii_lowercase())
    }

    /// Waiting stages must write before they could be observed as Silent.
    pub fn effective_waiting_line_interval(&self) -> Duration {
        if self.waiting_line_interval >= self.silent_interval {
            self.silent_interval / 2
        } else {
            self.waiting_line_interval
        }
    }

    /// A session is ended only after it could have been seen as Silent: a
    /// Silence limit at or below the silent time is twice the silent time.
    pub fn effective_silence_limit(&self) -> Option<Duration> {
        self.silence_limit.map(|limit| {
            if limit <= self.silent_interval {
                self.silent_interval * 2
            } else {
                limit
            }
        })
    }

    /// The warning every Command, `status` and Setup give when the Silence
    /// limit had to be raised to twice the silent time.
    pub fn silence_limit_warning(&self) -> Option<String> {
        let limit = self.effective_silence_limit()?;
        (Some(limit) != self.silence_limit).then(|| {
            format!(
                "inbox.silence_limit_minutes must be greater than inbox.silent_minutes; \
                 using twice the silent time ({} min) as the Silence limit",
                limit.as_secs() / 60
            )
        })
    }

    /// The User config under `$HOME`, or the defaults if there is none.
    pub fn load() -> Result<Self> {
        Self::load_with_theme().map(|(config, _)| config)
    }

    /// Resolve the effective look from the same Theme document the browser
    /// uses to detect stylesheet changes.
    pub(crate) fn load_with_theme() -> Result<(Self, console::themes::Resolved)> {
        let (home, path) = home_and_path()?;
        let mut config = match std::fs::read_to_string(&path) {
            Ok(text) => UserConfig::parse(&text, &path, &home)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                UserConfig::defaults(&home)
            }
            Err(error) => {
                return Err(error).with_context(|| format!("can't read {}", path.display()));
            }
        };
        let theme = config.resolve_console_theme(&home);
        Ok((config, theme))
    }

    fn resolve_console_theme(&mut self, home: &Path) -> console::themes::Resolved {
        let theme = self.console.resolve_theme();
        console::report_theme_warning(home, theme.warning());
        theme
    }

    /// What a Run does with no User config under `home`.
    fn defaults(home: &Path) -> Self {
        UserConfig {
            launch_directories: Vec::new(),
            review: review::Settings::default(),
            scoring: scoring::Settings::default(),
            resources: crate::resources::Limits::default(),
            console: ConsoleSettings::default(),
            merge_always: false,
            merge_label_from: BTreeMap::new(),
            self_merge_checks: BTreeMap::new(),
            base_fix: false,
            sign_off_holds: BTreeMap::new(),
            launch_pull: false,
            logs_dir: home.join(".thirdshift/logs"),
            otlp_endpoint: None,
            waiting_line_interval: Duration::from_secs(5 * 60),
            silent_interval: Duration::from_secs(10 * 60),
            silence_limit: Some(DEFAULT_SILENCE_LIMIT),
            inbox_days: 7,
            quiet_skips: false,
            email: EmailSettings::default(),
            fix_behind: BTreeMap::new(),
            spec_parallel: NonZeroUsize::new(3).unwrap(),
            pickup_failure_limit: NonZeroUsize::new(3).unwrap(),
            command_limit: NonZeroUsize::MIN,
            pickup_wait: TimeDelta::minutes(5),
            pickup_order: PickupOrder::LowestFirst,
            harness: harness::Settings::default(),
            security_harness: None,
            routing: crate::plan_usage::Routing::default(),
            issue_routes: crate::issue_route::IssueRoutes::default(),
            security_fix: None,
            security_close: None,
            security_close_unreproduced: false,
            security_review: false,
            triage_allow_ready_for_agent: false,
            triage_read_machine: BTreeSet::new(),
            triage_read_token_files: triage::ReadTokenFiles::default(),
            trust: trust::Settings::default(),
            trial_caps: crate::scope::Caps::default(),
            steward: steward::Settings::default(),
            warnings: Vec::new(),
        }
    }

    /// Parse `text`, the contents of the User config at `path`, expanding a
    /// leading `~` to `home`. Any key or section thirdshift doesn't know is an
    /// error, so a typo can't silently leave a setting unset. The old
    /// `pickup.limit`, whatever its value, is accepted and ignored, with a
    /// warning naming `pickup.failure_limit`, so a scheduled Pass keeps
    /// running across an update.
    pub fn parse(text: &str, path: &Path, home: &Path) -> Result<Self> {
        let file = format!("the User config {}", path.display());
        let table: Table = text
            .parse()
            // TOML's Display includes source lines, which can hold credentials
            // inside an export URL. Keep the reason and location, not the text.
            .map_err(|error: toml::de::Error| {
                let location = error
                    .span()
                    .map(|span| {
                        let before = text.get(..span.start).unwrap_or(text);
                        let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
                        let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
                        format!(" at line {line}, column {column}")
                    })
                    .unwrap_or_default();
                anyhow!("{}{location}", error.message())
            })
            .with_context(|| format!("can't parse {file}"))?;
        let mut config = UserConfig::defaults(home);
        for (section, value) in &table {
            if section == "launch_directories" {
                config.launch_directories = value.as_array()
                    .context(format!("launch_directories must be a list of paths in {file}"))?
                    .iter()
                    .map(|value| {
                        value.as_str().and_then(|path| expand_home(path, home))
                            .context(format!("launch_directories entries must be absolute paths or start with ~/ in {file}"))
                    }).collect::<Result<_>>()?;
                continue;
            }
            if section == "review" {
                config.review = review::Settings::parse(value)
                    .with_context(|| format!("invalid [review] in {file}"))?;
                continue;
            }
            if section == "scoring" {
                config.scoring = value
                    .clone()
                    .try_into()
                    .with_context(|| format!("invalid [scoring] in {file}"))?;
                config
                    .scoring
                    .validate()
                    .with_context(|| format!("invalid [scoring] in {file}"))?;
                continue;
            }
            if section == "resources" {
                config.resources = value
                    .clone()
                    .try_into()
                    .with_context(|| format!("invalid [resources] in {file}"))?;
                continue;
            }
            if section == "steward" {
                config.steward = steward::Settings::parse(value)
                    .with_context(|| format!("invalid [steward] in {file}"))?;
                continue;
            }
            if section == "console" {
                config.console = value
                    .clone()
                    .try_into()
                    .with_context(|| format!("invalid [console] in {file}"))?;
                config.console.migrate_fleet()?;
                config
                    .console
                    .validate()
                    .with_context(|| format!("invalid [console] in {file}"))?;
                continue;
            }
            let known = matches!(
                section.as_str(),
                "merge"
                    | "base"
                    | "delivery"
                    | "launch"
                    | "logs"
                    | "otlp"
                    | "inbox"
                    | "activity"
                    | "email"
                    | "fix"
                    | "spec"
                    | "pickup"
                    | "pass"
                    | "harness"
                    | "security"
                    | "triage"
                    | "trust"
                    | "trial"
            );
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "a section key's value is a table or, whatever else TOML parsed, an error"
            )]
            let settings = match value {
                Value::Table(settings) if known => settings,
                Value::Table(_) => bail!("unknown section [{section}] in {file}"),
                _ if known => bail!("{section} must be the section [{section}] in {file}"),
                _ => bail!("unknown key {section} in {file}"),
            };
            for (key, value) in settings {
                match (section.as_str(), key.as_str(), value) {
                    ("merge", "always", Value::Boolean(always)) => config.merge_always = *always,
                    ("delivery", "sign_off_hold", value) => {
                        config.sign_off_holds = sign_off_holds(value)
                            .with_context(|| format!("invalid delivery.sign_off_hold in {file}"))?;
                    }
                    ("merge", "label_from", value) => {
                        config.merge_label_from = merge_label_logins(value, &file)?;
                    }
                    ("merge", "self_merge_check", value) => {
                        let checks: BTreeMap<String, crate::self_merge_check::Check> = value
                            .clone()
                            .try_into()
                            .with_context(|| format!("invalid merge.self_merge_check in {file}"))?;
                        config.self_merge_checks =
                            repository_keys(checks, "merge.self_merge_check")?;
                    }
                    ("triage", "allow_ready_for_agent", Value::Boolean(allow)) => {
                        config.triage_allow_ready_for_agent = *allow
                    }
                    ("triage", "allow_ready_for_agent", _) => {
                        bail!("triage.allow_ready_for_agent must be true or false in {file}")
                    }
                    ("triage", "read_machine", value) => {
                        config.triage_read_machine =
                            repository_list(value, "triage.read_machine", &file)?
                    }
                    ("triage", "read_token_file", value) => {
                        config.triage_read_token_files = triage::ReadTokenFiles::parse(value, home)
                            .with_context(|| format!("invalid triage.read_token_file in {file}"))?;
                    }
                    ("trust", "authors", value) => {
                        config.trust.authors = trust::authors(value, &file)?;
                    }
                    ("trust", "author_triage_roles", value) => {
                        config.trust.author_triage_roles =
                            trust::author_triage_roles(value, &file)?;
                    }
                    ("merge", "always", _) => bail!("merge.always must be true or false in {file}"),
                    ("base", "fix", Value::Boolean(fix)) => config.base_fix = *fix,
                    ("base", "fix", _) => bail!("base.fix must be true or false in {file}"),
                    ("launch", "pull", Value::Boolean(pull)) => config.launch_pull = *pull,
                    ("launch", "pull", _) => bail!("launch.pull must be true or false in {file}"),
                    ("logs", "dir", Value::String(dir)) => match expand_home(dir, home) {
                        Some(dir) => config.logs_dir = dir,
                        None => bail!(
                            "logs.dir must be an absolute path, ~ or start with ~/, not {dir:?}, in {file}"
                        ),
                    },
                    ("logs", "dir", _) => bail!("logs.dir must be a string in {file}"),
                    ("otlp", "endpoint", Value::String(endpoint)) => {
                        let endpoint = endpoint.trim();
                        config.otlp_endpoint = (!endpoint.is_empty()).then(|| endpoint.to_string());
                    }
                    ("otlp", "endpoint", _) => {
                        bail!("otlp.endpoint must be a quoted URL, or blank, in {file}")
                    }
                    ("logs", "waiting_line_minutes", value) => {
                        config.waiting_line_interval =
                            minutes(value, "logs.waiting_line_minutes", &file)?;
                    }
                    ("inbox", "silent_minutes", value) => {
                        config.silent_interval = minutes(value, "inbox.silent_minutes", &file)?;
                    }
                    ("inbox", "silence_limit_minutes", value) => {
                        config.silence_limit =
                            minutes_or_off(value, "inbox.silence_limit_minutes", &file)?;
                    }
                    ("inbox", "days", value) => {
                        config.inbox_days = value
                            .as_integer()
                            .filter(|days| *days >= 1 && TimeDelta::try_days(*days).is_some())
                            .context(format!(
                                "inbox.days must be a positive whole number of days in {file}"
                            ))?;
                    }
                    ("activity", "quiet_skips", Value::Boolean(quiet)) => {
                        config.quiet_skips = *quiet
                    }
                    ("activity", "quiet_skips", _) => {
                        bail!("activity.quiet_skips must be true or false in {file}")
                    }
                    ("email", "always", Value::Boolean(always)) => config.email.always = *always,
                    ("email", "always", _) => bail!("email.always must be true or false in {file}"),
                    ("email", "unless_merged", Value::Boolean(unless_merged)) => {
                        config.email.unless_merged = *unless_merged
                    }
                    ("email", "unless_merged", _) => {
                        bail!("email.unless_merged must be true or false in {file}")
                    }
                    ("email", "to", Value::String(to)) => config.email.to = Some(to.clone()),
                    ("email", "from", Value::String(from)) => {
                        config.email.from = Some(from.clone())
                    }
                    ("email", "to" | "from", _) => {
                        bail!("{section}.{key} must be a quoted email address in {file}")
                    }
                    ("email", "to_by_repo", value) => {
                        config.email.to_by_repo = repository_recipients(value, &file)?;
                    }
                    ("fix", "behind", value) => {
                        config.fix_behind = fix_thresholds(value, &file)?;
                    }
                    ("spec", "parallel", value) => {
                        config.spec_parallel = whole_number_from_1(value, "spec.parallel", &file)?
                    }
                    ("pickup", "failure_limit", value) => {
                        config.pickup_failure_limit =
                            whole_number_from_1(value, "pickup.failure_limit", &file)?
                    }
                    ("pickup", "limit", _) => config.warnings.push(format!(
                        "pickup.limit is ignored: a Pickup run now counts the issues it \
                         failed on, up to pickup.failure_limit; remove pickup.limit from {file}"
                    )),
                    ("pass", "command_limit", value) => {
                        config.command_limit =
                            whole_number_from_1(value, "pass.command_limit", &file)?
                    }
                    ("pickup", "wait_minutes", value) => {
                        config.pickup_wait = value
                            .as_integer()
                            .filter(|minutes| *minutes >= 0)
                            .and_then(TimeDelta::try_minutes)
                            .with_context(|| {
                                format!(
                                    "pickup.wait_minutes must be a whole number of minutes from 0 up \
                                     within the supported range in {file}"
                                )
                            })?;
                    }
                    ("pickup", "order", Value::String(order)) => {
                        config.pickup_order =
                            PickupOrder::parse(order.trim()).with_context(|| {
                                format!(
                                    "pickup.order must be {} or {}, not {order:?}, in {file}",
                                    PickupOrder::LowestFirst,
                                    PickupOrder::HighestFirst,
                                )
                            })?;
                    }
                    ("pickup", "order", _) => {
                        bail!("pickup.order must be a quoted order in {file}")
                    }
                    ("security", "review", Value::Boolean(review)) => {
                        config.security_review = *review
                    }
                    ("security", "review", _) => {
                        bail!("security.review must be true or false in {file}")
                    }
                    ("security", "fix", Value::Boolean(fix)) => config.security_fix = Some(*fix),
                    ("security", "fix", _) => bail!("security.fix must be true or false in {file}"),
                    ("security", "close", Value::Boolean(close)) => {
                        config.security_close = Some(*close)
                    }
                    ("security", "close", _) => {
                        bail!("security.close must be true or false in {file}")
                    }
                    ("security", "close_unreproduced", Value::Boolean(close)) => {
                        config.security_close_unreproduced = *close
                    }
                    ("security", "close_unreproduced", _) => {
                        bail!("security.close_unreproduced must be true or false in {file}")
                    }
                    ("security", "harness", Value::String(name)) => {
                        let name = name.trim();
                        if !name.is_empty() {
                            config.security_harness = Some(Harness::named(name).with_context(|| {
                                format!("security.harness must be {}, or blank, not {name:?}, in {file}", harness::names())
                            })?);
                        }
                    }
                    ("security", "harness", _) => {
                        bail!(
                            "security.harness must be a quoted name, blank for the default Harness, in {file}"
                        )
                    }
                    ("harness", "default", Value::String(name)) => match Harness::named(name) {
                        Some(harness) => config.harness.default = Some(harness),
                        None => bail!(
                            "harness.default must be {}, not {name:?}, in {file}",
                            harness::names()
                        ),
                    },
                    ("harness", "default", _) => {
                        bail!("harness.default must be a quoted name in {file}")
                    }
                    ("harness", "routes", value) => {
                        config.routing.routes =
                            crate::plan_usage::route::parse_routes(value, "harness.routes", &file)?;
                    }
                    ("harness", "issue_routes", value) => {
                        config.issue_routes = crate::issue_route::IssueRoutes::parse(value)
                            .with_context(|| format!("invalid harness.issue_routes in {file}"))?;
                    }
                    ("harness", "max_utilization", value) => {
                        config.routing.max_utilization =
                            crate::plan_usage::route::percentage(value, "harness.max_utilization")
                                .with_context(|| format!("invalid [harness] in {file}"))?;
                    }
                    ("security", "routes", value) => {
                        config.routing.security_routes = crate::plan_usage::route::parse_routes(
                            value,
                            "security.routes",
                            &file,
                        )?;
                    }
                    ("trial", "memory_high", Value::String(high)) => {
                        crate::scope::check_memory_value("trial.memory_high", high)
                            .with_context(|| format!("invalid [trial] in {file}"))?;
                        config.trial_caps.high = high.clone();
                    }
                    ("trial", "memory_max", Value::String(max)) => {
                        crate::scope::check_memory_value("trial.memory_max", max)
                            .with_context(|| format!("invalid [trial] in {file}"))?;
                        config.trial_caps.max = max.clone();
                    }
                    ("trial", "memory_swap_max", Value::String(swap_max)) => {
                        crate::scope::check_memory_value("trial.memory_swap_max", swap_max)
                            .with_context(|| format!("invalid [trial] in {file}"))?;
                        config.trial_caps.swap_max = swap_max.clone();
                    }
                    ("trial", "memory_high" | "memory_max" | "memory_swap_max", _) => {
                        bail!("{section}.{key} must be a quoted byte count in {file}")
                    }
                    ("harness", name, value) if Harness::named(name).is_some() => {
                        let Value::Table(settings) = value else {
                            bail!("harness.{key} must be the section [harness.{key}] in {file}")
                        };
                        let harness = Harness::named(name).expect("a Harness's name");
                        *config.harness.of_mut(harness) = model_and_effort(settings, key, &file)?;
                    }
                    _ => bail!("unknown key {section}.{key} in {file}"),
                }
            }
        }
        if let Some(warning) = config.silence_limit_warning() {
            config.warnings.push(warning);
        }
        Ok(config)
    }
}

/// Read repository routes strictly, so a malformed name or ambiguous case
/// variant cannot silently send a notification to the host's default inbox.
fn repository_recipients(value: &Value, file: &str) -> Result<BTreeMap<String, String>> {
    let routes = value.as_table().with_context(|| {
        format!("email.to_by_repo must be a table of owner/repo addresses in {file}")
    })?;
    let mut recipients = BTreeMap::new();
    let routes = repository_keys(
        routes.iter().map(|(repo, value)| (repo.clone(), value)),
        "email.to_by_repo",
    )
    .with_context(|| format!("invalid email.to_by_repo in {file}"))?;
    for (repo, value) in routes {
        let to = value
            .as_str()
            .filter(|to| !to.trim().is_empty())
            .with_context(|| {
                format!(
                    "email.to_by_repo[{repo:?}] must be a nonblank quoted email address in {file}"
                )
            })?;
        recipients.insert(repo, to.to_string());
    }
    Ok(recipients)
}

fn sign_off_holds(value: &Value) -> Result<BTreeMap<String, SignOffHold>> {
    const SETTING: &str = "delivery.sign_off_hold";
    let holds: BTreeMap<String, SignOffHold> = value.clone().try_into()?;
    let holds = repository_keys(holds, SETTING)?;
    for (repo, hold) in &holds {
        anyhow::ensure!(
            !hold.check.trim().is_empty() && !hold.label.trim().is_empty(),
            "{SETTING}[{repo:?}] requires a nonblank check and label"
        );
        anyhow::ensure!(
            !crate::claim::IN_PROGRESS.is_named(&hold.label),
            "{SETTING}[{repo:?}] cannot use the factory reservation label {label:?}",
            label = crate::claim::IN_PROGRESS.name(),
        );
    }
    Ok(holds)
}

fn merge_label_logins(value: &Value, file: &str) -> Result<BTreeMap<String, Vec<String>>> {
    let repositories: BTreeMap<String, Vec<String>> =
        value.clone().try_into().with_context(|| {
            format!("merge.label_from must map owner/repo keys to lists of logins in {file}")
        })?;
    let repositories = repository_keys(repositories, "merge.label_from")
        .with_context(|| format!("invalid merge.label_from in {file}"))?;
    for (repo, logins) in &repositories {
        anyhow::ensure!(
            logins
                .iter()
                .all(|login| !login.is_empty() && !login.contains(char::is_whitespace)),
            "merge.label_from[{repo:?}] must contain GitHub logins in {file}"
        );
    }
    Ok(repositories)
}

fn fix_thresholds(value: &Value, file: &str) -> Result<BTreeMap<String, u64>> {
    let thresholds = value.as_table().with_context(|| {
        format!("fix.behind must be a table of owner/repo thresholds in {file}")
    })?;
    let thresholds = repository_keys(
        thresholds.iter().map(|(repo, value)| (repo.clone(), value)),
        "fix.behind",
    )
    .with_context(|| format!("invalid fix.behind in {file}"))?;
    thresholds
        .into_iter()
        .map(|(repo, value)| {
            let commits = value
                .as_integer()
                .and_then(|value| u64::try_from(value).ok())
                .with_context(|| {
                    format!("fix.behind[{repo:?}] must be a whole number from 0 up in {file}")
                })?;
            Ok((repo, commits))
        })
        .collect()
}

/// Repository-keyed settings share name validation, case normalization and
/// ambiguity rejection, while each setting validates its own values.
fn repository_keys<T>(
    entries: impl IntoIterator<Item = (String, T)>,
    setting: &str,
) -> Result<BTreeMap<String, T>> {
    let mut normalized = BTreeMap::new();
    for (repo, value) in entries {
        if !is_owner_repo(&repo) {
            bail!("{setting} key {repo:?} must be owner/repo");
        }
        if normalized
            .insert(repo.to_ascii_lowercase(), value)
            .is_some()
        {
            bail!("duplicate repository {repo:?} in {setting} (names are case-insensitive)");
        }
    }
    Ok(normalized)
}

/// Read a list of repositories strictly, so a malformed name cannot
/// silently leave a repository out of an opt-in.
fn repository_list(value: &Value, key: &str, file: &str) -> Result<BTreeSet<String>> {
    let repos = value
        .as_array()
        .with_context(|| format!("{key} must be a list of \"owner/repo\" names in {file}"))?;
    repos
        .iter()
        .map(|repo| {
            repo.as_str()
                .filter(|repo| is_owner_repo(repo))
                .map(str::to_ascii_lowercase)
                .with_context(|| {
                    format!("{key} entry {repo} must be a quoted owner/repo in {file}")
                })
        })
        .collect()
}

/// Whether `repo` names a GitHub repository as `owner/repo`.
fn is_owner_repo(repo: &str) -> bool {
    let parts: Vec<_> = repo.split('/').collect();
    parts.len() == 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
}

/// A validated User config with every setting present, ready for Setup.
/// Preparation and edits preserve the user's TOML spelling and comments.
/// A Security section between Harness sections moves after them.
pub struct UserConfigDocument {
    document: DocumentMut,
    settings: UserConfig,
}

/// The Setup settings to change. Other settings keep their current values.
/// Credentials and the decision to send a test email stay with Setup.
pub struct UserConfigChanges {
    /// None retains all Console settings.
    pub console: Option<ConsoleAccess>,
    pub merge_always: bool,
    pub base_fix: bool,
    pub launch_pull: bool,
    pub triage_allow_ready_for_agent: bool,
    pub security_fix: bool,
    pub security_close: bool,
    pub security_review: bool,
    /// None disables Run notifications while retaining their addresses.
    pub notifications: Option<NotificationAddresses>,
    /// None retains every Harness setting. Unset Model/Effort writes blank.
    pub harness: Option<(Harness, ModelAndEffort)>,
}

/// Recipient and sender for enabled Run notifications.
pub struct NotificationAddresses {
    pub to: String,
    pub from: String,
}

impl UserConfigDocument {
    /// Prepare existing text at `path`, rejecting anything a Run rejects
    /// before adding defaults. Paths in the completed settings use `home`.
    pub fn existing(text: &str, path: &Path, home: &Path) -> Result<Self> {
        Self::prepare(text, path, home)
    }

    /// Prepare a new User config at its defaults, with a suggested recipient
    /// if Setup found one. This never reads or writes a file.
    pub fn defaults(path: &Path, home: &Path, suggested_to: Option<String>) -> Result<Self> {
        Self::prepare(&with_email_to(suggested_to), path, home)
    }

    fn prepare(text: &str, path: &Path, home: &Path) -> Result<Self> {
        let settings = UserConfig::parse(text, path, home)?;
        let mut document: DocumentMut = text.parse()?;
        console::fleet::migrate_document(&mut document, &settings.console.fleet);
        let completed = complete(&document.to_string())?;
        let settings = UserConfig::parse(&completed, path, home)?;
        // Completion appends missing implicit sections after the original
        // text. Reparse that text so subsequent edits keep their placement.
        let mut document = completed.parse().context("can't parse the User config")?;
        separate_security_from_harness(&mut document);
        Ok(Self { document, settings })
    }

    /// Completed settings, used as Setup's question defaults.
    pub fn settings(&self) -> &UserConfig {
        &self.settings
    }

    /// Set an unconfigured `[steward]` from the fleet-steward skill's
    /// `fleet.conf` text, its `OWNERS` and `IGNORE`: whether it set them.
    /// Configured owners, or a file with none, change nothing.
    pub fn adopt_fleet_conf(&mut self, text: &str) -> Result<bool> {
        if self.settings.steward.is_configured() {
            return Ok(false);
        }
        let (owners, ignore) = steward::fleet_conf_lists(text)
            .context("its OWNERS or IGNORE holds something only a shell can expand")?;
        if owners.is_empty() {
            return Ok(false);
        }
        self.settings.steward = steward::Settings::from_lists(&owners, &ignore)?;
        let owners: toml_edit::Array = owners.iter().collect();
        set(&mut self.document, "steward", "owners", owners);
        let ignore: toml_edit::Array = ignore.iter().collect();
        set(&mut self.document, "steward", "ignore", ignore);
        Ok(true)
    }

    /// Return the completed text, applying only the supplied semantic
    /// changes. Consumes preparation so its settings cannot become stale.
    pub fn render(self, changes: Option<UserConfigChanges>) -> String {
        let mut document = self.document;
        if let Some(changes) = changes {
            if let Some(console) = changes.console {
                set(
                    &mut document,
                    "console",
                    "address",
                    console.address.as_str(),
                );
                if console.allowed_emails != self.settings.console.allowed_emails {
                    let emails: toml_edit::Array = console.allowed_emails.iter().collect();
                    set(&mut document, "console", "allowed_emails", emails);
                }
                if console.other_accounts != self.settings.console.other_accounts {
                    set(
                        &mut document,
                        "console",
                        "other_accounts",
                        console.other_accounts.value(),
                    );
                }
            }
            set(&mut document, "merge", "always", changes.merge_always);
            set(&mut document, "base", "fix", changes.base_fix);
            set(&mut document, "launch", "pull", changes.launch_pull);
            set(
                &mut document,
                "triage",
                "allow_ready_for_agent",
                changes.triage_allow_ready_for_agent,
            );
            set(&mut document, "security", "fix", changes.security_fix);
            set(&mut document, "security", "close", changes.security_close);
            set(&mut document, "security", "review", changes.security_review);
            set(
                &mut document,
                "email",
                "always",
                changes.notifications.is_some(),
            );
            if changes.notifications.is_none() {
                set(&mut document, "email", "unless_merged", false);
            }
            if let Some(notifications) = &changes.notifications {
                set(&mut document, "email", "from", notifications.from.as_str());
                set_email_to(&mut document, &notifications.to);
            }
            if let Some((harness, chosen)) = &changes.harness {
                set(&mut document, "harness", "default", harness.name());
                let section = format!("harness.{}", harness.name());
                for (key, value) in [("model", &chosen.model), ("effort", &chosen.effort)] {
                    set(&mut document, &section, key, value.as_deref().unwrap_or(""));
                }
            }
        }
        document.to_string()
    }
}

/// Keep Security in its own area when completion or an earlier Setup put
/// it between Harness sections. Moving only its table preserves its keys,
/// comments and values, and every other section's relative order.
fn separate_security_from_harness(document: &mut DocumentMut) {
    let Some(security_position) = document
        .get("security")
        .and_then(Item::as_table)
        .filter(|table| !table.is_implicit() && !table.is_dotted())
        .and_then(toml_edit::Table::position)
    else {
        return;
    };
    let Some(harness) = document.get("harness").and_then(Item::as_table) else {
        return;
    };
    let positions: Vec<isize> = std::iter::once(harness)
        .chain(harness.iter().filter_map(|(_, item)| item.as_table()))
        .filter(|table| !table.is_implicit() && !table.is_dotted())
        .filter_map(toml_edit::Table::position)
        .collect();
    let (Some(first), Some(last)) = (positions.iter().min(), positions.iter().max()) else {
        return;
    };
    if security_position > *first && security_position < *last {
        let mut end = *last;
        while let Some(next) = following_section(document.as_table(), end) {
            end = next.position().expect("a written section has a position");
        }
        document["security"]
            .as_table_mut()
            .expect("Security has a section")
            .set_position(Some(end + 1));
    }
}

/// Replace the file at `path` with `text` all at once, keeping its
/// permissions, so a failed write leaves it as it was.
pub fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    let permissions = std::fs::metadata(path)?.permissions();
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.as_file().set_permissions(permissions)?;
    file.persist(path)?;
    Ok(())
}

/// `text`, a User config a Run accepts, with each key it lacks added at its
/// default, as `DEFAULTS` writes it. Everything already in `text` stays as
/// it was: a missing key goes at the end of its section, and a missing
/// section, or a key of a section `text` names only in its subsections'
/// headers, after the last line of `text`. A key added to an inline table
/// gets no comment, as TOML has no place for one there.
fn complete(text: &str) -> Result<String> {
    let mut document: DocumentMut = text.parse().context("can't parse the User config")?;
    let has_email_example = email_example(&document).is_some();
    let defaults: DocumentMut = DEFAULTS.parse().expect("DEFAULTS is valid TOML");
    let mut missing = DocumentMut::new();
    complete_table(
        document.as_table_mut(),
        defaults.as_table(),
        missing.as_table_mut(),
    );
    if let Some(Item::Table(email)) = document.get_mut("email")
        && !email.is_dotted()
    {
        let defaults = defaults["email"].as_table().expect("DEFAULTS has [email]");
        note_email_to(email, defaults, has_email_example);
    }
    let mut completed = document.to_string();
    let missing = missing.to_string();
    let missing = missing.trim_start_matches('\n');
    if !missing.is_empty() && !completed.trim().is_empty() {
        if !completed.ends_with('\n') {
            completed.push('\n');
        }
        completed.push('\n');
    }
    completed.push_str(missing);
    Ok(completed)
}

/// Set `section.key`, which `document` holds, to `value`, keeping the
/// spacing and comment around the old value, and the comment in the same
/// column where the spaces before it allow. An equal value is left as it was
/// written. `section` may be a subsection, as `harness.claude`.
fn set(document: &mut DocumentMut, section: &str, key: &str, value: impl Into<toml_edit::Value>) {
    let value = value.into();
    let old = section
        .split('.')
        .try_fold(document.as_item_mut(), |item, name| {
            item.as_table_like_mut()?.get_mut(name)
        })
        .and_then(Item::as_table_like_mut)
        .and_then(|settings| settings.get_mut(key))
        .and_then(Item::as_value_mut)
        .unwrap_or_else(|| panic!("a completed User config has {section}.{key}"));
    set_value(old, value);
}

/// Replace a value using the same comment and array edits as Setup.
fn set_value(old: &mut toml_edit::Value, value: toml_edit::Value) {
    if let (Some(existing), Some(replacement)) = (old.as_array_mut(), value.as_array()) {
        edit_array(existing, replacement);
        return;
    }
    let same = match (old.as_bool(), old.as_str()) {
        (Some(old), _) => value.as_bool() == Some(old),
        (_, Some(old)) => value.as_str() == Some(old),
        _ => false,
    };
    if same {
        return;
    }
    let mut decor = old.decor().clone();
    let suffix = decor_suffix(&decor);
    let spaces = suffix.len() - suffix.trim_start_matches(' ').len();
    if spaces > 0 && suffix[spaces..].starts_with('#') {
        let width = |value: &toml_edit::Value| value.clone().decorated("", "").to_string().len();
        let spaces = (spaces + width(old)).saturating_sub(width(&value)).max(1);
        decor.set_suffix(format!(
            "{}{}",
            " ".repeat(spaces),
            suffix.trim_start_matches(' ')
        ));
    }
    *old = value;
    *old.decor_mut() = decor;
}

/// Retain element decoration and trailing comments when an allowlist changes.
/// Comments on removed entries stay before the closing bracket.
fn edit_array(existing: &mut toml_edit::Array, replacement: &toml_edit::Array) {
    for (index, value) in replacement.iter().enumerate() {
        if let Some(old) = existing.get(index) {
            if old.as_str() != value.as_str() {
                existing.replace(index, value.clone());
            }
        } else {
            let mut value = value.clone();
            let trailing = existing.trailing().as_str().unwrap_or("").to_string();
            if trailing.contains('\n') || trailing.contains('#') {
                // The old last entry's comment must precede the new entry.
                let closing_indent = trailing.rsplit('\n').next().unwrap_or("");
                let indent = existing
                    .iter()
                    .last()
                    .map(|last| decor_prefix(last.decor()))
                    .unwrap_or_default();
                let indent = indent.rsplit('\n').next().unwrap_or("");
                value.decor_mut().set_prefix(format!("{trailing}{indent}"));
                existing.set_trailing(format!("\n{closing_indent}"));
            }
            existing.push_formatted(value);
        }
    }
    let mut removed_decor = String::new();
    while existing.len() > replacement.len() {
        let removed = existing.remove(replacement.len());
        removed_decor.push_str(&decor_prefix(removed.decor()));
        removed_decor.push_str(&decor_suffix(removed.decor()));
    }
    if removed_decor.contains('#') {
        removed_decor.push_str(existing.trailing().as_str().unwrap_or(""));
        existing.set_trailing(removed_decor);
        existing.set_trailing_comma(!existing.is_empty());
    }
}

/// Set `email.to` in `document` to `to`. With no `email.to` there yet, it
/// takes the place of the commented-out one, if there is one, written as
/// the defaults would write it, with its comment.
fn set_email_to(document: &mut DocumentMut, to: &str) {
    let email = &mut document["email"];
    let has_to = email
        .as_table_like()
        .is_some_and(|settings| settings.contains_key("to"));
    if has_to {
        set(document, "email", "to", to);
        return;
    }
    if email.as_table().is_none_or(|email| email.is_dotted()) {
        let settings = email.as_table_like_mut().expect("[email] is a section");
        settings.insert("to", Item::Value(to.into()));
        return;
    }
    let example: DocumentMut = with_email_to(Some(to.to_string()))
        .parse()
        .expect("DEFAULTS is valid TOML");
    let (key, item) = example["email"]
        .as_table()
        .and_then(|example| example.get_key_value("to"))
        .expect("the example sets email.to");
    let mut key = key.clone();
    key.leaf_decor_mut().set_prefix("");
    let email = document["email"].as_table().expect("[email] is a section");
    let keys: Vec<String> = email.iter().map(|(key, _)| key.to_string()).collect();
    let mut place = keys.len();
    let prefix = match email_example(document) {
        Some(EmailExample::BeforeKey(name)) => {
            place = keys
                .iter()
                .position(|key| *key == name)
                .expect("the key is in [email]");
            let mut next = document["email"]
                .as_table_mut()
                .unwrap()
                .key_mut(&name)
                .unwrap();
            take_email_example(next.leaf_decor_mut())
        }
        Some(EmailExample::BeforeSection(position)) => {
            let next = section_at(document.as_table_mut(), position)
                .expect("the section is in the document");
            take_email_example(next.decor_mut())
        }
        Some(EmailExample::Trailing) => {
            let prefix = document.trailing().as_str().unwrap_or("");
            let (before, after) = split_email_example(prefix);
            let before = before.to_string();
            let after = after.to_string();
            document.set_trailing(after);
            before
        }
        None => String::new(),
    };
    key.leaf_decor_mut().set_prefix(prefix);
    let email = document["email"]
        .as_table_mut()
        .expect("[email] is a section");
    email.insert_formatted(&key, item.clone());
    // Each key keeps its place, and `to` goes just before the key at `place`,
    // or last: odd ranks for the keys that were there, an even one for `to`.
    let rank = |name: &str| match keys.iter().position(|key| key == name) {
        Some(at) => 2 * at + 1,
        None => 2 * place,
    };
    email.sort_values_by(|a, _, b, _| rank(a.get()).cmp(&rank(b.get())));
}

/// A comment after the last email key belongs to the following section's
/// prefix, or the document's trailing text. It still describes email.to.
enum EmailExample {
    BeforeKey(String),
    BeforeSection(isize),
    Trailing,
}

fn email_example(document: &DocumentMut) -> Option<EmailExample> {
    let email = document.get("email")?.as_table()?;
    if email.is_dotted() || email.is_implicit() {
        return None;
    }
    for (name, _) in email.iter() {
        let prefix = decor_prefix(email.key(name)?.leaf_decor());
        if prefix.lines().any(is_commented_out_email_to) {
            return Some(EmailExample::BeforeKey(name.to_string()));
        }
    }
    let position = email
        .position()
        .expect("an explicit section has a position");
    if let Some(next) = following_section(document.as_table(), position) {
        decor_prefix(next.decor())
            .lines()
            .any(is_commented_out_email_to)
            .then(|| EmailExample::BeforeSection(next.position().unwrap()))
    } else {
        document
            .trailing()
            .as_str()
            .unwrap_or("")
            .lines()
            .any(is_commented_out_email_to)
            .then_some(EmailExample::Trailing)
    }
}

/// Find the next written section, including nested Harness sections whose
/// headers can precede their parent's explicit header.
fn following_section(table: &toml_edit::Table, position: isize) -> Option<&toml_edit::Table> {
    let current = table
        .position()
        .filter(|at| *at > position && !table.is_implicit() && !table.is_dotted())
        .map(|_| table);
    table
        .iter()
        .filter_map(|(_, item)| item.as_table())
        .filter_map(|section| following_section(section, position))
        .chain(current)
        .min_by_key(|section| section.position().unwrap())
}

fn section_at(table: &mut toml_edit::Table, position: isize) -> Option<&mut toml_edit::Table> {
    if table.position() == Some(position) && !table.is_implicit() && !table.is_dotted() {
        return Some(table);
    }
    table
        .iter_mut()
        .filter_map(|(_, item)| item.as_table_mut())
        .find_map(|section| section_at(section, position))
}

fn take_email_example(decor: &mut toml_edit::Decor) -> String {
    let prefix = decor_prefix(decor);
    let (before, after) = split_email_example(&prefix);
    decor.set_prefix(after);
    before.to_string()
}

/// Remove only the example's line, retaining the adjacent comments on
/// either side for the inserted recipient and the next key or section.
fn split_email_example(prefix: &str) -> (&str, &str) {
    let mut end = 0;
    for line in prefix.split_inclusive('\n') {
        let start = end;
        end += line.len();
        if is_commented_out_email_to(line) {
            return (&prefix[..start], &prefix[end..]);
        }
    }
    unreachable!("the decoration contains the email example")
}

/// Add to `settings`, a table of a User config, each key of `defaults`, the
/// same table in `DEFAULTS`, that it lacks, and the same for each of its
/// subsections. A missing key goes at the end of `settings`, unless
/// `settings` has no header of its own, as `[harness]` with only
/// `[harness.claude]` written; then it goes, as does a missing subsection, in
/// `missing`, the same table of what is written after the file.
fn complete_table(
    settings: &mut toml_edit::Table,
    defaults: &toml_edit::Table,
    missing: &mut toml_edit::Table,
) {
    let implicit = settings.is_implicit() && !settings.is_dotted();
    for (key, item) in defaults.iter() {
        let default_key = defaults.key(key).expect("the key is in DEFAULTS");
        match (item, settings.get_mut(key)) {
            (Item::Table(default_settings), Some(Item::Table(settings))) => {
                let missing = missing.entry(key).or_insert_with(|| {
                    let mut table = toml_edit::Table::new();
                    table.set_implicit(true);
                    table.set_position(default_settings.position());
                    Item::Table(table)
                });
                let missing = missing
                    .as_table_mut()
                    .expect("a missing section is a table");
                complete_table(settings, default_settings, missing);
            }
            (
                Item::Table(default_settings),
                Some(Item::Value(toml_edit::Value::InlineTable(settings))),
            ) => complete_inline(settings, default_settings),
            (Item::Table(_), Some(_)) => unreachable!("a Run refuses {key} that isn't a section"),
            (Item::Table(_), None) => {
                missing.insert_formatted(default_key, item.clone());
            }
            (_, Some(_)) => {}
            (_, None) if implicit => {
                missing.set_implicit(false);
                missing.insert_formatted(default_key, item.clone());
            }
            (_, None) => {
                let mut key = default_key.clone();
                key.leaf_decor_mut().set_prefix("");
                settings.insert_formatted(&key, item.clone());
            }
        }
    }
}

/// Add to `settings`, an inline table of a User config, each key of
/// `defaults`, the same table in `DEFAULTS`, that it lacks, with no comment.
fn complete_inline(settings: &mut toml_edit::InlineTable, defaults: &toml_edit::Table) {
    for (key, item) in defaults.iter() {
        match (item, settings.get_mut(key)) {
            (Item::Table(defaults), Some(toml_edit::Value::InlineTable(settings))) => {
                complete_inline(settings, defaults)
            }
            (_, Some(_)) => {}
            (Item::Table(defaults), None) => {
                let mut table = toml_edit::InlineTable::new();
                complete_inline(&mut table, defaults);
                settings.insert(key, toml_edit::Value::InlineTable(table));
            }
            (_, None) => {
                let mut value = item.as_value().expect("DEFAULTS has only values").clone();
                value.decor_mut().clear();
                settings.insert(key, value);
            }
        }
    }
}

/// With no `email.to` in `email`, and no commented-out one either, add the
/// commented-out example line from
/// `defaults`, the `[email]` section of `DEFAULTS`, just before `email.from`:
/// `email.to` has no default to write.
fn note_email_to(email: &mut toml_edit::Table, defaults: &toml_edit::Table, has_example: bool) {
    if email.contains_key("to") || has_example {
        return;
    }
    let example = decor_prefix(
        defaults
            .key("from")
            .expect("DEFAULTS has email.from")
            .leaf_decor(),
    );
    let Some(mut from) = email.key_mut("from") else {
        return;
    };
    let decor = from.leaf_decor_mut();
    decor.set_prefix(format!("{example}{}", decor_prefix(decor)));
}

/// The text `decor` puts before a key: the comment and blank lines above it,
/// and its indent.
fn decor_prefix(decor: &toml_edit::Decor) -> String {
    decor
        .prefix()
        .and_then(|prefix| prefix.as_str())
        .unwrap_or("")
        .to_string()
}

/// The text `decor` puts after a value: the spaces and comment that end its
/// line.
fn decor_suffix(decor: &toml_edit::Decor) -> String {
    decor
        .suffix()
        .and_then(|suffix| suffix.as_str())
        .unwrap_or("")
        .to_string()
}

/// Whether `line`, in the `[email]` section, is a commented-out `to` line.
fn is_commented_out_email_to(line: &str) -> bool {
    line.trim()
        .strip_prefix('#')
        .and_then(|comment| comment.trim_start().strip_prefix("to"))
        .is_some_and(|rest| rest.trim_start().starts_with('='))
}

/// The User config Setup writes with no answers: every key at its default,
/// each with what it does and that default. `email.to` has no default, so it
/// is the one key written commented out.
pub const DEFAULTS: &str = r#"launch_directories = []  # additional known Launch directories for API starts; cron directories are included automatically; default []

[merge]
always = false   # every Ticket run Self-merges, without the merge word; default false
label_from = {}  # GitHub logins allowed to request Self-merge with an issue label, keyed by "owner/repo"; default empty
self_merge_check = {}  # command before Self-merge, keyed by "owner/repo"; default empty

[base]
fix = false      # every Ticket run may start a Base fix, without the base-fix word; default false

[delivery]
sign_off_hold = {}   # one check and hold label per owner/repo; default empty

[launch]
pull = false     # every Ticket run first fast-forwards your checkout of the Base branch; default false

[email]
always = false                  # every Ticket run sends a Run notification, without the email word; default false
unless_merged = false           # every Ticket run sends a Run notification unless it merged, without the email-unless-merged word; default false
# to = "you@example.com"        # where email goes when the command names no address; no default
from = "onboarding@resend.dev"  # the sender; default onboarding@resend.dev, which only delivers to your Resend account's address
to_by_repo = {}                 # Run notification recipients keyed by "owner/repo"; default empty, falling back to email.to

[review]
merge = false          # Review runs Self-merge only with this opt-in or a merge command word; default false
commands_by_repo = {}   # extra validation commands for each "owner/repo" in every Review run; default empty

[fix]
behind = {}   # minimum commits behind the Base branch for each "owner/repo" in a Fix Pass; default empty

[logs]
dir = "~/.thirdshift/logs"   # the root of the logs, each repository's in <owner>/<repo>/; default ~/.thirdshift/logs
waiting_line_minutes = 5   # check quiet sessions and repeat unchanged waiting lines; default 5 minutes

[otlp]
endpoint = ""   # optional OTLP/HTTP traces URL, including /v1/traces; default blank (off); Security runs never export

[inbox]
days = 7             # days to keep Resolved and rows GitHub cannot speak for; default 7
silent_minutes = 10   # minutes without growth in either log before a Command is Silent; default 10
silence_limit_minutes = 120   # minutes a session may stay quiet before thirdshift ends it; 0 is off; default 120

[console]
address = ""        # HTTPS address for console install, e.g. https://console.example.com; default blank
port = 8711          # localhost port for the Console; 0 chooses a free port; default 8711
allowed_emails = []  # addresses that may sign in; empty requires --no-sign-in; default []
address_scopes = {}  # an address absent here has all five scopes; CLI-only; default {}
fleet = []           # named Console addresses; tokens live in Credentials; default []
report = []          # Consoles this machine pushes its Run metrics to; tokens live in Credentials; CLI-only; default []
other_accounts = "none" # none, readable, or a list of local account names; read-only; default none
theme = "focus-auto" # focus/plain/press/signal/garden/factory, with -auto/-light/-dark; default focus-auto
hidden_sections = [] # needs-you/ready-for-review/landing/working/done/resolved; default []

[activity]
quiet_skips = false   # a skipped Pass prints nothing, leaving only its Activity log line; default false

[spec]
parallel = 3   # how many Tickets a Spec run runs at once; default 3

[resources]
min_available_memory_mb = 0   # delay new sessions below this available RAM in MB; 0 disables; default 0
max_load_per_cpu_percent = 0  # delay new sessions above this one-minute load per logical CPU (%); 0 disables; default 0
min_available_disk_mb = 5120  # delay new sessions below this free disk space in MB where worktrees and temporary files go; 0 disables; default 5120

[pass]
command_limit = 1   # how many Commands running on one repository on this machine stop a Pass starting another; default 1

[pickup]
failure_limit = 3   # how many open issues the factory failed on stop a Pickup run taking another; default 3
wait_minutes = 5   # minutes since the latest shaping event before an issue is Ready; 0 disables waiting; default 5
order = "lowest-first"   # which Ready issue a Pickup run takes, lowest-first or highest-first; default lowest-first

[harness]
default = "claude"   # the Harness every Ticket run's sessions run on, claude, codex, agy, grok, muse, opencode or kimi; default claude
routes = []   # ordered routes Plan usage chooses among: Harness names, or { harness, model, effort, max_utilization, allow_credits } tables; default [], harness.default alone
issue_routes = {}   # Harness, Model and optional Effort keyed by the name in a trusted route:<name> issue label; default empty
max_utilization = 100   # the Plan window utilization percentage, 1 to 100, at which a route gives way to the next; default 100, only when used up

[harness.claude]
model = ""    # the Model Claude Code's sessions run on; default blank, for Claude Code's own
effort = ""   # how hard that Model reasons; default blank, for Claude Code's own

[harness.codex]
model = ""    # the Model Codex's sessions run on; default blank, for Codex's own
effort = ""   # how hard that Model reasons; default blank, for Codex's own

[harness.agy]
model = ""    # the Model Antigravity CLI's sessions run on; default blank, for agy's own
effort = ""   # how hard that Model reasons; default blank, for agy's own

[harness.grok]
model = ""    # the Model Grok Build's sessions run on; default blank, for Grok Build's own
effort = ""   # how hard that Model reasons; default blank, for Grok Build's own

[harness.muse]
model = ""    # the Model Muse Code's sessions run on; default blank, for Muse Code's own
effort = ""   # how hard that Model reasons; default blank, for Muse Code's own

[harness.opencode]
model = ""    # the Model OpenCode's sessions run on, provider/model; default blank, for OpenCode's own
effort = ""   # the Model's variant, passed as #effort; default blank, for OpenCode's own

[harness.kimi]
model = ""    # the Model alias in Kimi Code's config its sessions run on; default blank, for Kimi Code's default_model
effort = ""   # leave blank: Kimi Code takes its thinking from its own config; default blank

[triage]
allow_ready_for_agent = false   # keep recommended ready-for-agent on filed issues; default false
read_machine = []   # repositories ("owner/repo") whose Triage runs read the whole machine in the read-only sandbox, as --read-machine does; default none
read_token_file = {}   # App-minted read-only GitHub token file, as a path or an "owner/repo" map; default none

[trust]
authors = {}                     # named issue authors keyed by "owner/repo"; default empty
author_triage_roles = {}          # allowed roles keyed by "owner/repo"; default ["ready-for-human"]

[security]
fix = false   # Security runs may fix reproduced findings; default false
close = true   # Security runs may close a finding their fix merged, when fixing is allowed; default true
close_unreproduced = false  # close after two completed Security runs fail to reproduce a finding; default false
review = false   # Ticket runs review their change for Security findings; default false
harness = ""   # the Harness for Security runs, unless the command names one, and for every Security review; default blank; blank or missing leaves Security runs on harness.default, or Claude Code if that is missing, and Security reviews on their Command's Harness
routes = []   # ordered routes for Security runs and Security reviews after security.harness, as harness.routes takes them; default [], falling back through harness.routes

[scoring]
owners = []   # GitHub owners whose repositories Scoring runs search; default [] (configure before score)
sample_size = 10   # maximum pull requests per sample, spread across Harness and Model pairs; default 10
harness = "claude"   # the Grader's Harness; default claude
model = ""   # the Grader's Model; default blank, for the Harness's own
fallback_harness = "codex"   # the second Grader's Harness when the first matches the Run's Model; default codex
fallback_model = ""   # the second Grader's Model; default blank, for the second Harness's own

[steward]
owners = []   # GitHub owners whose open agent-failed issues steward --check lists; default [] (configure before steward --check)
ignore = []   # regular expressions for Activity log lines, running Commands and agent-failed issues steward --check leaves out; default none

[trial]
memory_high = "1G"   # throttle each Trial and Grader scope past this; default 1G
memory_max = "2G"   # kill each Trial and Grader scope past this, voiding the Trial; default 2G
memory_swap_max = "1G"   # swap each Trial and Grader scope may use; default 1G
"#;

/// The line `DEFAULTS` holds for `email.to`, which has no default.
const NO_EMAIL_TO: &str = r#"# to = "you@example.com"        # where email goes when the command names no address; no default"#;

/// `DEFAULTS` with `email.to` set to `to`, if there is one.
fn with_email_to(to: Option<String>) -> String {
    let Some(to) = to else {
        return DEFAULTS.to_string();
    };
    let (_, comment) = NO_EMAIL_TO.split_once("  # ").unwrap();
    let line = format!("to = {}", Value::String(to));
    DEFAULTS.replace(NO_EMAIL_TO, &format!("{line:<31} # {comment}"))
}

/// `value`, which `file` gives the setting `key`, as a whole number from 1
/// up, or an error naming both if it is anything else.
fn minutes(value: &Value, key: &str, file: &str) -> Result<Duration> {
    value.as_integer()
        .filter(|minutes| *minutes > 0)
        .and_then(|minutes| u64::try_from(minutes).ok()?.checked_mul(60))
        .map(Duration::from_secs)
        .with_context(|| format!("{key} must be a whole number of minutes from 1 up within the supported range in {file}"))
}

/// Like [`minutes`], but 0 is allowed and turns the setting off.
fn minutes_or_off(value: &Value, key: &str, file: &str) -> Result<Option<Duration>> {
    value
        .as_integer()
        .and_then(|minutes| u64::try_from(minutes).ok()?.checked_mul(60))
        .map(|seconds| (seconds > 0).then(|| Duration::from_secs(seconds)))
        .with_context(|| {
            format!("{key} must be a whole number of minutes from 0 up within the supported range in {file}")
        })
}

fn whole_number_from_1(value: &Value, key: &str, file: &str) -> Result<NonZeroUsize> {
    value
        .as_integer()
        .and_then(|n| usize::try_from(n).ok())
        .and_then(NonZeroUsize::new)
        .with_context(|| format!("{key} must be a whole number from 1 up in {file}"))
}

/// `settings`, the section `[harness.<harness>]` of `file`, as the Model and
/// Effort set for that Harness, each blank to leave it to the Harness. Any
/// other key, or a value that isn't a string, is an error naming it.
fn model_and_effort(settings: &Table, harness: &str, file: &str) -> Result<ModelAndEffort> {
    let mut set = ModelAndEffort::default();
    for (key, value) in settings {
        let setting = match key.as_str() {
            "model" => &mut set.model,
            "effort" => &mut set.effort,
            _ => bail!("unknown key harness.{harness}.{key} in {file}"),
        };
        let Value::String(value) = value else {
            bail!(
                "harness.{harness}.{key} must be a quoted string, blank for {harness}'s own default, in {file}"
            );
        };
        *setting = Some(value.clone()).filter(|value| !value.is_empty());
    }
    Ok(set)
}

/// `$HOME`, and the User config's path under it.
pub fn home_and_path() -> Result<(PathBuf, PathBuf)> {
    let home = home()?;
    let path = home.join(".thirdshift/config.toml");
    Ok((home, path))
}

/// The user's home folder, `$HOME`, where `~/.thirdshift` is.
pub fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .context("HOME is not set")
}

/// `path` as an absolute path, with a leading `~` expanded to `home`, or
/// `None` if it is relative: the directory a Run is launched from is no base
/// for a setting that holds for every Run.
pub(crate) fn expand_home(path: &str, home: &Path) -> Option<PathBuf> {
    let path = match path.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) => home.join(rest.strip_prefix('/')?),
        None => PathBuf::from(path),
    };
    path.is_absolute().then_some(path)
}

/// Formatting assertions below and in Setup compare the retained sections,
/// after verifying the only new root default preceding them.
#[cfg(test)]
pub(crate) fn without_launch_directories_default(text: &str) -> String {
    let mut document: DocumentMut = text.parse().unwrap();
    let added = document.remove("launch_directories").expect("root default");
    assert_eq!(added.as_array().map(|array| array.is_empty()), Some(true));
    document.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<UserConfig> {
        UserConfig::parse(
            text,
            Path::new("/home/me/.thirdshift/config.toml"),
            Path::new("/home/me"),
        )
    }

    #[test]
    fn sign_off_hold_config_matches_repository_keys_without_regard_to_case() {
        let config = parse(r#"
            [delivery]
            sign_off_hold = { "Acme/Widgets" = { check = "Visual sign-off", label = "Needs-Sign-Off" }, "acme/other" = { check = "QA", label = "hold" } }
        "#).unwrap();
        let repo = Repo {
            owner: "ACME".into(),
            name: "widgets".into(),
        };
        assert_eq!(config.sign_off_holds.len(), 2);
        assert_eq!(
            config.sign_off_hold(&repo),
            Some(&SignOffHold {
                check: "Visual sign-off".into(),
                label: "Needs-Sign-Off".into(),
            })
        );
    }

    #[test]
    fn sign_off_hold_config_refuses_blank_checks_and_labels() {
        for (check, label) in [(" ", "needs-sign-off"), ("Visual sign-off", "")] {
            let error = parse(&format!(
                "[delivery]\nsign_off_hold = {{ \"acme/widgets\" = {{ check = {check:?}, label = {label:?} }} }}"
            )).unwrap_err();
            assert!(format!("{error:#}").contains("requires a nonblank check and label"));
        }
    }

    #[test]
    fn sign_off_hold_config_refuses_duplicate_repositories() {
        let error = parse(
            r#"
            [delivery.sign_off_hold]
            "acme/widgets" = { check = "Visual sign-off", label = "needs-sign-off" }
            "Acme/Widgets" = { check = "QA", label = "hold" }
        "#,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("duplicate repository"));
    }

    #[test]
    fn triage_read_machine_opts_in_named_repositories_whatever_their_case() {
        let repo = |owner: &str, name: &str| Repo {
            owner: owner.into(),
            name: name.into(),
        };
        let widgets = repo("acme", "widgets");
        assert!(!parse("").unwrap().triage_reads_machine(&widgets));
        let config = parse("[triage]\nread_machine = [\"Acme/Widgets\"]\n").unwrap();
        assert!(config.triage_reads_machine(&widgets));
        assert!(config.triage_reads_machine(&repo("ACME", "WIDGETS")));
        assert!(!config.triage_reads_machine(&repo("acme", "gadgets")));
        for text in [
            "[triage]\nread_machine = \"acme/widgets\"\n",
            "[triage]\nread_machine = [\"widgets\"]\n",
            "[triage]\nread_machine = [\"acme/widgets/extra\"]\n",
            "[triage]\nread_machine = [7]\n",
        ] {
            let error = format!("{:#}", parse(text).unwrap_err());
            assert!(error.contains("triage.read_machine"), "{text}: {error}");
        }
    }

    #[test]
    fn memory_and_load_limits_are_opt_in_and_disk_waits_by_default() {
        let defaults = parse("").unwrap();
        assert_eq!(defaults.resources.min_available_memory_mb, 0);
        assert_eq!(defaults.resources.max_load_per_cpu_percent, 0);
        assert_eq!(defaults.resources.min_available_disk_mb, 5120);
        let config = parse(
            "[resources]\nmin_available_memory_mb = 2048\nmax_load_per_cpu_percent = 100\nmin_available_disk_mb = 0\n",
        )
        .unwrap();
        assert_eq!(config.resources.min_available_memory_mb, 2048);
        assert_eq!(config.resources.max_load_per_cpu_percent, 100);
        assert_eq!(config.resources.min_available_disk_mb, 0);
        let memory_only = parse("[resources]\nmin_available_memory_mb = 2048\n").unwrap();
        assert_eq!(memory_only.resources.min_available_disk_mb, 5120);
        for text in [
            "[resources]\nmin_available_disk_mb = -1\n",
            "[resources]\nmin_available_memory_mb = -1\n",
            "[resources]\nmin_available_memory_mb = 1.5\n",
            "[resources]\nmax_load_per_cpu_percent = -1\n",
            "[resources]\nunknown = 3\n",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn review_commands_preserve_shell_text_and_order_and_match_repository_case() {
        let config = parse(
            r#"[review.commands_by_repo]
"ACME/Widgets" = ['printf "%s\n" "two words"', "cargo test --test slow"]
"other/repo" = []
"#,
        )
        .unwrap();
        let repo = Repo {
            owner: "acme".into(),
            name: "WIDGETS".into(),
        };
        assert_eq!(
            config.review.commands_for(&repo),
            [r#"printf "%s\n" "two words""#, "cargo test --test slow"]
        );
        assert!(
            config
                .review
                .commands_for(&Repo {
                    owner: "other".into(),
                    name: "repo".into()
                })
                .is_empty()
        );
        assert!(
            config
                .review
                .commands_for(&Repo {
                    owner: "unlisted".into(),
                    name: "repo".into()
                })
                .is_empty()
        );
    }

    #[test]
    fn invalid_review_commands_name_the_config_and_reject_ambiguous_or_empty_entries() {
        for text in [
            "review = []",
            "[review]\nunknown = true",
            "[review]\ncommands_by_repo = []",
            "[review.commands_by_repo]\n'widgets' = []",
            "[review.commands_by_repo]\n'acme/' = []",
            "[review.commands_by_repo]\n'acme/widget s' = []",
            "[review.commands_by_repo]\n'acme/widgets/extra' = []",
            "[review.commands_by_repo]\n'acme/widgets' = 'cargo test'",
            "[review.commands_by_repo]\n'acme/widgets' = [1]",
            "[review.commands_by_repo]\n'acme/widgets' = [' ']",
            "[review.commands_by_repo]\n'Acme/Widgets' = []\n'acme/widgets' = []",
        ] {
            let error = format!("{:#}", parse(text).expect_err(text));
            assert!(error.contains("invalid [review]"), "{text}: {error}");
            assert!(error.contains("config.toml"), "{text}: {error}");
        }
    }

    #[test]
    fn the_defaults_setup_writes_are_what_a_run_does_with_no_user_config() {
        let mut config = parse(DEFAULTS).unwrap();
        assert_eq!(
            config.email.from.as_deref(),
            Some(crate::email::DEFAULT_FROM)
        );
        config.email.from = None;
        assert_eq!(config.harness.default, Some(Harness::Claude));
        config.harness.default = None;
        assert_eq!(config.security_fix, Some(false));
        config.security_fix = None;
        assert_eq!(config.security_close, Some(true));
        config.security_close = None;
        assert_eq!(config, UserConfig::defaults(Path::new("/home/me")));
    }

    #[test]
    fn every_default_key_has_a_comment_giving_what_it_does_and_its_default() {
        let mut section = "";
        let mut keys = Vec::new();
        for line in DEFAULTS.lines().filter(|line| !line.is_empty()) {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name;
                continue;
            }
            let (setting, comment) = line.split_once(" # ").unwrap_or_else(|| {
                panic!("no trailing comment on [{section}] {line:?}");
            });
            assert!(comment.contains("default"), "[{section}] {line:?}");
            let key = setting.trim_start_matches("# ").split(' ').next().unwrap();
            keys.push(if section.is_empty() {
                key.into()
            } else {
                format!("{section}.{key}")
            });
        }
        assert_eq!(
            keys,
            [
                "launch_directories",
                "merge.always",
                "merge.label_from",
                "merge.self_merge_check",
                "base.fix",
                "delivery.sign_off_hold",
                "launch.pull",
                "email.always",
                "email.unless_merged",
                "email.to",
                "email.from",
                "email.to_by_repo",
                "review.merge",
                "review.commands_by_repo",
                "fix.behind",
                "logs.dir",
                "logs.waiting_line_minutes",
                "otlp.endpoint",
                "inbox.days",
                "inbox.silent_minutes",
                "inbox.silence_limit_minutes",
                "console.address",
                "console.port",
                "console.allowed_emails",
                "console.address_scopes",
                "console.fleet",
                "console.report",
                "console.other_accounts",
                "console.theme",
                "console.hidden_sections",
                "activity.quiet_skips",
                "spec.parallel",
                "resources.min_available_memory_mb",
                "resources.max_load_per_cpu_percent",
                "resources.min_available_disk_mb",
                "pass.command_limit",
                "pickup.failure_limit",
                "pickup.wait_minutes",
                "pickup.order",
                "harness.default",
                "harness.routes",
                "harness.issue_routes",
                "harness.max_utilization",
                "harness.claude.model",
                "harness.claude.effort",
                "harness.codex.model",
                "harness.codex.effort",
                "harness.agy.model",
                "harness.agy.effort",
                "harness.grok.model",
                "harness.grok.effort",
                "harness.muse.model",
                "harness.muse.effort",
                "harness.opencode.model",
                "harness.opencode.effort",
                "harness.kimi.model",
                "harness.kimi.effort",
                "triage.allow_ready_for_agent",
                "triage.read_machine",
                "triage.read_token_file",
                "trust.authors",
                "trust.author_triage_roles",
                "security.fix",
                "security.close",
                "security.close_unreproduced",
                "security.review",
                "security.harness",
                "security.routes",
                "scoring.owners",
                "scoring.sample_size",
                "scoring.harness",
                "scoring.model",
                "scoring.fallback_harness",
                "scoring.fallback_model",
                "steward.owners",
                "steward.ignore",
                "trial.memory_high",
                "trial.memory_max",
                "trial.memory_swap_max",
            ]
        );
        let commented_out: Vec<&str> = DEFAULTS
            .lines()
            .filter(|line| line.starts_with('#'))
            .collect();
        assert_eq!(commented_out, [NO_EMAIL_TO]);
    }

    #[test]
    fn a_suggested_address_sets_email_to_in_place_of_the_commented_out_line() {
        assert!(DEFAULTS.contains(&format!("\n{NO_EMAIL_TO}\n")));
        let path = Path::new("/home/me/.thirdshift/config.toml");
        let home = Path::new("/home/me");
        assert_eq!(
            UserConfigDocument::defaults(path, home, None)
                .unwrap()
                .render(None),
            DEFAULTS
        );
        let document =
            UserConfigDocument::defaults(path, home, Some("o\"brien@example.com".to_string()))
                .unwrap();
        assert_eq!(
            document.settings().email.to.as_deref(),
            Some("o\"brien@example.com")
        );
        let text = document.render(None);
        let config = parse(&text).unwrap();
        assert_eq!(config.email.to.as_deref(), Some("o\"brien@example.com"));
        let line = text.lines().find(|line| line.starts_with("to = ")).unwrap();
        let from = text
            .lines()
            .find(|line| line.starts_with("from = "))
            .unwrap();
        assert_eq!(
            line.find(" # "),
            from.find("  # ").map(|at| at + 1),
            "{text}"
        );
    }

    #[test]
    fn the_harness_section_sets_the_default_harness_and_a_model_and_effort_for_each() {
        let config = parse(
            "[harness]\ndefault = \"codex\"\n\n\
             [harness.claude]\nmodel = \"opus\"\neffort = \"\"\n\n\
             [harness.codex]\nmodel = \"gpt-6.1-sol\"\neffort = \"max\"\n",
        )
        .unwrap();

        assert_eq!(
            config.harness,
            harness::Settings {
                default: Some(Harness::Codex),
                claude: ModelAndEffort {
                    model: Some("opus".to_string()),
                    effort: None,
                },
                codex: ModelAndEffort {
                    model: Some("gpt-6.1-sol".to_string()),
                    effort: Some("max".to_string()),
                },
                ..harness::Settings::default()
            }
        );
        assert_eq!(parse("").unwrap().harness, harness::Settings::default());
    }

    #[test]
    fn a_harness_setting_thirdshift_cant_use_is_an_error_naming_it() {
        for (text, error) in [
            (
                "[harness]\ndefault = \"gemini\"\n",
                "harness.default must be claude or codex or agy or grok or muse or opencode or kimi, not \"gemini\"",
            ),
            (
                "[harness]\ndefault = true\n",
                "harness.default must be a quoted name",
            ),
            ("[harness]\nmodel = \"opus\"\n", "unknown key harness.model"),
            (
                "[harness.gemini]\nmodel = \"x\"\n",
                "unknown key harness.gemini",
            ),
            (
                "[harness]\nclaude = \"opus\"\n",
                "harness.claude must be the section [harness.claude]",
            ),
            (
                "[harness.claude]\nmodels = \"opus\"\n",
                "unknown key harness.claude.models",
            ),
            (
                "[harness.codex]\neffort = 3\n",
                "harness.codex.effort must be a quoted string",
            ),
            (
                "harness = \"claude\"\n",
                "harness must be the section [harness]",
            ),
        ] {
            let error_text = format!("{:#}", parse(text).unwrap_err());

            assert!(error_text.contains(error), "{text:?}: {error_text}");
            let prepared_error = UserConfigDocument::existing(
                text,
                Path::new("/home/me/.thirdshift/config.toml"),
                Path::new("/home/me"),
            )
            .err()
            .unwrap();
            assert_eq!(format!("{prepared_error:#}"), error_text);
        }
    }

    #[test]
    fn merge_always_is_read() {
        assert!(parse("[merge]\nalways = true\n").unwrap().merge_always);
        assert!(!parse("[merge]\nalways = false\n").unwrap().merge_always);
        assert!(!parse("").unwrap().merge_always);
    }

    #[test]
    fn base_fix_is_read() {
        assert!(parse("[base]\nfix = true\n").unwrap().base_fix);
        assert!(!parse("[base]\nfix = false\n").unwrap().base_fix);
        assert!(!parse("").unwrap().base_fix);
    }

    #[test]
    fn security_close_is_read_and_must_be_a_bool() {
        assert_eq!(
            parse("[security]\nclose = true\n").unwrap().security_close,
            Some(true)
        );
        assert_eq!(
            parse("[security]\nclose = false\n").unwrap().security_close,
            Some(false)
        );
        assert_eq!(parse("").unwrap().security_close, None);
        let error = parse("[security]\nclose = \"yes\"\n").unwrap_err();
        assert!(
            format!("{error:#}").contains("security.close must be true or false"),
            "{error:#}"
        );
    }

    #[test]
    fn launch_pull_is_read() {
        assert!(parse("[launch]\npull = true\n").unwrap().launch_pull);
        assert!(!parse("[launch]\npull = false\n").unwrap().launch_pull);
        assert!(!parse("").unwrap().launch_pull);
    }

    #[test]
    fn spec_parallel_is_read_and_defaults_to_3() {
        let config = parse("[spec]\nparallel = 5\n").unwrap();
        assert_eq!(config.spec_parallel.get(), 5);
        for text in ["", "[spec]\n"] {
            assert_eq!(parse(text).unwrap().spec_parallel.get(), 3, "{text:?}");
        }
    }

    #[test]
    fn pickup_failure_limit_is_read_and_defaults_to_3() {
        let config = parse("[pickup]\nfailure_limit = 1\n").unwrap();
        assert_eq!(config.pickup_failure_limit.get(), 1);
        for text in ["", "[pickup]\n"] {
            let config = parse(text).unwrap();
            assert_eq!(config.pickup_failure_limit.get(), 3, "{text:?}");
            assert!(config.warnings.is_empty(), "{text:?}");
        }
    }

    #[test]
    fn an_old_pickup_limit_of_any_value_is_ignored_with_a_warning_naming_failure_limit() {
        for value in ["10", "0", "\"3\"", "true"] {
            let config = parse(&format!("[pickup]\nlimit = {value}\nfailure_limit = 2\n")).unwrap();
            assert_eq!(config.pickup_failure_limit.get(), 2, "{value}");
            assert_eq!(
                config.warnings,
                [
                    "pickup.limit is ignored: a Pickup run now counts the issues it failed on, \
                     up to pickup.failure_limit; remove pickup.limit from the User config \
                     /home/me/.thirdshift/config.toml"
                ],
                "{value}"
            );
        }
        assert_eq!(
            parse("[pickup]\nlimit = 10\n")
                .unwrap()
                .pickup_failure_limit
                .get(),
            3
        );
    }

    #[test]
    fn command_limit_is_read_and_defaults_to_1() {
        let config = parse("[pass]\ncommand_limit = 2\n").unwrap();
        assert_eq!(config.command_limit.get(), 2);
        for text in ["", "[pass]\n"] {
            assert_eq!(parse(text).unwrap().command_limit.get(), 1, "{text:?}");
        }
    }

    #[test]
    fn trial_memory_caps_are_read_and_default_from_measurement() {
        let config = parse(
            "[trial]\nmemory_high = \"512M\"\nmemory_max = \"1G\"\nmemory_swap_max = \"256M\"\n",
        )
        .unwrap();
        assert_eq!(config.trial_caps.high, "512M");
        assert_eq!(config.trial_caps.max, "1G");
        assert_eq!(config.trial_caps.swap_max, "256M");
        for text in ["", "[trial]\n"] {
            let config = parse(text).unwrap();
            assert_eq!(config.trial_caps.high, crate::scope::DEFAULT_MEMORY_HIGH);
            assert_eq!(config.trial_caps.max, crate::scope::DEFAULT_MEMORY_MAX);
            assert_eq!(
                config.trial_caps.swap_max,
                crate::scope::DEFAULT_MEMORY_SWAP_MAX
            );
        }
    }

    #[test]
    fn pickup_order_is_read_and_defaults_to_lowest_first() {
        use crate::ready::PickupOrder;

        let config = parse("[pickup]\norder = \"highest-first\"\n").unwrap();
        assert_eq!(config.pickup_order, PickupOrder::HighestFirst);
        let config = parse("[pickup]\norder = \"lowest-first\"\n").unwrap();
        assert_eq!(config.pickup_order, PickupOrder::LowestFirst);
        for text in ["", "[pickup]\n"] {
            assert_eq!(
                parse(text).unwrap().pickup_order,
                PickupOrder::LowestFirst,
                "{text:?}"
            );
        }
        for value in ["\"lowest\"", "\"highest\"", "\"\"", "true", "3"] {
            let error = parse(&format!("[pickup]\norder = {value}\n")).unwrap_err();
            assert!(
                error.to_string().contains("pickup.order must be"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn trial_memory_caps_refuse_what_systemd_cannot_use() {
        for text in [
            "[trial]\nmemory_high = \"much\"\n",
            "[trial]\nmemory_max = 512\n",
            "[trial]\nmemory_swap_max = \"\"\n",
            "[trial]\nparallel = 2\n",
        ] {
            assert!(parse(text).is_err(), "{text:?} must be refused");
        }
    }

    #[test]
    fn email_settings_are_read() {
        let config = parse("[email]\nto = \"me@example.com\"\nfrom = \"ts@acme.dev\"\n").unwrap();
        assert_eq!(config.email.to.as_deref(), Some("me@example.com"));
        assert_eq!(config.email.from.as_deref(), Some("ts@acme.dev"));
        assert_eq!(parse("[email]\n").unwrap().email, EmailSettings::default());
        assert!(parse("[email]\nalways = true\n").unwrap().email.always);
        assert!(!parse("[email]\nalways = false\n").unwrap().email.always);
        assert!(
            parse("[email]\nunless_merged = true\n")
                .unwrap()
                .email
                .unless_merged
        );
        assert!(
            !parse("[email]\nalways = true\n")
                .unwrap()
                .email
                .unless_merged
        );
    }

    #[test]
    fn activity_quiet_skips_is_read_and_defaults_to_false() {
        assert!(
            parse("[activity]\nquiet_skips = true\n")
                .unwrap()
                .quiet_skips
        );
        for text in ["", "[activity]\n", "[activity]\nquiet_skips = false\n"] {
            assert!(!parse(text).unwrap().quiet_skips, "{text:?}");
        }
    }

    #[test]
    fn waiting_line_interval_defaults_to_five_minutes_and_reads_whole_minutes() {
        for text in ["", "[logs]\n"] {
            assert_eq!(
                parse(text).unwrap().waiting_line_interval,
                Duration::from_secs(300)
            );
        }
        let text = "[logs]\nwaiting_line_minutes = 2\n";
        assert_eq!(
            parse(text).unwrap().waiting_line_interval,
            Duration::from_secs(120)
        );
        let path = Path::new("/home/me/.thirdshift/config.toml");
        let document = UserConfigDocument::existing(text, path, Path::new("/home/me")).unwrap();
        let rendered = document.render(None);
        assert_eq!(
            parse(&rendered).unwrap().waiting_line_interval,
            Duration::from_secs(120)
        );
        for value in ["0", "-1", "1.5", "true", "'5'", "9223372036854775807"] {
            let error = parse(&format!("[logs]\nwaiting_line_minutes = {value}\n")).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("logs.waiting_line_minutes must be a whole number"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn the_silence_limit_defaults_to_two_hours_and_zero_turns_it_off() {
        for text in ["", "[inbox]\n"] {
            let config = parse(text).unwrap();
            assert_eq!(config.silence_limit, Some(Duration::from_secs(7_200)));
            assert_eq!(config.effective_silence_limit(), config.silence_limit);
            assert!(config.warnings.is_empty(), "{text:?}");
        }
        let config = parse("[inbox]\nsilence_limit_minutes = 30\n").unwrap();
        assert_eq!(
            config.effective_silence_limit(),
            Some(Duration::from_secs(1_800))
        );
        let config = parse("[inbox]\nsilence_limit_minutes = 0\n").unwrap();
        assert_eq!(config.effective_silence_limit(), None);
        assert!(config.warnings.is_empty());
        for value in ["-1", "1.5", "true", "'5'", "9223372036854775807"] {
            let error = parse(&format!("[inbox]\nsilence_limit_minutes = {value}\n")).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("inbox.silence_limit_minutes must be a whole number"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn a_silence_limit_at_or_below_the_silent_time_warns_and_uses_twice_it() {
        for limit in [5, 10] {
            let config = parse(&format!(
                "[inbox]\nsilent_minutes = 10\nsilence_limit_minutes = {limit}\n"
            ))
            .unwrap();
            assert_eq!(
                config.effective_silence_limit(),
                Some(Duration::from_secs(1_200))
            );
            assert_eq!(
                config.warnings,
                [
                    "inbox.silence_limit_minutes must be greater than inbox.silent_minutes; \
                  using twice the silent time (20 min) as the Silence limit"
                ],
                "{limit}"
            );
        }
        // The default limit is compared with a raised silent time too.
        let config = parse("[inbox]\nsilent_minutes = 120\n").unwrap();
        assert_eq!(
            config.effective_silence_limit(),
            Some(Duration::from_secs(14_400))
        );
        assert_eq!(config.warnings.len(), 1);
        let config = parse("[inbox]\nsilent_minutes = 11\nsilence_limit_minutes = 12\n").unwrap();
        assert!(config.warnings.is_empty());
    }

    #[test]
    fn logs_dir_is_read_with_a_leading_tilde_expanded_and_defaults_under_home() {
        for (dir, expanded) in [
            ("~/elsewhere/logs", "/home/me/elsewhere/logs"),
            ("~", "/home/me"),
            ("/var/log/thirdshift", "/var/log/thirdshift"),
        ] {
            let config = parse(&format!("[logs]\ndir = {dir:?}\n")).unwrap();
            assert_eq!(config.logs_dir, PathBuf::from(expanded), "{dir}");
        }
        for text in ["", "[logs]\n"] {
            assert_eq!(
                parse(text).unwrap().logs_dir,
                PathBuf::from("/home/me/.thirdshift/logs"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn errors_name_the_file_and_the_offending_key() {
        for (text, named) in [
            ("[merge\n", "can't parse the User config"),
            ("[merge]\nalway = true\n", "unknown key merge.alway"),
            ("[log]\n", "unknown section [log]"),
            (
                "[logs]\ndirectory = \"/tmp\"\n",
                "unknown key logs.directory",
            ),
            ("logs = \"/tmp\"\n", "logs must be the section [logs]"),
            ("[logs]\ndir = 3\n", "logs.dir must be a string"),
            (
                "[logs]\ndir = \"logs\"\n",
                "logs.dir must be an absolute path",
            ),
            (
                "[logs]\ndir = \"./logs\"\n",
                "logs.dir must be an absolute path",
            ),
            (
                "[logs]\ndir = \"~other/logs\"\n",
                "logs.dir must be an absolute path",
            ),
            ("[logs]\ndir = \"\"\n", "logs.dir must be an absolute path"),
            ("merge = true\n", "merge must be the section [merge]"),
            ("colour = true\n", "unknown key colour "),
            (
                "[merge]\nalways = 1\n",
                "merge.always must be true or false",
            ),
            ("[base]\nfx = true\n", "unknown key base.fx"),
            ("base = true\n", "base must be the section [base]"),
            ("[base]\nfix = \"yes\"\n", "base.fix must be true or false"),
            ("[launch]\npul = true\n", "unknown key launch.pul"),
            ("launch = true\n", "launch must be the section [launch]"),
            (
                "[launch]\npull = \"yes\"\n",
                "launch.pull must be true or false",
            ),
            ("[email]\nadress = \"a@b.c\"\n", "unknown key email.adress"),
            ("email = \"a@b.c\"\n", "email must be the section [email]"),
            (
                "[email]\nalways = \"yes\"\n",
                "email.always must be true or false",
            ),
            (
                "[email]\nunless_merged = 1\n",
                "email.unless_merged must be true or false",
            ),
            (
                "[email]\nto = 1\n",
                "email.to must be a quoted email address",
            ),
            ("[spec]\nparalel = 2\n", "unknown key spec.paralel"),
            ("spec = 2\n", "spec must be the section [spec]"),
            (
                "[spec]\nparallel = 0\n",
                "spec.parallel must be a whole number from 1 up",
            ),
            (
                "[spec]\nparallel = -1\n",
                "spec.parallel must be a whole number from 1 up",
            ),
            (
                "[spec]\nparallel = 2.5\n",
                "spec.parallel must be a whole number from 1 up",
            ),
            (
                "[spec]\nparallel = \"2\"\n",
                "spec.parallel must be a whole number from 1 up",
            ),
            (
                "[pass]\ncomand_limit = 2\n",
                "unknown key pass.comand_limit",
            ),
            ("pass = 2\n", "pass must be the section [pass]"),
            (
                "[pass]\ncommand_limit = 0\n",
                "pass.command_limit must be a whole number from 1 up",
            ),
            (
                "[pass]\ncommand_limit = -1\n",
                "pass.command_limit must be a whole number from 1 up",
            ),
            (
                "[pass]\ncommand_limit = 2.5\n",
                "pass.command_limit must be a whole number from 1 up",
            ),
            (
                "[pass]\ncommand_limit = \"2\"\n",
                "pass.command_limit must be a whole number from 1 up",
            ),
            ("[pickup]\nlimt = 2\n", "unknown key pickup.limt"),
            ("pickup = 2\n", "pickup must be the section [pickup]"),
            (
                "[pickup]\nfailure_limit = 0\n",
                "pickup.failure_limit must be a whole number from 1 up",
            ),
            (
                "[pickup]\nfailure_limit = -1\n",
                "pickup.failure_limit must be a whole number from 1 up",
            ),
            (
                "[pickup]\nfailure_limit = 2.5\n",
                "pickup.failure_limit must be a whole number from 1 up",
            ),
            (
                "[pickup]\nfailure_limit = \"2\"\n",
                "pickup.failure_limit must be a whole number from 1 up",
            ),
        ] {
            let error = format!("{:#}", parse(text).unwrap_err());
            let prepared_error = UserConfigDocument::existing(
                text,
                Path::new("/home/me/.thirdshift/config.toml"),
                Path::new("/home/me"),
            )
            .err()
            .unwrap();
            assert_eq!(format!("{prepared_error:#}"), error);
            assert!(error.contains(named), "{text:?}: {error}");
            assert!(
                error.contains("/home/me/.thirdshift/config.toml"),
                "{text:?}: {error}"
            );
        }
    }

    #[test]
    fn preparing_invalid_section_shapes_returns_the_runs_path_aware_error() {
        let path = Path::new("/home/me/.thirdshift/config.toml");
        let home = Path::new("/home/me");
        for text in [
            "merge = true\n",
            "harness = false\n",
            "[harness]\nclaude = true\n",
        ] {
            let error = UserConfigDocument::existing(text, path, home)
                .err()
                .unwrap();
            assert_eq!(
                format!("{error:#}"),
                format!("{:#}", parse(text).unwrap_err())
            );
        }
    }

    #[test]
    fn an_empty_document_has_completed_defaults_and_accepts_semantic_changes_directly() {
        let path = Path::new("/users/jane/.thirdshift/config.toml");
        let home = Path::new("/users/jane");
        let document = UserConfigDocument::existing("", path, home).unwrap();
        let current = document.settings();
        assert_eq!(current.harness.default, Some(Harness::Claude));
        assert_eq!(
            current.email.from.as_deref(),
            Some(crate::email::DEFAULT_FROM)
        );
        assert_eq!(current.email.to, None);
        assert_eq!(current.harness.claude, ModelAndEffort::default());
        assert_eq!(current.logs_dir, home.join(".thirdshift/logs"));

        let text = document.render(Some(UserConfigChanges {
            console: None,
            merge_always: true,
            base_fix: true,
            launch_pull: true,
            triage_allow_ready_for_agent: false,
            security_fix: false,
            security_close: false,
            security_review: false,
            notifications: Some(NotificationAddresses {
                to: "me@example.com".to_string(),
                from: "ts@example.com".to_string(),
            }),
            harness: Some((
                Harness::Codex,
                ModelAndEffort {
                    model: Some("gpt-6.1-sol".to_string()),
                    effort: Some("max".to_string()),
                },
            )),
        }));
        let config = UserConfig::parse(&text, path, home).unwrap();
        assert!(config.merge_always && config.base_fix && config.launch_pull);
        assert!(config.email.always);
        assert_eq!(config.email.to.as_deref(), Some("me@example.com"));
        assert_eq!(config.email.from.as_deref(), Some("ts@example.com"));
        assert_eq!(config.harness.default, Some(Harness::Codex));
        assert_eq!(config.harness.codex.model.as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(config.harness.codex.effort.as_deref(), Some("max"));
        assert_eq!(config.logs_dir, home.join(".thirdshift/logs"));
        assert_eq!(config.spec_parallel.get(), 3);
        assert_eq!(config.pickup_failure_limit.get(), 3);
    }

    /// `text` completed, after checking a Run reads it with the settings it
    /// had, plus the defaults for the keys it lacked, which change nothing a
    /// Run does.
    fn completed(text: &str) -> String {
        let completed = document(text).render(None);
        let before = parse(text).unwrap();
        let mut after = parse(&completed).unwrap_or_else(|error| panic!("{error:#}\n{completed}"));
        if before.email.from.is_none() {
            assert_eq!(
                after.email.from.as_deref(),
                Some(crate::email::DEFAULT_FROM)
            );
            after.email.from = None;
        }
        if before.harness.default.is_none() {
            assert_eq!(after.harness.default, Some(Harness::Claude));
            after.harness.default = None;
        }
        if before.security_fix.is_none() {
            assert_eq!(after.security_fix, Some(false));
            after.security_fix = None;
        }
        if before.security_close.is_none() {
            assert_eq!(after.security_close, Some(true));
            after.security_close = None;
        }
        assert_eq!(after, before, "{completed}");
        let again = document(&completed).render(None);
        assert_eq!(again, completed, "completing twice changed it");
        completed
    }

    #[test]
    fn completing_an_empty_user_config_writes_the_defaults() {
        assert_eq!(completed(""), DEFAULTS);
    }

    #[test]
    fn completing_the_defaults_changes_nothing() {
        assert_eq!(completed(DEFAULTS), DEFAULTS);
    }

    #[test]
    fn completing_keeps_every_line_already_there_in_order() {
        for text in [
            "# top\n[merge]\nalways = true # mine\n",
            "[merge]\nalways = true",
            "[email]\n# to = \"me@example.com\"\nalways = true\n",
            "[email]\n# a note on from\nfrom = \"ts@acme.dev\"\n",
            "[logs]\ndir = \"/var/log/ts\"\n\n[merge]\nalways = true\n",
            "merge.always = true\nlaunch = { pull = true }\n",
            "[email]\nto = \"me@example.com\"\n",
        ] {
            let completed = completed(text);
            let mut lines = completed.lines();
            for line in text.lines() {
                assert!(
                    lines.any(|kept| kept == line),
                    "{line:?} of {text:?} is lost or moved:\n{completed}"
                );
            }
        }
    }

    #[test]
    fn completing_adds_each_harness_key_a_user_config_lacks() {
        for text in [
            "[harness]\ndefault = \"claude\"\n",
            "[harness.claude]\nmodel = \"opus\" # mine\n",
            "[harness.codex]\neffort = \"max\"\n\n[merge]\nalways = true\n",
            "[harness]\n\n[harness.claude]\neffort = \"high\"\n",
            "harness.default = \"claude\"\nharness.claude.model = \"opus\"\n",
            "harness = { claude = { model = \"opus\" } }\n",
            "[harness]\nclaude = { effort = \"low\" }\n",
        ] {
            let completed = completed(text);
            let config: toml::Table = completed.parse().unwrap();
            let harness = config["harness"].as_table().unwrap();
            assert!(harness.contains_key("default"), "{text:?}:\n{completed}");
            for name in Harness::ALL.map(Harness::name) {
                let settings = harness[name].as_table().unwrap();
                for key in ["model", "effort"] {
                    assert!(settings.contains_key(key), "{text:?}:\n{completed}");
                }
            }
            // An inline table gains its missing keys on its own line.
            let mut lines = completed.lines();
            for line in text.lines().filter(|line| !line.contains('{')) {
                assert!(
                    lines.any(|kept| kept == line),
                    "{line:?} of {text:?} is lost or moved:\n{completed}"
                );
            }
        }
    }

    #[test]
    fn completing_adds_email_to_commented_out_once() {
        for text in [
            "",
            "[email]\nalways = true\n",
            "[email]\n# a note on from\nfrom = \"ts@acme.dev\"\n",
            "[email]\n# to = \"me@example.com\"\n",
            "[ email ]  # mine\n# to = \"me@example.com\"\n",
        ] {
            let completed = completed(text);
            let examples = completed
                .lines()
                .filter(|line| line.starts_with("# to = "))
                .count();
            assert_eq!(examples, 1, "{text:?}:\n{completed}");
        }
        let completed = completed("[email]\nto = \"me@example.com\"\n");
        assert!(!completed.contains("# to ="), "{completed}");
    }
    fn document(text: &str) -> UserConfigDocument {
        UserConfigDocument::existing(
            text,
            Path::new("/home/me/.thirdshift/config.toml"),
            Path::new("/home/me"),
        )
        .unwrap()
    }

    // Semantic edits through the prepared document.

    fn notifications_to(to: &str) -> UserConfigChanges {
        UserConfigChanges {
            console: None,
            harness: None,
            merge_always: false,
            base_fix: false,
            launch_pull: false,
            triage_allow_ready_for_agent: false,
            security_fix: false,
            security_close: true,
            security_review: false,
            notifications: Some(NotificationAddresses {
                to: to.to_string(),
                from: crate::email::DEFAULT_FROM.to_string(),
            }),
        }
    }

    #[test]
    fn an_answered_address_takes_the_place_of_the_commented_out_line() {
        let answered = document(DEFAULTS).render(Some(notifications_to("me@example.com")));
        let expected = DEFAULTS.replace(NO_EMAIL_TO, "to = \"me@example.com\"           # where email goes when the command names no address; no default").replace(
            "always = false                  #",
            "always = true                   #",
        );
        assert_eq!(answered, expected);
    }

    #[test]
    fn an_answered_address_keeps_the_lines_around_the_commented_out_one() {
        let text =
            "[email]\nalways = false\n\n# mine\n# to = \"x@y.z\"\n# more\nfrom = \"a@b.c\"\n";
        let answered = document(text).render(Some(notifications_to("me@example.com")));
        let retained = without_launch_directories_default(&answered);
        let lines: Vec<&str> = retained.lines().collect();
        assert_eq!(
            lines[..4],
            ["[email]", "always = true", "", "# mine"],
            "{answered}"
        );
        assert!(
            lines[4].starts_with("to = \"me@example.com\""),
            "{answered}"
        );
        assert_eq!(
            lines[5..7],
            ["# more", "from = \"onboarding@resend.dev\""],
            "{answered}"
        );
    }
    #[test]
    fn completed_settings_expand_log_paths_and_leave_blank_model_and_effort_unset() {
        let home = Path::new("/users/jane");
        let path = home.join(".thirdshift/config.toml");
        for (dir, expected) in [
            ("~/elsewhere/logs", "/users/jane/elsewhere/logs"),
            ("~", "/users/jane"),
            ("/var/log/thirdshift", "/var/log/thirdshift"),
        ] {
            let text = format!("[logs]\ndir = {dir:?}\n[harness.codex]\nmodel = ''\neffort = ''\n");
            let document = UserConfigDocument::existing(&text, &path, home).unwrap();
            let settings = document.settings();
            assert_eq!(settings.logs_dir, Path::new(expected));
            assert_eq!(settings.harness.default, Some(Harness::Claude));
            assert_eq!(
                settings.email.from.as_deref(),
                Some(crate::email::DEFAULT_FROM)
            );
            for harness in Harness::ALL {
                assert_eq!(settings.harness.of(harness), &ModelAndEffort::default());
            }
        }
    }

    #[test]
    fn equal_answers_keep_literal_spelling_and_decoration() {
        let text = DEFAULTS
            .replace("default = \"claude\"", "default = \"\\u0063laude\"")
            .replace("model = \"\"", "model = ''")
            .replace("effort = \"\"", "effort = ''")
            .replace("parallel = 3", "parallel = 1_000")
            .replace(
                "from = \"onboarding@resend.dev\"",
                "from = 'onboarding@resend.dev'",
            )
            .replace(
                "always = false                  #",
                "always = true                   #",
            )
            .replace(NO_EMAIL_TO, "to = 'me@example.com'  # my inbox");
        let mut changes = notifications_to("me@example.com");
        changes.harness = Some((Harness::Claude, ModelAndEffort::default()));

        assert_eq!(document(&text).render(Some(changes)), text);
    }

    #[test]
    fn changed_values_keep_surrounding_comments_and_adjust_comment_columns() {
        let text = "# top\n[merge]\n# before\nalways = false   # merge\n# after\n\n\
                    [harness.codex]\nmodel = 'old'       # model\neffort = 'high'      # effort\n";
        let changes = UserConfigChanges {
            console: None,
            merge_always: true,
            base_fix: false,
            launch_pull: false,
            triage_allow_ready_for_agent: false,
            security_fix: false,
            security_close: false,
            security_review: false,
            notifications: None,
            harness: Some((
                Harness::Codex,
                ModelAndEffort {
                    model: Some("much-longer-model".to_string()),
                    effort: None,
                },
            )),
        };
        let rendered = document(text).render(Some(changes));
        assert!(
            without_launch_directories_default(&rendered)
                .starts_with("# top\n[merge]\n# before\nalways = true    # merge\n"),
            "{rendered}"
        );
        assert!(
            rendered.contains("\n# after\n\n[harness.codex]\n"),
            "{rendered}"
        );
        assert!(
            rendered.contains("model = \"much-longer-model\" # model\n"),
            "{rendered}"
        );
        assert!(
            rendered.contains("effort = \"\"          # effort\n"),
            "{rendered}"
        );
    }
    #[test]
    fn direct_edits_of_partial_dotted_inline_and_implicit_sections_preserve_other_harnesses() {
        for text in [
            "# dotted\nmerge.always = false\nbase.fix = false\nlaunch.pull = false\n\
             email.always = false\nemail.to = 'saved@example.com'\n\
             harness.default = 'claude'\nharness.codex.model = 'old'\n\
             harness.codex.effort = 'high'\nharness.claude.model = 'opus'\n",
            "# inline\nmerge = { always = false }\nbase = { fix = false }\n\
             launch = { pull = false }\nemail = { always = false, to = 'saved@example.com' }\n\
             harness = { default = 'claude', codex = { model = 'old', effort = 'high' }, claude = { model = 'opus' } }\n",
            "[harness]\ndefault = 'claude'\ncodex = { model = 'old', effort = 'high' }\n\
             claude = { model = 'opus' }\n",
            "[harness.codex]\nmodel = 'old' # mine\neffort = 'high'\n\
             [harness.claude]\nmodel = 'opus'\n",
        ] {
            let before = parse(text).unwrap();
            let changes = UserConfigChanges {
                console: None,
                merge_always: true,
                base_fix: true,
                launch_pull: true,
                triage_allow_ready_for_agent: false,
                security_fix: false,
                security_close: false,
                security_review: false,
                notifications: Some(NotificationAddresses {
                    to: "o\"brien@example.com".to_string(),
                    from: "ts@example.com".to_string(),
                }),
                harness: Some((Harness::Codex, ModelAndEffort::default())),
            };
            let rendered = document(text).render(Some(changes));
            let config = parse(&rendered).unwrap();
            assert!(
                config.merge_always && config.base_fix && config.launch_pull,
                "{rendered}"
            );
            assert!(config.email.always, "{rendered}");
            assert_eq!(config.email.to.as_deref(), Some("o\"brien@example.com"));
            assert_eq!(config.email.from.as_deref(), Some("ts@example.com"));
            assert_eq!(config.harness.default, Some(Harness::Codex));
            let table: toml::Table = rendered.parse().unwrap();
            assert_eq!(
                table["merge"]["label_from"].as_table(),
                Some(&toml::Table::new())
            );
            assert_eq!(table["harness"]["codex"]["model"].as_str(), Some(""));
            assert_eq!(table["harness"]["codex"]["effort"].as_str(), Some(""));
            for harness in Harness::ALL.into_iter().filter(|h| *h != Harness::Codex) {
                assert_eq!(
                    config.harness.of(harness),
                    before.harness.of(harness),
                    "{rendered}"
                );
            }
            assert_eq!(config.logs_dir, before.logs_dir);
            assert_eq!(config.quiet_skips, before.quiet_skips);
            assert_eq!(config.spec_parallel, before.spec_parallel);
            assert_eq!(config.pickup_failure_limit, before.pickup_failure_limit);
            if let Some(comment) = text.lines().next().filter(|line| line.starts_with('#')) {
                assert!(
                    without_launch_directories_default(&rendered).starts_with(comment),
                    "{rendered}"
                );
            }
            // The completed rendering still uses the user's representation.
            if text.contains("merge.always") {
                assert!(rendered.contains("merge.always = true\n"), "{rendered}");
                assert!(
                    rendered.contains("harness.codex.model = \"\"\n"),
                    "{rendered}"
                );
            } else if text.contains("harness = {") {
                assert!(
                    rendered.lines().any(|line| {
                        line.starts_with("merge = { always = true")
                            && line.ends_with("label_from = {}, self_merge_check = {} }")
                    }),
                    "{rendered}"
                );
                assert!(!rendered.contains("[harness]"), "{rendered}");
            } else if text.contains("codex = {") {
                assert!(
                    rendered.contains("codex = { model = \"\", effort = \"\" }\n"),
                    "{rendered}"
                );
            } else {
                assert!(
                    without_launch_directories_default(&rendered)
                        .starts_with("[harness.codex]\nmodel = \"\"    # mine\neffort = \"\"\n"),
                    "{rendered}"
                );
                assert!(
                    rendered.find("[harness.claude]").unwrap()
                        < rendered.find("[harness]\n").unwrap()
                );
            }
            assert_eq!(document(&rendered).render(None), rendered);
        }
    }
    #[test]
    fn disabling_notifications_keeps_saved_addresses_harnesses_and_unasked_settings() {
        let mut text = "[email]\nalways = true # enabled\nto = 'saved@example.com' # inbox\n\
                        from = 'saved@example.net' # sender\n\
                        [logs]\ndir = '~/custom'\n[activity]\nquiet_skips = true\n\
                        [spec]\nparallel = 1_000 # capacity\n[pickup]\nfailure_limit = 7\n\
                        [harness]\ndefault = 'muse' # chosen\n"
            .to_string();
        for harness in Harness::ALL {
            text.push_str(&format!(
                "[harness.{}]\nmodel = 'saved-model' # model\neffort = 'saved-effort' # effort\n",
                harness.name()
            ));
        }
        let before = parse(&text).unwrap();
        let changes = UserConfigChanges {
            console: None,
            merge_always: true,
            base_fix: false,
            launch_pull: true,
            triage_allow_ready_for_agent: false,
            security_fix: false,
            security_close: false,
            security_review: false,
            notifications: None,
            harness: None,
        };
        let rendered = document(&text).render(Some(changes));
        let config = parse(&rendered).unwrap();
        assert!(!config.email.always);
        assert_eq!(config.email.to, before.email.to);
        assert_eq!(config.email.from, before.email.from);
        assert_eq!(config.harness, before.harness);
        assert_eq!(config.logs_dir, before.logs_dir);
        assert_eq!(config.quiet_skips, before.quiet_skips);
        assert_eq!(config.spec_parallel, before.spec_parallel);
        assert_eq!(config.pickup_failure_limit, before.pickup_failure_limit);
        assert!(config.merge_always && config.launch_pull);
        assert!(!config.base_fix);
        assert!(without_launch_directories_default(&rendered).starts_with("[email]\nalways = false # enabled\nto = 'saved@example.com' # inbox\nfrom = 'saved@example.net' # sender\n"), "{rendered}");
        for line in text
            .lines()
            .filter(|line| *line != "always = true # enabled")
        {
            assert!(
                rendered.lines().any(|kept| kept == line),
                "lost {line:?}:\n{rendered}"
            );
        }
    }

    #[test]
    fn enabling_notifications_quotes_the_recipient_and_replaces_the_example_in_place() {
        let text = "[email]\nalways = false\n# mine\n# to = 'someday@example.com'\n# more\nfrom = 'onboarding@resend.dev'\n";
        let to = "o\"brien\\team@example.com";
        let rendered = document(text).render(Some(notifications_to(to)));
        let config = parse(&rendered).unwrap();
        assert!(config.email.always);
        assert_eq!(config.email.to.as_deref(), Some(to));
        let retained = without_launch_directories_default(&rendered);
        let lines: Vec<_> = retained.lines().collect();
        assert_eq!(lines[..3], ["[email]", "always = true", "# mine"]);
        assert!(lines[3].starts_with("to = "), "{rendered}");
        assert!(
            rendered.contains("\n# more\nfrom = 'onboarding@resend.dev'\n"),
            "{rendered}"
        );
        assert!(!rendered.contains("# to ="), "{rendered}");
        assert_eq!(document(&rendered).render(None), rendered);
    }
    #[test]
    fn enabling_notifications_replaces_examples_at_section_and_document_boundaries() {
        let email_start = DEFAULTS.find("[email]\n").unwrap();
        let email_end = DEFAULTS.find("[logs]\n").unwrap();
        let email_last = format!(
            "{}{}\n[email]\nalways = false\nfrom = 'onboarding@resend.dev'\n# mine\n# to = 'saved@example.com'\n# more\n",
            &DEFAULTS[..email_start],
            &DEFAULTS[email_end..]
        );
        for text in [
            "[email]\nalways = false\nfrom = 'onboarding@resend.dev'\n# mine\n# to = 'saved@example.com'\n# more\n",
            "[email]\nalways = false\nfrom = 'onboarding@resend.dev'\n# mine\n# to = 'saved@example.com'\n# more\n[merge]\nalways = false\n",
            "[email]\nalways = false\nfrom = 'onboarding@resend.dev'\n# mine\n# to = 'saved@example.com'\n# more\n[harness.codex]\nmodel = 'saved'\n",
            "[email]\n# mine\n# to = 'saved@example.com'\n# more\n",
            "[email]\n# mine\n# to = 'saved@example.com'\n# more\n[merge]\nalways = false\n",
            &email_last,
        ] {
            let completed = document(text).render(None);
            assert_eq!(completed.matches("# to =").count(), 1, "{completed}");
            let rendered = document(text).render(Some(notifications_to("me@example.com")));
            let lines: Vec<_> = rendered.lines().collect();
            let to = lines
                .iter()
                .position(|line| line.starts_with("to = "))
                .unwrap();
            assert_eq!(lines[to - 1], "# mine", "{rendered}");
            assert_eq!(lines[to + 1], "# more", "{rendered}");
            assert!(!rendered.contains("# to ="), "{rendered}");
            let settings = parse(&rendered).unwrap();
            assert!(settings.email.always);
            assert_eq!(settings.email.to.as_deref(), Some("me@example.com"));
            assert_eq!(document(&rendered).render(None), rendered);
        }
    }
    #[test]
    fn quoted_email_headers_keep_one_example_and_render_idempotently() {
        for header in [r#"["email"]"#, "['email']", r#"["em\u0061il"]"#] {
            let text = format!(
                "{header}\nalways = false\n# mine\n# to = 'saved@example.com'\n# more\nfrom = 'onboarding@resend.dev'\n"
            );
            let completed = document(&text).render(None);
            assert_eq!(completed.matches("# to =").count(), 1, "{completed}");
            assert!(
                without_launch_directories_default(&completed).starts_with(&text),
                "{completed}"
            );
            assert_eq!(document(&completed).render(None), completed);

            let rendered = document(&text).render(Some(notifications_to("me@example.com")));
            assert!(
                without_launch_directories_default(&rendered).starts_with(header),
                "{rendered}"
            );
            assert!(!rendered.contains("# to ="), "{rendered}");
            let lines: Vec<_> = rendered.lines().collect();
            let to = lines
                .iter()
                .position(|line| line.starts_with("to = "))
                .unwrap();
            assert_eq!(lines[to - 1], "# mine", "{rendered}");
            assert_eq!(lines[to + 1], "# more", "{rendered}");
            let settings = parse(&rendered).unwrap();
            assert!(settings.email.always);
            assert_eq!(settings.email.to.as_deref(), Some("me@example.com"));
            assert_eq!(document(&rendered).render(None), rendered);
        }
    }
}
