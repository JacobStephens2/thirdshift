//! The command line: which command, and for a Run, its Issue URL and flags,
//! or for a Pass, its flags and any arguments its own kind takes.
//! Also owns public retry guidance: explicit asks rendered as literal POSIX words.

use std::iter::Peekable;
use std::mem::discriminant;
use std::num::NonZeroUsize;

use anyhow::{Context, Result, bail, ensure};

use crate::asks::{Flags, SelfMergeCheckAsk};
use crate::base_fix::BaseFixAsk;
use crate::child_run::{self, Given};
use crate::harness::{self, Harness};
use crate::issue::{IssueInput, IssueUrl};
use crate::notification::NotificationAsk;
use crate::ready::PickupOrder;
use crate::run::Goal;

/// What `thirdshift process` was asked to do.
pub enum ProcessAction {
    List,
    Show(String),
    Check(ProcessRun),
    Run(ProcessRun),
}

pub struct ReviewArgs {
    pub target: crate::review::Target,
    pub flags: Flags,
    pub mode: crate::review::Mode,
}

pub struct FixArgs {
    pub target: crate::fix::Target,
    pub flags: Flags,
    /// Permit Self-merge only for a repair newly authored by this Fix Pass.
    pub merge_base_fix: bool,
    /// This Pass's override of the repository's threshold. Zero disables it.
    pub behind: Option<u64>,
}

/// A Custom process to check or run, with the Command's explicit choices.
pub struct ProcessRun {
    pub name: String,
    pub issue: Option<IssueInput>,
    pub pull_request: Option<crate::review::PullRequestUrl>,
    pub asked: harness::Asked,
    /// `email`, `email-unless-merged` or `no-email`, when the command gave one.
    pub email: Option<NotificationAsk>,
    /// `merge` or `no-merge`. Absent leaves the choice to the User config.
    pub goal: Option<Goal>,
    pub self_merge_check: Option<SelfMergeCheckAsk>,
    /// Whether this Process's Security review Step is requested.
    pub security_review: Option<crate::security::review::Ask>,
    /// Whether Security finding Steps are allowed to fix findings.
    pub security_fix: Option<crate::security::FixAsk>,
    pub security_close: Option<crate::security::CloseAsk>,
    /// Stop architecture-review after publishing a plan, without dispatch.
    pub plan_only: bool,
}

/// What thirdshift was asked to do.
pub enum Command {
    FleetControl(crate::console::fleet_control::Cli),
    Fix(FixArgs),
    Help,
    Version,
    Update {
        check: bool,
        json: bool,
    },
    Setup,
    Config {
        key: Option<String>,
        value: Option<String>,
        json: bool,
    },
    Score,
    Scores {
        pull_request: Option<String>,
        mine: bool,
        json: bool,
    },
    BugOrigins(crate::scoring::origins::Options),
    Evals(crate::evals::Action),
    Experiment(Box<crate::evals::experiment::Options>),
    Experiments(Vec<String>),
    Recheck(Vec<String>),
    CronJobs {
        json: bool,
        fleet: bool,
    },
    LaunchDirectories {
        json: bool,
    },
    Resources {
        json: bool,
    },
    /// `steward --check`: print a steward tick's facts and exit.
    StewardCheck {
        json: bool,
    },
    /// `steward`: one steward tick, on the Harness, Model and Effort asked
    /// for, else the User config's routes.
    StewardTick {
        harness: harness::Asked,
    },
    PlanUsage(crate::plan_usage::Action),
    TrustedApps(crate::github::trusted_apps::Action),
    Console {
        no_sign_in: bool,
    },
    ConsoleInstall {
        output: Option<String>,
    },
    ConsolePassword(Option<String>),
    ConsoleSignOut {
        email: Option<String>,
        json: bool,
    },
    ConsoleLog {
        json: bool,
    },
    ConsoleToken(crate::console::tokens::Action),
    ConsoleFleet(crate::console::fleet::Action),
    ConsoleReport(crate::console::report::Action),
    ConsoleScopes(crate::console::Scopes),
    ConsoleWhoami {
        json: bool,
    },
    ConsoleOpenApi,
    ConsoleTheme {
        name: Option<String>,
        json: bool,
    },
    ConsoleThemeImport(String),
    ConsoleOtherAccounts {
        value: Option<String>,
        json: bool,
    },
    ConsoleThemeExport(String),
    ConsoleSections {
        hide: Vec<String>,
        show: Vec<String>,
        json: bool,
    },
    Status {
        json: bool,
        all: bool,
        machine: Option<String>,
        local: bool,
        groups: crate::logs::status::GroupFilter,
    },
    Show {
        command: String,
        json: bool,
    },
    RemoteDetails {
        machine: String,
        route: String,
    },
    Metrics(MetricsArgs),
    Spans {
        command: String,
        span: Option<String>,
        json: bool,
    },
    Stop {
        command: String,
        machine: Option<String>,
        requeue: bool,
        json: bool,
    },
    Dismiss {
        command: String,
        machine: Option<String>,
        undo: bool,
        json: bool,
    },
    Logs {
        command: String,
        session: Option<String>,
        follow: bool,
        json: bool,
        tail: bool,
    },
    LogsList {
        json: bool,
        owner: Option<String>,
    },
    LogsExport {
        command: String,
        directory: std::path::PathBuf,
    },
    LogFile {
        id: String,
        follow: bool,
        json: bool,
    },
    Release(ReleaseArgs),
    Skill {
        name: String,
        issue: Option<IssueInput>,
    },
    Process(ProcessAction),
    Review(ReviewArgs),
    /// Internal versioned session protocol for Evals.
    Trial(std::path::PathBuf),
    /// Internal scope wrapper for Evals: raise this scope's own `oom_score_adj`,
    /// then become `program`, keeping the raised score, the scope and every
    /// stdio descriptor.
    OomExec {
        program: String,
        args: Vec<String>,
    },
    /// `email-test`, with the address it was given, if any.
    EmailTest(Option<String>),
    Architect(ArchitectArgs),
    Pickup(PassArgs),
    Secure(PassArgs),
    Triage(TriageArgs),
    Run(Box<RunArgs>),
}

#[derive(Default)]
pub struct MetricsArgs {
    pub command: Option<String>,
    pub json: bool,
    pub window: Option<MetricsWindow>,
    pub grain: Option<MetricsGrain>,
    pub from: Option<chrono::NaiveDate>,
    pub through: Option<chrono::NaiveDate>,
    pub repositories: Vec<String>,
    pub kinds: Vec<String>,
    pub harnesses: Vec<String>,
    pub models: Vec<String>,
    pub versions: Vec<String>,
    pub accounts: Vec<String>,
    /// `--fleet`: merge every Fleet machine's trends with this machine's.
    pub fleet: bool,
    /// `--machine <name>`: one Fleet machine's trends, or this machine's.
    pub machine: Option<String>,
    /// `--push [<destination>]`: send this machine's trends to its report
    /// destinations, or the one named.
    pub push: bool,
    /// The one report destination `--push` names, if it names one.
    pub push_to: Option<String>,
}

/// A `metrics --window` preset: its length, ending today, and its grain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetricsWindow {
    Days7,
    Days30,
    Weeks12,
    All,
}

impl MetricsWindow {
    pub const NAMES: [(&'static str, Self); 4] = [
        ("7d", Self::Days7),
        ("30d", Self::Days30),
        ("12w", Self::Weeks12),
        ("all", Self::All),
    ];

    pub fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(_, window)| *window == self)
            .map(|(name, _)| *name)
            .expect("every window is named")
    }
}

/// The span of one `metrics` bucket: a UTC day, or a week from Monday.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MetricsGrain {
    Day,
    #[default]
    Week,
}

impl MetricsGrain {
    pub fn name(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
        }
    }
}

/// The flag that stops an Architect run once its plan is published and
/// marked ready.
const PLAN_ONLY: &str = "--plan-only";

/// An Architect run's arguments.
#[derive(Debug, PartialEq, Eq)]
pub struct ArchitectArgs {
    /// Authors passed over when checking which issues go first.
    pub skip_authors: crate::skip_authors::SkipAuthors,
    /// The free text that points the Architecture review at an area, if
    /// given.
    pub focus: Option<String>,
    /// The Base branch `base <branch>` named, if given; without it, the
    /// branch checked out in the Launch directory is the Base branch.
    pub base: Option<String>,
    /// The flags it shares with a Run: the email flags for its own
    /// Run notification, the rest for the Spec run or Run the plan is
    /// dispatched as, which are never given with [`PLAN_ONLY`].
    pub flags: Flags,
    /// Whether [`PLAN_ONLY`] was given: the plan is dispatched as nothing.
    pub plan_only: bool,
}

/// A Pickup run or Security run's shared Pass arguments.
#[derive(Debug, PartialEq, Eq)]
pub struct PassArgs {
    /// Authors excluded by this Pass only.
    pub skip_authors: crate::skip_authors::SkipAuthors,
    /// The Base branch `base <branch>` named, if given; without it, the
    /// branch checked out in the Launch directory is the Base branch.
    pub base: Option<String>,
    /// The flags it shares with a Run: the email flags for its own
    /// Run notification, the rest for a run the Pass dispatches. The
    /// Security run also uses `security-fix` for its own choice of work.
    pub flags: Flags,
    /// What `lowest-first` or `highest-first` asked for, on a Pickup run:
    /// which end of the issue numbers it takes its Ready issue from. None
    /// leaves it to the User config. A Security run takes neither.
    pub order: Option<PickupOrder>,
}

/// The word that lets a Run start a Base fix, which the command a Base fix
/// is offered with ends in.
const BASE_FIX: &str = "base-fix";

/// A Run's arguments.
pub struct RunArgs {
    pub issue: IssueInput,
    /// Its flags, as given: for each one the command left out, the User
    /// config decides.
    pub flags: Flags,
    /// What the Run was given, if another thirdshift started it as a child
    /// Run, as the child Run module read it back from its hidden arguments.
    pub given: Option<Given>,
}

/// Retry the original Issue URL with Base fixing allowed, preserving only
/// explicit public choices so omitted choices still consult the User config.
pub fn retry_with_base_fix(issue: &IssueUrl, flags: &Flags) -> String {
    let flags = Flags {
        base_fix: Some(BaseFixAsk::Allow),
        ..flags.clone()
    };
    let mut words = vec!["thirdshift".to_string(), issue.url.clone()];
    public_flag_words(&flags, &mut words);
    shell_command(words)
}

/// Re-run the original issue with its effective public choices. A Spec run
/// with named routes repeats only explicit route flags so its Tickets can
/// resolve their own routes.
pub fn continuation(issue: &IssueUrl, asks: &crate::asks::Asks, is_spec: bool) -> String {
    let (harness, model, effort) = match asks.harness.chosen_by {
        // Re-resolve the routing policy from the issue and config on retry.
        harness::ChosenBy::Routes | harness::ChosenBy::SecurityFix => (false, false, false),
        harness::ChosenBy::SecurityFixOverride {
            harness,
            model,
            effort,
        } => (harness, model, effort),
        harness::ChosenBy::Command
        | harness::ChosenBy::IssueLabel
        | harness::ChosenBy::Ticket
        | harness::ChosenBy::UserConfig
        | harness::ChosenBy::SecurityConfig
        | harness::ChosenBy::Default
        | harness::ChosenBy::Step => (true, true, true),
    };
    let flags = Flags {
        goal: asks.merge_label_from.is_empty().then_some(asks.goal),
        self_merge_check: asks.self_merge_check_override,
        trust_authors: asks.trust_authors.clone(),
        parallel: is_spec.then_some(asks.tickets_at_once),
        base_fix: Some(asks.base_fix.clone()),
        harness: if is_spec && asks.has_issue_routes {
            asks.harness_flags.clone()
        } else {
            harness::Asked {
                harness: harness.then_some(asks.harness.harness),
                model_and_effort: crate::harness::ModelAndEffort {
                    model: asks.harness.model.as_ref().filter(|_| model).cloned(),
                    effort: asks.harness.effort.as_ref().filter(|_| effort).cloned(),
                },
            }
        },
        security_fix: Some(if asks.security_fix {
            crate::security::FixAsk::Allow
        } else {
            crate::security::FixAsk::Forbid
        }),
        security_review: Some(if asks.security_review {
            crate::security::review::Ask::Allow
        } else {
            crate::security::review::Ask::Forbid
        }),
        ..Flags::default()
    };
    let mut words = vec!["thirdshift".into(), issue.url.clone()];
    public_flag_words(&flags, &mut words);
    shell_command(words)
}

/// Retry a Security run with fixing allowed, retaining the original optional
/// Base branch rather than the one launch preparation resolved.
pub fn retry_with_security_fix(
    base: Option<&str>,
    flags: &Flags,
    skip_authors: &crate::skip_authors::SkipAuthors,
) -> String {
    let flags = Flags {
        security_fix: Some(crate::security::FixAsk::Allow),
        ..flags.clone()
    };
    let mut words = vec!["thirdshift".to_string(), "secure".to_string()];
    if let Some(base) = base {
        words.extend(["base".into(), base.into()]);
    }
    skip_author_words(&skip_authors.0, &mut words);
    public_flag_words(&flags, &mut words);
    shell_command(words)
}

/// Serialize public asks, never computed retry text or hidden child Run facts.
pub(crate) fn public_flag_words(flags: &Flags, words: &mut Vec<String>) {
    trust_author_words(&flags.trust_authors, words);
    match flags.goal {
        Some(Goal::Merged) => words.push("merge".into()),
        Some(Goal::ReadyForReview) => words.push("--no-merge".into()),
        None => {}
    }
    if let Some(check) = flags.self_merge_check {
        words.push(
            match check {
                SelfMergeCheckAsk::Require => "--self-merge-check",
                SelfMergeCheckAsk::Skip => "--no-self-merge-check",
            }
            .into(),
        );
    }
    match &flags.email {
        Some(NotificationAsk::Send(to)) => {
            words.push("--email".into());
            if let Some(to) = to {
                words.push(to.clone());
            }
        }
        Some(NotificationAsk::SendUnlessMerged(to)) => {
            words.push("--email-unless-merged".into());
            if let Some(to) = to {
                words.push(to.clone());
            }
        }
        Some(NotificationAsk::Skip) => words.push("--no-email".into()),
        None => {}
    }
    if let Some(parallel) = flags.parallel {
        words.extend(["parallel".into(), parallel.to_string()]);
    }
    match flags.security_fix {
        Some(crate::security::FixAsk::Allow) => words.push("security-fix".into()),
        Some(crate::security::FixAsk::Forbid) => words.push("no-security-fix".into()),
        None => {}
    }
    match flags.security_close {
        Some(crate::security::CloseAsk::Allow) => words.push("security-close".into()),
        Some(crate::security::CloseAsk::Forbid) => words.push("no-security-close".into()),
        None => {}
    }
    match flags.security_review {
        Some(crate::security::review::Ask::Allow) => words.push("security-review".into()),
        Some(crate::security::review::Ask::Forbid) => words.push("no-security-review".into()),
        None => {}
    }
    let asked = &flags.harness;
    if let Some(harness) = asked.harness {
        words.extend(["harness".into(), harness.name().into()]);
    }
    if let Some(model) = &asked.model_and_effort.model {
        words.extend(["model".into(), model.clone()]);
    }
    if let Some(effort) = &asked.model_and_effort.effort {
        words.extend(["effort".into(), effort.clone()]);
    }
    match &flags.base_fix {
        Some(BaseFixAsk::Allow) => words.push(BASE_FIX.into()),
        Some(BaseFixAsk::Forbid) => words.push("no-base-fix".into()),
        Some(BaseFixAsk::Undecided { .. }) | None => {}
    }
}

pub(crate) fn skip_author_words(authors: &[String], words: &mut Vec<String>) {
    for login in authors {
        words.extend(["--skip-author".into(), login.clone()]);
    }
}

pub(crate) fn trust_author_words(authors: &[String], words: &mut Vec<String>) {
    for login in authors {
        words.extend(["--trust-author".into(), login.clone()]);
    }
}

/// Render literal POSIX shell words; readable safe words need no quoting.
pub(crate) fn shell_command(words: Vec<String>) -> String {
    words
        .into_iter()
        .map(|word| {
            if !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_/.:@=".contains(c))
            {
                word
            } else {
                format!("'{}'", word.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse the arguments after the program name. `help`, `version`, `update`,
/// `setup`, `email-test`, `architect`, `pickup` and `secure` are commands only as the
/// first argument. Otherwise it is a Run: one Issue URL or bare issue number,
/// with each Run flag at most once, before or after it.
/// `email` and `email-unless-merged` may be followed by the address to send
/// the Run notification to, and `parallel` must be followed by a whole number
/// from 1 up. `merge` and `no-merge` contradict each other, as do any two of
/// `email`, `email-unless-merged` and `no-email`, and `base-fix` and
/// `no-base-fix`. Every other argument is offered to the
/// child Run module first, which takes the hidden arguments a child Run is
/// given.
pub fn parse(args: &[String]) -> Result<Command> {
    // Help and version have no option values; other parsers distinguish
    // command words from literal values as they consume their arguments.
    if matches!(
        args.first().map(String::as_str),
        Some("help" | "--help" | "-h" | "version" | "--version" | "-V")
    ) {
        ensure!(
            !args[1..]
                .iter()
                .any(|word| matches!(word.as_str(), "merge-base-fix" | "--merge-base-fix")),
            "merge-base-fix applies only to a Fix Pass"
        );
    }
    if args.first().is_some_and(|word| word == "start")
        || (matches!(args.first().map(String::as_str), Some("config" | "update"))
            && args.iter().any(|word| word == "--machine"))
    {
        return crate::console::fleet_control::Cli::parse(args).map(Command::FleetControl);
    }
    if matches!(args.first().map(String::as_str), Some("show" | "logs"))
        && args.iter().any(|arg| arg == "--machine")
    {
        return parse_remote_details(args);
    }
    match args.first().map(String::as_str) {
        Some("--trial") => {
            let [_, request] = args else {
                bail!("usage: thirdshift --trial <request.json>");
            };
            return Ok(Command::Trial(request.into()));
        }
        Some("--oom-exec") => {
            let [_, program, rest @ ..] = args else {
                bail!("usage: thirdshift --oom-exec <program> [args...]");
            };
            return Ok(Command::OomExec {
                program: program.clone(),
                args: rest.to_vec(),
            });
        }
        Some("help" | "--help" | "-h") => return Ok(Command::Help),
        Some("version" | "--version" | "-V") => return Ok(Command::Version),
        Some("update") => {
            let mut check = false;
            let mut json = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--check" if !check => check = true,
                    "--json" if !json => json = true,
                    _ => bail!("usage: thirdshift update [--check] [--json]"),
                }
            }
            return Ok(Command::Update { check, json });
        }
        Some("config") => {
            let mut words = Vec::new();
            let mut json = false;
            for word in &args[1..] {
                if word == "--json" {
                    anyhow::ensure!(!json, "repeated argument: --json");
                    json = true;
                } else {
                    words.push(word.clone());
                }
            }
            anyhow::ensure!(
                words.len() <= 2,
                "usage: thirdshift config [<key> [<value>]] [--json]"
            );
            return Ok(Command::Config {
                key: words.first().cloned(),
                value: words.get(1).cloned(),
                json,
            });
        }
        Some("review") => return parse_review(&args[1..]).map(Command::Review),
        Some("fix") => return parse_fix(&args[1..]).map(Command::Fix),
        Some("evals") => return crate::evals::parse(&args[1..]).map(Command::Evals),
        Some("bug-origins") => {
            return crate::scoring::origins::parse(&args[1..]).map(Command::BugOrigins);
        }
        Some("experiment") => {
            return crate::evals::experiment::parse(&args[1..])
                .map(|options| Command::Experiment(Box::new(options)));
        }
        Some("experiments") => return Ok(Command::Experiments(args[1..].to_vec())),
        Some("recheck") => return Ok(Command::Recheck(args[1..].to_vec())),
        Some("console") => {
            if args.get(1).is_some_and(|action| action == "fleet") {
                return crate::console::fleet::Action::parse(&args[2..]).map(Command::ConsoleFleet);
            }
            if args.get(1).is_some_and(|action| action == "report") {
                return crate::console::report::Action::parse(&args[2..])
                    .map(Command::ConsoleReport);
            }
            if args.get(1).is_some_and(|action| action == "scopes") {
                return crate::console::Scopes::parse(&args[2..]).map(Command::ConsoleScopes);
            }
            if args.get(1).is_some_and(|action| action == "token") {
                return crate::console::tokens::parse(&args[2..]).map(Command::ConsoleToken);
            }
            if args.get(1).is_some_and(|action| action == "other-accounts") {
                let json = args.last().is_some_and(|arg| arg == "--json");
                let end = args.len() - usize::from(json);
                let value = match &args[2..end] {
                    [] => None,
                    [value] if !value.starts_with('-') => Some(value.clone()),
                    _ => bail!(
                        "usage: thirdshift console other-accounts [none|readable|name,name] [--json]"
                    ),
                };
                return Ok(Command::ConsoleOtherAccounts { value, json });
            }
            if args.get(1).is_some_and(|action| action == "theme") {
                let json = args.last().is_some_and(|arg| arg == "--json");
                let end = args.len() - usize::from(json);
                if let [action, value] = &args[2..end] {
                    match action.as_str() {
                        "import" => return Ok(Command::ConsoleThemeImport(value.clone())),
                        "export" => return Ok(Command::ConsoleThemeExport(value.clone())),
                        _ => {}
                    }
                }
                let [name] = &args[2..end] else {
                    bail!(
                        "usage: thirdshift console theme <name|list> [--json] | import <file> | export <name>"
                    );
                };
                return Ok(Command::ConsoleTheme {
                    name: (name != "list").then(|| name.clone()),
                    json,
                });
            }
            if args.get(1).is_some_and(|action| action == "sections") {
                let (mut hide, mut show, mut json) = (Vec::new(), Vec::new(), false);
                let mut arguments = args[2..].iter();
                while let Some(flag) = arguments.next() {
                    match flag.as_str() {
                        "--json" if !json => json = true,
                        "--hide" | "--show" => {
                            let section = arguments
                                .next()
                                .filter(|s| !s.starts_with('-'))
                                .context("--hide and --show need a section name")?;
                            let target = if flag == "--hide" {
                                &mut hide
                            } else {
                                &mut show
                            };
                            target.extend(section.split(',').map(str::to_owned));
                        }
                        _ => bail!(
                            "usage: thirdshift console sections [--hide <section>] [--show <section>] [--json]"
                        ),
                    }
                }
                return Ok(Command::ConsoleSections { hide, show, json });
            }
            if args.get(1).is_some_and(|action| action == "sign-out") {
                let mut email = None;
                let mut json = false;
                let mut arguments = args[2..].iter();
                while let Some(flag) = arguments.next() {
                    match flag.as_str() {
                        "--email" if email.is_none() => {
                            email = Some(
                                arguments
                                    .next()
                                    .filter(|email| !email.starts_with('-'))
                                    .ok_or_else(|| anyhow::anyhow!("--email needs an address"))?
                                    .clone(),
                            );
                        }
                        "--json" if !json => json = true,
                        _ => {
                            bail!("usage: thirdshift console sign-out [--email <address>] [--json]")
                        }
                    }
                }
                return Ok(Command::ConsoleSignOut { email, json });
            }
            return match &args[1..] {
                [action] if action == "whoami" => Ok(Command::ConsoleWhoami { json: false }),
                [action, flag] if action == "whoami" && flag == "--json" => {
                    Ok(Command::ConsoleWhoami { json: true })
                }
                [] => Ok(Command::Console { no_sign_in: false }),
                [flag] if flag == "--no-sign-in" => Ok(Command::Console { no_sign_in: true }),
                [action] if action == "install" => Ok(Command::ConsoleInstall { output: None }),
                [action, flag, file]
                    if action == "install" && flag == "--output" && !file.starts_with('-') =>
                {
                    Ok(Command::ConsoleInstall {
                        output: Some(file.clone()),
                    })
                }
                [action] if action == "password" => Ok(Command::ConsolePassword(None)),
                [action, flag, email]
                    if action == "password" && flag == "--email" && !email.starts_with('-') =>
                {
                    Ok(Command::ConsolePassword(Some(email.clone())))
                }
                [action] if action == "log" => Ok(Command::ConsoleLog { json: false }),
                [action] if action == "openapi" => Ok(Command::ConsoleOpenApi),
                [action, flag] if action == "log" && flag == "--json" => {
                    Ok(Command::ConsoleLog { json: true })
                }
                _ => bail!(
                    "usage: thirdshift console [--no-sign-in] | install [--output <file>] | password [--email <address>] | sign-out [--email <address>] [--json] | scopes [--email <address>] [--scopes <scopes>] [--json] | log [--json] | token <create|list|revoke> | whoami [--json] | openapi"
                ),
            };
        }
        Some("stop") => {
            let usage = "usage: thirdshift stop <command> [--machine <name>] [--requeue] [--json]";
            let Some((command, options)) = args[1..].split_first() else {
                bail!(usage)
            };
            if command.starts_with('-') {
                bail!(usage);
            }
            let (mut requeue, mut json) = (false, false);
            let mut machine = None;
            let mut options = options.iter();
            while let Some(option) = options.next() {
                match option.as_str() {
                    "--machine" if machine.is_none() => {
                        machine = Some(
                            options
                                .next()
                                .filter(|name| !name.starts_with('-'))
                                .ok_or_else(|| anyhow::anyhow!(usage))?
                                .clone(),
                        );
                    }
                    "--requeue" if !requeue => requeue = true,
                    "--json" if !json => json = true,
                    _ => bail!(usage),
                }
            }
            return Ok(Command::Stop {
                command: command.clone(),
                machine,
                requeue,
                json,
            });
        }
        Some("metrics") => {
            return metrics(&args[1..]).map(Command::Metrics);
        }
        Some("dismiss") => {
            let usage = "usage: thirdshift dismiss <command> [--machine <name>] [--undo] [--json]";
            let Some((command, options)) = args[1..].split_first() else {
                bail!(usage)
            };
            if command.starts_with('-') {
                bail!(usage);
            }
            let (mut undo, mut json) = (false, false);
            let mut machine = None;
            let mut options = options.iter();
            while let Some(option) = options.next() {
                match option.as_str() {
                    "--machine" if machine.is_none() => {
                        machine = Some(
                            options
                                .next()
                                .filter(|name| !name.starts_with('-'))
                                .ok_or_else(|| anyhow::anyhow!(usage))?
                                .clone(),
                        );
                    }
                    "--undo" if !undo => undo = true,
                    "--json" if !json => json = true,
                    _ => bail!(usage),
                }
            }
            return Ok(Command::Dismiss {
                command: command.clone(),
                machine,
                undo,
                json,
            });
        }
        Some("show") => {
            let usage = "usage: thirdshift show <command> [--spans | --span <id>] [--json]";
            if args.iter().any(|arg| arg == "--spans" || arg == "--span") {
                let command = args
                    .get(1)
                    .filter(|arg| !arg.starts_with('-'))
                    .ok_or_else(|| anyhow::anyhow!(usage))?;
                let (mut tree, mut span, mut json) = (false, None, false);
                let mut flags = args[2..].iter();
                while let Some(flag) = flags.next() {
                    match flag.as_str() {
                        "--json" if !json => json = true,
                        "--spans" if !tree && span.is_none() => tree = true,
                        "--span" if !tree && span.is_none() => {
                            span = Some(
                                flags
                                    .next()
                                    .filter(|id| !id.starts_with('-'))
                                    .ok_or_else(|| anyhow::anyhow!(usage))?
                                    .clone(),
                            );
                        }
                        _ => bail!(usage),
                    }
                }
                return Ok(Command::Spans {
                    command: command.clone(),
                    span,
                    json,
                });
            }
            return match &args[1..] {
                [command] if !command.starts_with('-') => Ok(Command::Show {
                    command: command.clone(),
                    json: false,
                }),
                [command, flag] if flag == "--json" && !command.starts_with('-') => {
                    Ok(Command::Show {
                        command: command.clone(),
                        json: true,
                    })
                }
                _ => bail!("usage: thirdshift show <command> [--json]"),
            };
        }
        Some("logs") => {
            match &args[1..] {
                [] => {
                    return Ok(Command::LogsList {
                        json: false,
                        owner: None,
                    });
                }
                [flag] if flag == "--json" => {
                    return Ok(Command::LogsList {
                        json: true,
                        owner: None,
                    });
                }
                [flag, id] if flag == "--command" && !id.starts_with('-') => {
                    return Ok(Command::LogsList {
                        json: false,
                        owner: Some(id.clone()),
                    });
                }
                [flag, id, json]
                    if flag == "--command" && !id.starts_with('-') && json == "--json" =>
                {
                    return Ok(Command::LogsList {
                        json: true,
                        owner: Some(id.clone()),
                    });
                }
                [flag, id] if flag == "--file" && !id.starts_with('-') => {
                    return Ok(Command::LogFile {
                        id: id.clone(),
                        follow: false,
                        json: false,
                    });
                }
                [flag, id, follow]
                    if flag == "--file" && !id.starts_with('-') && follow == "--follow" =>
                {
                    return Ok(Command::LogFile {
                        id: id.clone(),
                        follow: true,
                        json: false,
                    });
                }
                [flag, id, json]
                    if flag == "--file" && !id.starts_with('-') && json == "--json" =>
                {
                    return Ok(Command::LogFile {
                        id: id.clone(),
                        follow: false,
                        json: true,
                    });
                }
                _ => {}
            }
            let usage = "usage: thirdshift logs <command> [--session <kind>] [--tail] [--follow | --json] | thirdshift logs <command> --export <dir>";
            let command = args
                .get(1)
                .filter(|name| !name.starts_with('-'))
                .ok_or_else(|| anyhow::anyhow!(usage))?;
            if let [flag, directory] = &args[2..]
                && flag == "--export"
                && !directory.starts_with('-')
            {
                return Ok(Command::LogsExport {
                    command: command.clone(),
                    directory: directory.into(),
                });
            }
            let mut session = None;
            let mut follow = false;
            let mut json = false;
            let mut tail = false;
            let mut flags = args[2..].iter();
            while let Some(flag) = flags.next() {
                match flag.as_str() {
                    "--follow" if !follow => follow = true,
                    "--json" if !json => json = true,
                    "--tail" if !tail => tail = true,
                    "--session" if session.is_none() => {
                        session = Some(
                            flags
                                .next()
                                .filter(|kind| !kind.starts_with('-'))
                                .ok_or_else(|| anyhow::anyhow!(usage))?
                                .clone(),
                        );
                    }
                    _ => bail!(usage),
                }
            }
            anyhow::ensure!(!(follow && json), "--json cannot be combined with --follow");
            anyhow::ensure!(!(follow && tail), "--tail cannot be combined with --follow");
            return Ok(Command::Logs {
                command: command.clone(),
                session,
                follow,
                json,
                tail,
            });
        }
        Some("cronjobs") => {
            let mut json = false;
            let mut fleet = false;
            for flag in &args[1..] {
                match flag.as_str() {
                    "--json" if !json => json = true,
                    "--fleet" if !fleet => fleet = true,
                    _ => bail!("usage: thirdshift cronjobs [--fleet] [--json]"),
                }
            }
            return Ok(Command::CronJobs { json, fleet });
        }
        Some("launch-directories") => {
            return match &args[1..] {
                [] => Ok(Command::LaunchDirectories { json: false }),
                [flag] if flag == "--json" => Ok(Command::LaunchDirectories { json: true }),
                _ => bail!("usage: thirdshift launch-directories [--json]"),
            };
        }
        Some("score") => {
            return match &args[1..] {
                [] => Ok(Command::Score),
                _ => bail!("usage: thirdshift score"),
            };
        }
        Some("scores") => {
            let mut pull_request = None;
            let mut mine = false;
            let mut json = false;
            for argument in &args[1..] {
                match argument.as_str() {
                    "--mine" if !mine => mine = true,
                    "--json" if !json => json = true,
                    value if !value.starts_with('-') && pull_request.is_none() => {
                        pull_request = Some(value.to_owned());
                    }
                    _ => bail!("usage: thirdshift scores [<pull request>] [--mine] [--json]"),
                }
            }
            if mine && pull_request.is_none() {
                bail!("usage: thirdshift scores <pull request> --mine [--json]");
            }
            return Ok(Command::Scores {
                pull_request,
                mine,
                json,
            });
        }
        Some("plan-usage") => return plan_usage(&args[1..]).map(Command::PlanUsage),
        Some("trusted-apps") => {
            return crate::github::trusted_apps::Action::parse(&args[1..])
                .map(Command::TrustedApps);
        }
        Some("steward") => {
            let usage = "usage: thirdshift steward [harness <name>] [model <model>] [effort <level>] | steward --check [--json]";
            let (mut check, mut json) = (false, false);
            let mut harness = harness::Asked::default();
            let mut rest = args[1..].iter();
            while let Some(arg) = rest.next() {
                match arg.as_str() {
                    "--check" if !check => check = true,
                    "--json" if !json => json = true,
                    _ if take_harness_flag(&mut harness, arg, &mut rest)? => {}
                    _ => bail!(usage),
                }
            }
            if check {
                ensure!(harness == harness::Asked::default(), usage);
                return Ok(Command::StewardCheck { json });
            }
            ensure!(!json, usage);
            return Ok(Command::StewardTick { harness });
        }
        Some("resources") => {
            return match &args[1..] {
                [] => Ok(Command::Resources { json: false }),
                [flag] if flag == "--json" => Ok(Command::Resources { json: true }),
                _ => bail!("usage: thirdshift resources [--json]"),
            };
        }
        Some("status") => {
            let usage = "usage: thirdshift status [--all] [--group <group>]... [--json] [--machine <name> | --local]";
            let (mut json, mut all, mut machine, mut local) = (false, false, None, false);
            let mut groups = crate::logs::status::GroupFilter::default();
            let mut words = args[1..].iter();
            while let Some(word) = words.next() {
                match word.as_str() {
                    "--json" if !json => json = true,
                    "--all" if !all => all = true,
                    "--local" if !local && machine.is_none() => local = true,
                    "--group" => groups.add(words.next().context(usage)?)?,
                    "--machine" if machine.is_none() && !local => {
                        let name = words
                            .next()
                            .filter(|name| !name.starts_with('-') && !name.is_empty())
                            .context(usage)?;
                        machine = Some(name.clone());
                    }
                    _ => bail!(usage),
                }
            }
            return Ok(Command::Status {
                json,
                all,
                machine,
                local,
                groups,
            });
        }
        Some("skill") => {
            return match &args[1..] {
                [name] => Ok(Command::Skill {
                    name: name.clone(),
                    issue: None,
                }),
                [name, keyword, issue] if keyword == "issue" => Ok(Command::Skill {
                    name: name.clone(),
                    issue: Some(IssueInput::parse(issue)?),
                }),
                _ => bail!("usage: thirdshift skill <skill> [issue <issue>]"),
            };
        }
        Some("process" | "processes") => return parse_process(&args[1..]).map(Command::Process),
        Some("setup") => {
            return match &args[1..] {
                [] => Ok(Command::Setup),
                [extra, ..] => bail!("unexpected argument after setup: {extra}"),
            };
        }
        Some("email-test") => {
            return match &args[1..] {
                [] => Ok(Command::EmailTest(None)),
                [address] => Ok(Command::EmailTest(Some(address.clone()))),
                [_, extra, ..] => bail!("unexpected argument after the address: {extra}"),
            };
        }
        Some("architect") => return parse_architect(&args[1..]).map(Command::Architect),
        Some("triage") => return parse_triage(&args[1..]).map(Command::Triage),
        Some("release") => return parse_release(&args[1..]).map(Command::Release),
        Some("pickup") => return parse_pass(&args[1..], "pickup").map(Command::Pickup),
        Some("secure") => return parse_pass(&args[1..], "secure").map(Command::Secure),
        _ => {}
    }
    let mut issue = None;
    let mut flags = Flags::default();
    let mut hidden = child_run::Reader::default();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if take_flag(&mut flags, arg, &mut args)?
            || take_trust_author(&mut flags.trust_authors, arg, &mut args)?
            || hidden.take(arg, &mut args)?
        {
            continue;
        }
        if issue.is_some() {
            bail!("unexpected argument after the Issue URL: {arg}");
        }
        issue = Some(IssueInput::parse(arg)?);
    }
    let given = hidden.finish()?;
    ensure!(
        given.is_none() || flags.trust_authors.is_empty(),
        "a child Run inherits its author's trust"
    );
    let Some(issue) = issue else {
        bail!("missing Issue URL");
    };
    Ok(Command::Run(Box::new(RunArgs {
        issue,
        flags,
        given,
    })))
}

/// `plan-usage [--fleet | --machine <name> | --local] [--json]`,
/// `plan-usage --clear [<harness>] [--json]` or `plan-usage --push
/// [<destination>]`, in any order. Clearing and pushing act on this machine
/// alone.
fn plan_usage(args: &[String]) -> Result<crate::plan_usage::Action> {
    use crate::plan_usage::{Action, Selection};
    let usage = "usage: thirdshift plan-usage [--fleet | --machine <name> | --local] [--json] | --clear [<harness>] [--json] | --push [<destination>]";
    let (mut json, mut clear, mut harness) = (false, false, None);
    let (mut push, mut destination) = (false, None);
    let mut selection = Selection::Default;
    let mut words = args.iter().peekable();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--json" if !json => json = true,
            "--clear" if !clear => {
                clear = true;
                if let Some(name) = words.next_if(|name| !name.starts_with('-')) {
                    harness = Some(crate::plan_usage::subscription_named(name)?);
                }
            }
            "--push" if !push => {
                push = true;
                destination = words.next_if(|name| !name.starts_with('-')).cloned();
            }
            "--fleet" if selection == Selection::Default => selection = Selection::Fleet,
            "--local" if selection == Selection::Default => selection = Selection::Local,
            "--machine" if selection == Selection::Default => {
                let name = words.next().context("--machine needs a Fleet name")?;
                crate::config::console::fleet::validate_name(name)?;
                selection = Selection::Machine(name.clone());
            }
            _ => bail!("{usage}"),
        }
    }
    let shows = json || selection != Selection::Default;
    Ok(match (clear, push) {
        (true, true) => bail!("{usage}"),
        (true, false) if selection != Selection::Default => bail!(
            "--clear forgets this machine's cooldowns; run it on the Fleet machine or its Console\n{usage}"
        ),
        (true, false) => Action::Clear { harness, json },
        (false, true) if shows => bail!("{usage}"),
        (false, true) => Action::Push { destination },
        (false, false) => Action::Show { selection, json },
    })
}

fn metrics(args: &[String]) -> Result<MetricsArgs> {
    use chrono::Datelike;
    let usage = "usage: thirdshift metrics [<command>] [--json] [--fleet | --machine <name> | --push [<destination>]] [--window 7d|30d|12w|all] [--grain day|week] [--from <date>] [--through <date>] [--repo <owner/repository>] [--kind <kind>] [--harness <harness>] [--model <model>] [--version <thirdshift version>] [--account <account>]";
    let mut asked = MetricsArgs::default();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--json" if !asked.json => asked.json = true,
            "--fleet" if !asked.fleet => asked.fleet = true,
            "--push" if !asked.push => asked.push = true,
            "--machine" => {
                let name = words.next().context("--machine needs a Fleet name")?;
                crate::config::console::fleet::validate_name(name)?;
                anyhow::ensure!(asked.machine.is_none(), "repeated argument: --machine");
                asked.machine = Some(name.clone());
            }
            "--window" => {
                let value = words.next().context(usage)?;
                let window = MetricsWindow::NAMES
                    .iter()
                    .find(|(name, _)| name == value)
                    .map(|(_, window)| *window)
                    .context("--window needs 7d, 30d, 12w or all")?;
                anyhow::ensure!(asked.window.is_none(), "repeated argument: --window");
                asked.window = Some(window);
            }
            "--grain" => {
                let grain = match words.next().context(usage)?.as_str() {
                    "day" => MetricsGrain::Day,
                    "week" => MetricsGrain::Week,
                    _ => bail!("--grain needs day or week"),
                };
                anyhow::ensure!(asked.grain.is_none(), "repeated argument: --grain");
                asked.grain = Some(grain);
            }
            "--from" | "--through" => {
                let value = words.next().context(usage)?;
                let date = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .ok()
                    .filter(|date| date.format("%Y-%m-%d").to_string() == *value)
                    .with_context(|| format!("{word} needs a date (YYYY-MM-DD)"))?;
                let slot = if word == "--from" {
                    &mut asked.from
                } else {
                    &mut asked.through
                };
                anyhow::ensure!(slot.is_none(), "repeated argument: {word}");
                *slot = Some(date);
            }
            "--repo" => {
                let value = words.next().context(usage)?;
                anyhow::ensure!(
                    value.split('/').count() == 2
                        && value.split('/').all(|part| {
                            !part.is_empty()
                                && part.bytes().all(|byte| {
                                    byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)
                                })
                        }),
                    "--repo needs owner/repository"
                );
                asked.repositories.push(value.clone());
            }
            "--kind" | "--harness" | "--model" | "--version" | "--account" => {
                let value = words.next().context(usage)?;
                anyhow::ensure!(!value.trim().is_empty(), "{word} needs a value");
                match word.as_str() {
                    "--kind" => &mut asked.kinds,
                    "--harness" => &mut asked.harnesses,
                    "--model" => &mut asked.models,
                    "--version" => &mut asked.versions,
                    _ => &mut asked.accounts,
                }
                .push(value.clone());
            }
            word if !word.starts_with('-') && asked.command.is_none() => {
                asked.command = Some(word.into())
            }
            _ => bail!(usage),
        }
    }
    if asked.push {
        anyhow::ensure!(
            !asked.fleet && asked.machine.is_none() && !asked.json,
            "--push sends this machine's own trends; give no --fleet, --machine or --json"
        );
        // With --push, the one name given is the report destination.
        if let Some(name) = asked.command.take() {
            crate::config::console::fleet::validate_name(&name)?;
            asked.push_to = Some(name);
        }
    }
    anyhow::ensure!(
        asked.window.is_none()
            || (asked.grain.is_none() && asked.from.is_none() && asked.through.is_none()),
        "--window sets its own grain and dates; give --window or --grain, --from and --through"
    );
    if asked.grain.unwrap_or_default() == MetricsGrain::Week {
        for (flag, date) in [("--from", asked.from), ("--through", asked.through)] {
            anyhow::ensure!(
                date.is_none_or(|date| date.weekday() == chrono::Weekday::Mon),
                "{flag} needs a Monday week-start date (YYYY-MM-DD) unless --grain day"
            );
        }
    }
    anyhow::ensure!(
        asked
            .from
            .zip(asked.through)
            .is_none_or(|(from, through)| from <= through),
        "--from must not be after --through"
    );
    anyhow::ensure!(
        asked.command.is_none()
            || (asked.window.is_none()
                && asked.grain.is_none()
                && asked.from.is_none()
                && asked.through.is_none()
                && asked.repositories.is_empty()
                && asked.kinds.is_empty()
                && asked.harnesses.is_empty()
                && asked.models.is_empty()
                && asked.versions.is_empty()
                && asked.accounts.is_empty()),
        "window and filters apply only to metrics trends"
    );
    anyhow::ensure!(
        !(asked.fleet && asked.machine.is_some()),
        "give --fleet or --machine, not both"
    );
    anyhow::ensure!(
        asked.command.is_none() || !(asked.fleet || asked.machine.is_some()),
        "--fleet and --machine apply only to metrics trends; use show <command> --machine <name>"
    );
    Ok(asked)
}

fn parse_remote_details(args: &[String]) -> Result<Command> {
    let mut local_args = Vec::new();
    let mut machine = None;
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--machine" {
            anyhow::ensure!(machine.is_none(), "--machine may be given only once");
            machine = Some(
                words
                    .next()
                    .filter(|name| !name.starts_with('-'))
                    .context("--machine needs a Fleet name")?
                    .clone(),
            );
        } else {
            local_args.push(word.clone());
        }
    }
    let machine = machine.expect("machine flag present");
    let details = parse(&local_args)?;
    if crate::host::name().is_some_and(|hostname| hostname == machine) {
        return Ok(details);
    }
    use crate::logs::status::inspect::url;
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "only details reads have a remote JSON twin; other Commands, follow and export are refused"
    )]
    let route = match details {
        Command::Show { command, .. } => url("/peek", &command, None),
        Command::Spans { command, span, .. } => {
            let mut route =
                reqwest::Url::parse("http://localhost")?.join(&url("/spans", &command, None))?;
            if let Some(span) = span {
                route.query_pairs_mut().append_pair("span", &span);
            }
            format!("{}?{}", route.path(), route.query().unwrap_or_default())
        }
        Command::Logs {
            command,
            session,
            follow: false,
            tail,
            ..
        } => {
            let route = url("/log", &command, session.as_deref());
            if tail {
                format!("{route}&tail=true")
            } else {
                route
            }
        }
        Command::LogsList { owner, .. } => {
            owner.map_or_else(|| "/logs".into(), |id| format!("/logs/command/{id}"))
        }
        Command::LogFile {
            id, follow: false, ..
        } => format!("/logs/{id}"),
        _ => bail!(
            "remote details return JSON snapshots; follow logs or export a Trace on the owning machine"
        ),
    };
    Ok(Command::RemoteDetails { machine, route })
}

const PROCESS_USAGE: &str = "usage: thirdshift process list | show <name> | [check] <name> [issue <issue> | pull-request <PR URL>] [harness <name>] [model <model>] [effort <level>] [email [address] | email-unless-merged [address] | no-email] [merge | no-merge] [self-merge-check | no-self-merge-check] [security-review | no-security-review] [security-fix | no-security-fix] [security-close | no-security-close] [--plan-only]";

fn parse_review(args: &[String]) -> Result<ReviewArgs> {
    let mut pull_request = None;
    let mut author = None;
    let mut recommend_only = false;
    let mut flags = Flags::default();
    let mut words = args.iter().peekable();
    while let Some(arg) = words.next() {
        if arg == "--recommend-only" && !recommend_only {
            recommend_only = true;
        } else if arg == "--author" && author.is_none() {
            let login = words.next().context("--author requires a login")?;
            anyhow::ensure!(
                !login.is_empty() && !login.starts_with('-'),
                "--author requires a login"
            );
            author = Some(login.clone());
        } else if take_harness_flag(&mut flags.harness, arg, &mut words)?
            || take_email_flag(&mut flags.email, arg, &mut words)?
            || take_security_review_flag(&mut flags, arg)?
            || take_merge_flag(&mut flags.goal, arg)?
            || take_self_merge_check_flag(&mut flags.self_merge_check, arg)?
        {
        } else if pull_request.is_none() {
            pull_request = Some(crate::review::PullRequestUrl::parse(arg)?);
        } else {
            bail!("unexpected review argument: {arg}");
        }
    }
    let target = match (pull_request, author) {
        (Some(pr), None) => crate::review::Target::PullRequest(pr),
        (None, Some(login)) => crate::review::Target::Author(login),
        _ => bail!("usage: thirdshift review <PR URL> | --author <login> [--recommend-only]"),
    };
    ensure!(
        !recommend_only || flags.goal != Some(Goal::Merged),
        "--recommend-only cannot be combined with merge"
    );
    Ok(ReviewArgs {
        target,
        flags,
        mode: if recommend_only {
            crate::review::Mode::RecommendOnly
        } else {
            crate::review::Mode::Address
        },
    })
}

fn parse_fix(args: &[String]) -> Result<FixArgs> {
    let mut pull_request = None;
    let mut base = None;
    let mut author = None;
    let mut behind = None;
    let mut merge_base_fix = false;
    let mut flags = Flags::default();
    let mut words = args.iter().peekable();
    while let Some(arg) = words.next() {
        if matches!(arg.as_str(), "author" | "--author") {
            ask_word(&mut author, arg, words.next(), "a login")?;
        } else if matches!(arg.as_str(), "behind" | "--behind") {
            ensure!(behind.is_none(), "repeated argument: {arg}");
            behind = Some(
                words
                    .next()
                    .and_then(|word| word.parse().ok())
                    .with_context(|| {
                        format!("{arg} must be followed by a whole number from 0 up")
                    })?,
            );
        } else if matches!(arg.as_str(), "merge-base-fix" | "--merge-base-fix") {
            ensure!(!merge_base_fix, "repeated argument: {arg}");
            merge_base_fix = true;
        } else if take_pass_flag(&mut base, &mut flags, arg, &mut words)? {
        } else if pull_request.is_none() {
            pull_request = Some(crate::review::PullRequestInput::parse(arg)?);
        } else {
            bail!("unexpected fix argument: {arg}");
        }
    }
    if flags.parallel.is_some()
        || flags.security_review.is_some()
        || flags.security_fix.is_some()
        || flags.security_close.is_some()
    {
        bail!("parallel and security flags do not apply to Fix runs");
    }
    anyhow::ensure!(
        pull_request.is_none() || (base.is_none() && author.is_none()),
        "base and author apply only to a Fix Pass, not a targeted pull request"
    );
    ensure!(
        pull_request.is_none() || !merge_base_fix,
        "merge-base-fix applies only to a Fix Pass, not a targeted pull request"
    );
    ensure!(
        pull_request.is_none() || behind.is_none(),
        "behind applies only to a Fix Pass, not a targeted pull request"
    );
    Ok(FixArgs {
        target: match pull_request {
            Some(pr) => crate::fix::Target::PullRequest(pr),
            None => crate::fix::Target::Pass { base, author },
        },
        flags,
        merge_base_fix,
        behind,
    })
}

pub(crate) fn fix_retry(pr_url: &str, flags: &Flags) -> String {
    pull_request_retry("fix", pr_url, flags)
}

pub(crate) fn review_retry(pr_url: &str, flags: &Flags) -> String {
    pull_request_retry("review", pr_url, flags)
}

fn pull_request_retry(command: &str, pr_url: &str, flags: &Flags) -> String {
    let mut words = vec!["thirdshift".into(), command.into(), pr_url.into()];
    public_flag_words(flags, &mut words);
    shell_command(words)
}

fn parse_process(args: &[String]) -> Result<ProcessAction> {
    if args.is_empty() || matches!(args, [word] if word == "list") {
        return Ok(ProcessAction::List);
    }
    if args[0] == "list" {
        bail!(PROCESS_USAGE);
    }
    if args[0] == "show" {
        let [_, name] = args else {
            bail!(PROCESS_USAGE);
        };
        return Ok(ProcessAction::Show(process_name(name)?));
    }
    let mut name = None;
    let mut issue = None;
    let mut email = None;
    let mut goal = None;
    let mut review_flags = Flags::default();
    let mut plan_only = false;
    let mut asked = harness::Asked::default();
    let mut check = false;
    let mut expect_issue = false;
    let mut pull_request = None;
    let mut words = args.iter().peekable();
    while let Some(arg) = words.next() {
        if arg == PLAN_ONLY {
            if plan_only {
                bail!("repeated argument: {arg}");
            }
            plan_only = true;
            continue;
        }
        if take_harness_flag(&mut asked, arg, &mut words)? {
            continue;
        }
        if take_email_flag(&mut email, arg, &mut words)? {
            continue;
        }
        if take_merge_flag(&mut goal, arg)? {
            continue;
        }
        if take_self_merge_check_flag(&mut review_flags.self_merge_check, arg)? {
            continue;
        }
        if matches!(
            arg.as_str(),
            "security-review"
                | "--security-review"
                | "no-security-review"
                | "--no-security-review"
                | "security-fix"
                | "--security-fix"
                | "no-security-fix"
                | "--no-security-fix"
                | "security-close"
                | "--security-close"
                | "no-security-close"
                | "--no-security-close"
        ) && (name.is_some() || arg.starts_with("--"))
        {
            take_flag(&mut review_flags, arg, &mut words)?;
            continue;
        }
        // `check` is the subcommand only before the name. A later `check` is
        // the name, so a reserved file called check is still refused as one.
        if arg == "check"
            && !check
            && name.is_none()
            && issue.is_none()
            && email.is_none()
            && goal.is_none()
        {
            check = true;
            continue;
        }
        if arg == "pull-request" {
            if name.is_none() || issue.is_some() || expect_issue || pull_request.is_some() {
                bail!(PROCESS_USAGE);
            }
            pull_request = Some(crate::review::PullRequestUrl::parse(
                words.next().context(PROCESS_USAGE)?,
            )?);
            continue;
        }
        if arg == "issue" {
            if name.is_none() || expect_issue || issue.is_some() || pull_request.is_some() {
                bail!(PROCESS_USAGE);
            }
            expect_issue = true;
            continue;
        }
        if expect_issue {
            issue = Some(IssueInput::parse(arg)?);
            expect_issue = false;
            continue;
        }
        if name.is_some() || arg.starts_with('-') {
            bail!(PROCESS_USAGE);
        }
        name = Some(process_name(arg)?);
    }
    if expect_issue
        || ((email.is_some()
            || goal.is_some()
            || review_flags.self_merge_check.is_some()
            || review_flags.security_review.is_some()
            || review_flags.security_fix.is_some()
            || review_flags.security_close.is_some()
            || plan_only)
            && (check || name.is_none()))
    {
        bail!(PROCESS_USAGE);
    }
    let Some(name) = name else {
        bail!(PROCESS_USAGE);
    };
    let command = ProcessRun {
        name,
        issue,
        pull_request,
        asked,
        email,
        goal,
        self_merge_check: review_flags.self_merge_check,
        security_review: review_flags.security_review,
        security_fix: review_flags.security_fix,
        security_close: review_flags.security_close,
        plan_only,
    };
    Ok(if check {
        ProcessAction::Check(command)
    } else {
        ProcessAction::Run(command)
    })
}

/// Record a merge flag in `goal`. False, taking nothing, when `arg` is not one.
fn take_merge_flag(goal: &mut Option<Goal>, arg: &str) -> Result<bool> {
    let asked = match arg {
        "merge" | "--merge" => Goal::Merged,
        "no-merge" | "--no-merge" => Goal::ReadyForReview,
        _ => return Ok(false),
    };
    ask_once(goal, asked, arg, MERGE_FLAGS)?;
    Ok(true)
}

fn take_self_merge_check_flag(flag: &mut Option<SelfMergeCheckAsk>, arg: &str) -> Result<bool> {
    let check = match arg {
        "self-merge-check" | "--self-merge-check" => SelfMergeCheckAsk::Require,
        "no-self-merge-check" | "--no-self-merge-check" => SelfMergeCheckAsk::Skip,
        _ => return Ok(false),
    };
    ask_once(flag, check, arg, "self-merge-check and no-self-merge-check")?;
    Ok(true)
}

/// Record an email flag in `email`. False, taking nothing, when `arg` is not one.
fn take_email_flag<'a>(
    email: &mut Option<NotificationAsk>,
    arg: &str,
    rest: &mut Peekable<impl Iterator<Item = &'a String>>,
) -> Result<bool> {
    let asked = match arg {
        "email" | "--email" => {
            NotificationAsk::Send(rest.next_if(|next| is_address(next)).cloned())
        }
        "email-unless-merged" | "--email-unless-merged" => {
            NotificationAsk::SendUnlessMerged(rest.next_if(|next| is_address(next)).cloned())
        }
        "no-email" | "--no-email" => NotificationAsk::Skip,
        _ => return Ok(false),
    };
    ask_once(email, asked, arg, EMAIL_FLAGS)?;
    Ok(true)
}

/// A process name is one path component. A slash is an argument error, not a
/// file rule: the file is `~/.thirdshift/processes/<name>.toml`.
fn process_name(name: &str) -> Result<String> {
    if !one_path_component(name) {
        bail!(PROCESS_USAGE);
    }
    Ok(name.to_string())
}

/// One path component: not empty, not `.` or `..`, and no separator or line break.
pub(crate) fn one_path_component(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0', '\n', '\r'])
}

/// Parse the arguments after `architect`: at most one focus, and its flags,
/// in any order. Only `skip-author` can repeat. `base` must be followed by
/// the Base branch. [`PLAN_ONLY`] dispatches nothing, so the flags for the dispatched
/// run, `merge`, `no-merge`, `parallel`, `base-fix`, `no-base-fix`,
/// `harness`, `model` and `effort`, can't go with it. `email`,
/// `email-unless-merged` and `no-email` are for the Architect run's own Run
/// notification. The review uses `base` and checks `skip-author` before it
/// starts, so those also go with [`PLAN_ONLY`]. Flags never become the focus.
fn parse_architect(args: &[String]) -> Result<ArchitectArgs> {
    let mut skip_authors = crate::skip_authors::SkipAuthors::default();
    let mut focus = None;
    let mut base = None;
    let mut plan_only = false;
    let mut flags = Flags::default();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if take_skip_author(&mut skip_authors, arg, &mut args)?
            || take_pass_flag(&mut base, &mut flags, arg, &mut args)?
        {
            continue;
        }
        match arg.as_str() {
            PLAN_ONLY => {
                if plan_only {
                    bail!("repeated argument: {arg}");
                }
                plan_only = true;
            }
            _ if arg.starts_with('-') => {
                bail!("unexpected argument after architect: {arg}")
            }
            _ if focus.is_some() => bail!("unexpected argument after the focus: {arg}"),
            _ if arg.trim().is_empty() => bail!("the focus is empty"),
            _ => focus = Some(arg.clone()),
        }
    }
    if plan_only && flags.any_for_dispatched_run() {
        bail!(
            "merge, no-merge, parallel, base-fix, no-base-fix, harness, model and effort \
             can't be used with {PLAN_ONLY}: it dispatches no run for them to apply to"
        );
    }
    Ok(ArchitectArgs {
        skip_authors,
        focus,
        base,
        flags,
        plan_only,
    })
}

pub struct ReleaseArgs {
    pub version: Option<String>,
    pub bump: Option<crate::release::Bump>,
    pub with_experiment: bool,
    pub review: bool,
    pub harness: harness::Asked,
    pub email: Option<NotificationAsk>,
}

fn parse_release(args: &[String]) -> Result<ReleaseArgs> {
    let mut version = None;
    let mut bump = None;
    let mut with_experiment = false;
    let mut review = false;
    let mut harness = harness::Asked::default();
    let mut email = None;
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        if take_email_flag(&mut email, arg, &mut rest)?
            || take_harness_flag(&mut harness, arg, &mut rest)?
        {
            continue;
        }
        match arg.as_str() {
            "--with-experiment" => {
                with_experiment = true;
                continue;
            }
            "--review" => {
                review = true;
                continue;
            }
            _ => {}
        }
        if let Some(level) = crate::release::Bump::from_flag(arg) {
            ensure!(
                bump.is_none() && version.is_none(),
                "release version and bump flags are mutually exclusive"
            );
            bump = Some(level);
            continue;
        }
        ensure!(
            bump.is_none() || arg.starts_with('-'),
            "release version and bump flags are mutually exclusive"
        );
        ensure!(
            version.is_none() && !arg.starts_with('-'),
            "unexpected argument after release: {arg}"
        );
        version = Some(arg.clone());
    }
    Ok(ReleaseArgs {
        version,
        bump,
        with_experiment,
        review,
        harness,
        email,
    })
}

/// A Report or issue to investigate, or an unattended Triage Pass.
pub struct TriageArgs {
    pub skip_authors: crate::skip_authors::SkipAuthors,
    pub trust_authors: Vec<String>,
    pub issue: Option<IssueInput>,
    pub base: Option<String>,
    pub file: Option<String>,
    pub read_machine: bool,
    pub recommend_only: bool,
    pub allow_ready_for_agent: bool,
    pub harness: harness::Asked,
    pub email: Option<NotificationAsk>,
}

fn parse_triage(args: &[String]) -> Result<TriageArgs> {
    let mut parsed = TriageArgs {
        skip_authors: Default::default(),
        trust_authors: Vec::new(),
        issue: None,
        base: None,
        file: None,
        read_machine: false,
        recommend_only: false,
        allow_ready_for_agent: false,
        harness: harness::Asked::default(),
        email: None,
    };
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--read-machine" if !parsed.read_machine => parsed.read_machine = true,
            "--recommend-only" if !parsed.recommend_only => parsed.recommend_only = true,
            "--allow-ready-for-agent" if !parsed.allow_ready_for_agent => {
                parsed.allow_ready_for_agent = true
            }
            "--file" => ask_word(&mut parsed.file, arg, rest.next(), "a Report path")?,
            "base" => ask_word(&mut parsed.base, arg, rest.next(), "a Base branch")?,
            _ if take_trust_author(&mut parsed.trust_authors, arg, &mut rest)? => {}
            _ if take_skip_author(&mut parsed.skip_authors, arg, &mut rest)? => {}
            _ if take_email_flag(&mut parsed.email, arg, &mut rest)? => {}
            _ if take_harness_flag(&mut parsed.harness, arg, &mut rest)? => {}
            _ if parsed.issue.is_none() && !arg.starts_with('-') => {
                parsed.issue = Some(IssueInput::parse(arg)?)
            }
            _ => bail!("unexpected argument after triage: {arg}"),
        }
    }
    ensure!(
        parsed.issue.is_none() || parsed.file.is_none(),
        "cannot combine a triage Issue with --file <path>"
    );
    ensure!(
        parsed.skip_authors.0.is_empty() || (parsed.issue.is_none() && parsed.file.is_none()),
        "skip-author applies only to a Triage Pass, not an issue or Report"
    );
    Ok(parsed)
}

/// Parse the arguments after `pickup` or `secure`. Both accept repeated
/// `skip-author` words. `base` must be followed by the Base branch.
/// `lowest-first` and `highest-first` are a Pickup run's only: they say
/// which end of the issue numbers it takes its Ready issue from, over the
/// User config.
fn parse_pass(args: &[String], command: &str) -> Result<PassArgs> {
    let mut base = None;
    let mut flags = Flags::default();
    let mut order = None;
    let mut skip_authors = crate::skip_authors::SkipAuthors::default();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if take_skip_author(&mut skip_authors, arg, &mut args)?
            || (command == "pickup" && take_trust_author(&mut flags.trust_authors, arg, &mut args)?)
        {
            continue;
        }
        if command == "pickup" && take_pickup_order(&mut order, arg)? {
            continue;
        }
        if !take_pass_flag(&mut base, &mut flags, arg, &mut args)? {
            bail!("unexpected argument after {command}: {arg}");
        }
    }
    Ok(PassArgs {
        base,
        flags,
        order,
        skip_authors,
    })
}

fn take_trust_author<'a>(
    authors: &mut Vec<String>,
    arg: &str,
    rest: &mut impl Iterator<Item = &'a String>,
) -> Result<bool> {
    if !matches!(arg, "trust-author" | "--trust-author") {
        return Ok(false);
    }
    let login = rest
        .next()
        .filter(|login| !login.trim().is_empty() && !login.starts_with('-'))
        .with_context(|| format!("{arg} requires a login"))?;
    authors.push(login.clone());
    Ok(true)
}

fn take_skip_author<'a>(
    skipped: &mut crate::skip_authors::SkipAuthors,
    arg: &str,
    rest: &mut Peekable<impl Iterator<Item = &'a String>>,
) -> Result<bool> {
    if !matches!(arg, "skip-author" | "--skip-author") {
        return Ok(false);
    }
    let login = rest
        .next()
        .filter(|login| !login.is_empty() && !login.starts_with('-'))
        .with_context(|| format!("{arg} requires a login"))?;
    skipped.0.push(login.clone());
    Ok(true)
}

/// Record in `order` what the Pickup flag `arg` asks for, if it is one of
/// the order words, with or without its dashes. False, taking nothing, if
/// `arg` is none of them.
fn take_pickup_order(order: &mut Option<PickupOrder>, arg: &str) -> Result<bool> {
    let asked = match arg {
        "lowest-first" | "--lowest-first" => PickupOrder::LowestFirst,
        "highest-first" | "--highest-first" => PickupOrder::HighestFirst,
        _ => return Ok(false),
    };
    ask_once(order, asked, arg, ORDER_FLAGS)?;
    Ok(true)
}

/// Take a Pass's shared words: its Base branch and the flags for its
/// dispatched run and its own Run notification. Each kind's parser handles
/// only the arguments specific to that kind.
fn take_pass_flag<'a>(
    base: &mut Option<String>,
    flags: &mut Flags,
    arg: &str,
    rest: &mut Peekable<impl Iterator<Item = &'a String>>,
) -> Result<bool> {
    match arg {
        "base" | "--base" => {
            ask_word(base, arg, rest.next(), "a branch")?;
            Ok(true)
        }
        _ => take_flag(flags, arg, rest),
    }
}

/// Record in `flags` what `arg` asks for, if it is one of the flags a Run
/// and a Pass both take, with or without its dashes,
/// taking from `rest` the address after `email` or `email-unless-merged`,
/// if one is there, the
/// number after `parallel`, and the name or level after `harness`, `model`
/// and `effort`. False, taking nothing, if `arg` is none of them.
fn take_flag<'a>(
    flags: &mut Flags,
    arg: &str,
    rest: &mut Peekable<impl Iterator<Item = &'a String>>,
) -> Result<bool> {
    if take_email_flag(&mut flags.email, arg, rest)? {
        return Ok(true);
    }
    if take_merge_flag(&mut flags.goal, arg)?
        || take_self_merge_check_flag(&mut flags.self_merge_check, arg)?
    {
        return Ok(true);
    }
    if take_security_review_flag(flags, arg)? {
        return Ok(true);
    }
    match arg {
        "merge-base-fix" | "--merge-base-fix" => {
            bail!("merge-base-fix applies only to a Fix Pass")
        }
        "parallel" | "--parallel" => ask_parallel(&mut flags.parallel, arg, rest.next())?,
        BASE_FIX | "--base-fix" => {
            ask_once(&mut flags.base_fix, BaseFixAsk::Allow, arg, BASE_FIX_FLAGS)?
        }
        "no-base-fix" | "--no-base-fix" => {
            ask_once(&mut flags.base_fix, BaseFixAsk::Forbid, arg, BASE_FIX_FLAGS)?
        }
        "security-fix" | "--security-fix" => ask_once(
            &mut flags.security_fix,
            crate::security::FixAsk::Allow,
            arg,
            SECURITY_FIX_FLAGS,
        )?,
        "no-security-fix" | "--no-security-fix" => ask_once(
            &mut flags.security_fix,
            crate::security::FixAsk::Forbid,
            arg,
            SECURITY_FIX_FLAGS,
        )?,
        "security-close" | "--security-close" => ask_once(
            &mut flags.security_close,
            crate::security::CloseAsk::Allow,
            arg,
            SECURITY_CLOSE_FLAGS,
        )?,
        "no-security-close" | "--no-security-close" => ask_once(
            &mut flags.security_close,
            crate::security::CloseAsk::Forbid,
            arg,
            SECURITY_CLOSE_FLAGS,
        )?,
        _ => return take_harness_flag(&mut flags.harness, arg, rest),
    }
    Ok(true)
}

/// The same Security review ask applies to Ticket and Review runs.
fn take_security_review_flag(flags: &mut Flags, arg: &str) -> Result<bool> {
    match arg {
        "security-review" | "--security-review" => ask_once(
            &mut flags.security_review,
            crate::security::review::Ask::Allow,
            arg,
            SECURITY_REVIEW_FLAGS,
        )?,
        "no-security-review" | "--no-security-review" => ask_once(
            &mut flags.security_review,
            crate::security::review::Ask::Forbid,
            arg,
            SECURITY_REVIEW_FLAGS,
        )?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// Take the Harness, Model and Effort words shared by Commands, consuming
/// nothing when `arg` is not one of them.
fn take_harness_flag<'a>(
    asked: &mut harness::Asked,
    arg: &str,
    rest: &mut impl Iterator<Item = &'a String>,
) -> Result<bool> {
    match arg {
        "harness" | "--harness" => ask_harness(&mut asked.harness, arg, rest.next())?,
        "model" | "--model" => {
            let model = &mut asked.model_and_effort.model;
            ask_word(model, arg, rest.next(), "a model")?
        }
        "effort" | "--effort" => {
            let effort = &mut asked.model_and_effort.effort;
            ask_word(effort, arg, rest.next(), "an effort level")?
        }
        _ => return Ok(false),
    }
    Ok(true)
}

const ORDER_FLAGS: &str = "lowest-first and highest-first";
const MERGE_FLAGS: &str = "merge and no-merge";
const EMAIL_FLAGS: &str = "email, email-unless-merged and no-email";
const BASE_FIX_FLAGS: &str = "base-fix and no-base-fix";
const SECURITY_REVIEW_FLAGS: &str = "security-review and no-security-review";
const SECURITY_FIX_FLAGS: &str = "security-fix and no-security-fix";
const SECURITY_CLOSE_FLAGS: &str = "security-close and no-security-close";

/// Record in `given` what the flag `arg` asked for: the same kind of ask
/// twice is a repeated argument, and a different one contradicts the first,
/// as one of the pair of `flags` can't go with the other.
fn ask_once<T>(given: &mut Option<T>, asked: T, arg: &str, flags: &str) -> Result<()> {
    match given {
        None => *given = Some(asked),
        Some(given) if discriminant(given) == discriminant(&asked) => {
            bail!("repeated argument: {arg}")
        }
        Some(_) => bail!("{flags} can't be used together"),
    }
    Ok(())
}

/// Record in `parallel` the number `n` that follows the flag `arg`: a whole
/// number from 1 up, given once.
fn ask_parallel(parallel: &mut Option<NonZeroUsize>, arg: &str, n: Option<&String>) -> Result<()> {
    if parallel.is_some() {
        bail!("repeated argument: {arg}");
    }
    let Some(n) = n.and_then(|n| n.parse::<NonZeroUsize>().ok()) else {
        let given = n.map(|n| format!(", not {n}")).unwrap_or_default();
        bail!("{arg} must be followed by a whole number from 1 up{given}");
    };
    *parallel = Some(n);
    Ok(())
}

/// Record in `given` the `word` that follows the flag `arg`, given once: a
/// branch, a model or an effort level, as `what` says. None of those starts
/// with a dash, so a flag there is not taken for one.
fn ask_word(
    given: &mut Option<String>,
    arg: &str,
    word: Option<&String>,
    what: &str,
) -> Result<()> {
    if given.is_some() {
        bail!("repeated argument: {arg}");
    }
    match word {
        Some(word) if word.starts_with('-') => {
            bail!("{arg} must be followed by {what}, not {word}")
        }
        Some(word) if !word.trim().is_empty() => *given = Some(word.clone()),
        _ => bail!("{arg} must be followed by {what}"),
    }
    Ok(())
}

/// Record in `harness` the Harness `name` that follows the flag `arg`, given
/// once.
fn ask_harness(harness: &mut Option<Harness>, arg: &str, name: Option<&String>) -> Result<()> {
    if harness.is_some() {
        bail!("repeated argument: {arg}");
    }
    let Some(named) = name.and_then(|name| Harness::named(name)) else {
        let given = name.map(|name| format!(", not {name}")).unwrap_or_default();
        bail!("{arg} must be followed by {}{given}", harness::names());
    };
    *harness = Some(named);
    Ok(())
}

/// Is `arg`, after `email` or `email-unless-merged`, the address to send to? Only if it looks like
/// one, so the Issue URL is never taken for it, nor is an Architect run's
/// focus unless it has an `@`.
pub(crate) fn is_address(arg: &str) -> bool {
    arg.contains('@') && !arg.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::ModelAndEffort;

    const URL: &str = "https://github.com/acme/widgets/issues/7";

    use crate::test_support::guidance::words as shell_words;

    #[test]
    fn merge_base_fix_remains_a_literal_base_value() {
        assert_eq!(
            pickup_args(&["pickup", "base", "merge-base-fix"])
                .base
                .as_deref(),
            Some("merge-base-fix")
        );
    }

    #[test]
    fn merge_base_fix_is_only_a_fix_pass_word() {
        for word in ["merge-base-fix", "--merge-base-fix"] {
            for args in [
                vec!["architect", word],
                vec!["pickup", word],
                vec!["secure", word],
                vec!["triage", word],
                vec!["review", "https://github.com/acme/widgets/pull/1", word],
                vec![URL, word],
                vec!["help", word],
                vec!["fix", "1", word],
                vec!["fix", word, "https://github.com/acme/widgets/pull/1"],
                vec!["fix", "merge-base-fix", word],
            ] {
                let words: Vec<String> = args.iter().map(|word| (*word).into()).collect();
                assert!(parse(&words).is_err(), "{args:?} was accepted");
            }
        }
    }

    #[test]
    fn continuation_roundtrips_effective_choices_and_literal_shell_values() {
        use crate::asks::Asks;
        use crate::harness::{Choice, ChosenBy};
        for is_spec in [false, true] {
            for goal in [Goal::Merged, Goal::ReadyForReview] {
                for base_fix in [
                    BaseFixAsk::Allow,
                    BaseFixAsk::Forbid,
                    BaseFixAsk::Undecided {
                        retry: "do not serialize this".into(),
                    },
                ] {
                    let asks = Asks {
                        trust_authors: vec![],
                        merge_label_from: Vec::new(),
                        delivery_limits: crate::delivery::Limits::default(),
                        sign_off_hold: None,
                        self_merge_check: None,
                        self_merge_check_override: None,
                        security_review_harness: None,
                        security_review_default: None,
                        goal,
                        base_fix: base_fix.clone(),
                        tickets_at_once: NonZeroUsize::new(5).unwrap(),
                        parallel_asked: false,
                        security_fix: true,
                        security_close: true,
                        security_review: true,
                        launch_pull: false,
                        notification: NotificationAsk::Skip,
                        has_issue_routes: true,
                        ticket_fallback: None,
                        harness_flags: harness::Asked {
                            model_and_effort: crate::harness::ModelAndEffort {
                                effort: Some("high".into()),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                        harness: Choice {
                            harness: Harness::Codex,
                            model: Some("vendor/model's $(touch never); `literal`".into()),
                            effort: Some("max".into()),
                            chosen_by: ChosenBy::UserConfig,
                        },
                    };
                    let command = continuation(&IssueUrl::parse(URL).unwrap(), &asks, is_spec);
                    let Command::Run(run) = parse(&shell_words(&command)).unwrap() else {
                        panic!("not a Run: {command}")
                    };
                    assert_eq!(run.issue, IssueInput::Url(IssueUrl::parse(URL).unwrap()));
                    assert_eq!(run.flags.goal, Some(goal));
                    assert_eq!(
                        run.flags.parallel,
                        is_spec.then_some(NonZeroUsize::new(5).unwrap())
                    );
                    if is_spec {
                        assert_eq!(run.flags.harness, asks.harness_flags);
                    } else {
                        assert_eq!(run.flags.harness.harness, Some(Harness::Codex));
                        assert_eq!(run.flags.harness.model_and_effort.model, asks.harness.model);
                        assert_eq!(
                            run.flags.harness.model_and_effort.effort,
                            asks.harness.effort
                        );
                    }
                    assert_eq!(
                        run.flags.base_fix,
                        if matches!(base_fix, BaseFixAsk::Undecided { .. }) {
                            None
                        } else {
                            Some(base_fix)
                        }
                    );
                    assert_eq!(run.flags.security_fix, Some(crate::security::FixAsk::Allow));
                    assert_eq!(
                        run.flags.security_review,
                        Some(crate::security::review::Ask::Allow)
                    );
                    assert!(run.given.is_none());
                    assert!(!command.contains("do not serialize"));
                }
            }
        }
    }

    #[test]
    fn base_fix_guidance_preserves_a_model_label_with_spaces() {
        let flags = Flags {
            harness: harness::Asked {
                model_and_effort: ModelAndEffort {
                    model: Some("Model Label With Spaces".into()),
                    effort: None,
                },
                ..harness::Asked::default()
            },
            ..Flags::default()
        };
        let command = retry_with_base_fix(&IssueUrl::parse(URL).unwrap(), &flags);
        let Command::Run(run) = parse(&shell_words(&command)).unwrap() else {
            panic!("not a Run: {command}");
        };
        assert_eq!(
            run.flags,
            Flags {
                base_fix: Some(BaseFixAsk::Allow),
                ..flags
            }
        );
        assert_eq!(run.issue, IssueInput::Url(IssueUrl::parse(URL).unwrap()));
        assert!(run.given.is_none());
    }

    /// Supplied public asks cover positive, negative, undecided and omitted choices.
    fn guidance_flags() -> Vec<Flags> {
        vec![
            Flags::default(),
            Flags {
                trust_authors: vec![],
                goal: Some(Goal::Merged),
                self_merge_check: None,
                email: Some(NotificationAsk::Send(Some("day@example.com".into()))),
                parallel: NonZeroUsize::new(2),
                base_fix: Some(BaseFixAsk::Forbid),
                security_fix: Some(crate::security::FixAsk::Forbid),
                security_close: None,
                security_review: Some(crate::security::review::Ask::Allow),
                harness: harness::Asked {
                    harness: Some(Harness::Codex),
                    model_and_effort: ModelAndEffort {
                        model: Some("gpt-6.1-sol".into()),
                        effort: Some("max".into()),
                    },
                },
            },
            Flags {
                goal: Some(Goal::ReadyForReview),
                email: Some(NotificationAsk::Skip),
                parallel: NonZeroUsize::new(1),
                base_fix: Some(BaseFixAsk::Allow),
                security_fix: Some(crate::security::FixAsk::Allow),
                security_review: Some(crate::security::review::Ask::Forbid),
                ..Flags::default()
            },
            Flags {
                email: Some(NotificationAsk::Send(None)),
                base_fix: Some(BaseFixAsk::Undecided {
                    retry: "computed child retry must stay private".into(),
                }),
                ..Flags::default()
            },
            Flags {
                email: Some(NotificationAsk::SendUnlessMerged(Some(
                    "day@example.com".into(),
                ))),
                ..Flags::default()
            },
            Flags {
                email: Some(NotificationAsk::SendUnlessMerged(None)),
                ..Flags::default()
            },
        ]
    }

    #[test]
    fn both_guidance_operations_round_trip_public_choices_and_enable_permission_once() {
        let issue = IssueUrl::parse(URL).unwrap();
        for flags in guidance_flags() {
            let command = retry_with_base_fix(&issue, &flags);
            let words = shell_words(&command);
            assert_eq!(words.iter().filter(|word| *word == "base-fix").count(), 1);
            let Command::Run(run) = parse(&words).unwrap() else {
                panic!("{command}")
            };
            assert_eq!(run.issue, IssueInput::Url(issue.clone()));
            assert!(run.given.is_none());
            assert_eq!(
                run.flags,
                Flags {
                    base_fix: Some(BaseFixAsk::Allow),
                    ..flags.clone()
                }
            );

            for base in [None, Some("main")] {
                let command = retry_with_security_fix(base, &flags, &Default::default());
                let words = shell_words(&command);
                assert_eq!(
                    words.iter().filter(|word| *word == "security-fix").count(),
                    1
                );
                let Command::Secure(pass) = parse(&words).unwrap() else {
                    panic!("{command}")
                };
                assert_eq!(pass.base.as_deref(), base);
                let public_base_fix = match &flags.base_fix {
                    Some(BaseFixAsk::Undecided { .. }) => None,
                    other => other.clone(),
                };
                assert_eq!(
                    pass.flags,
                    Flags {
                        security_fix: Some(crate::security::FixAsk::Allow),
                        base_fix: public_base_fix,
                        ..flags.clone()
                    }
                );
            }
        }
    }

    #[test]
    fn guidance_preserves_literal_shell_punctuation_in_every_public_value() {
        let issue = IssueUrl::parse(URL).unwrap();
        for value in [
            "Model Label With Spaces",
            "O'Brien",
            "\"double quotes\"",
            "Unicode 模型 π",
            "literal $fixture ${fixture} $(printf fixture) `printf fixture` ; & | < > ( ) * ? ! [ ] \\ \t\nnext",
        ] {
            let flags = Flags {
                email: Some(NotificationAsk::Send(Some(format!("literal@{value}")))),
                harness: harness::Asked {
                    model_and_effort: ModelAndEffort {
                        model: Some(value.into()),
                        effort: Some(value.into()),
                    },
                    ..harness::Asked::default()
                },
                ..Flags::default()
            };
            let command = retry_with_base_fix(&issue, &flags);
            let Command::Run(run) = parse(&shell_words(&command)).unwrap() else {
                panic!("{command}")
            };
            assert_eq!(
                run.flags,
                Flags {
                    base_fix: Some(BaseFixAsk::Allow),
                    ..flags.clone()
                }
            );
            assert!(run.given.is_none());
            let command = retry_with_security_fix(Some(value), &flags, &Default::default());
            let Command::Secure(pass) = parse(&shell_words(&command)).unwrap() else {
                panic!("{command}")
            };
            assert_eq!(pass.base.as_deref(), Some(value));
            assert_eq!(
                pass.flags,
                Flags {
                    security_fix: Some(crate::security::FixAsk::Allow),
                    ..flags
                }
            );
        }
    }

    #[test]
    fn both_guidance_operations_preserve_every_explicit_harness() {
        for harness in [
            Harness::Claude,
            Harness::Codex,
            Harness::Agy,
            Harness::Grok,
            Harness::Muse,
            Harness::OpenCode,
            Harness::Kimi,
        ] {
            let flags = Flags {
                harness: harness::Asked {
                    harness: Some(harness),
                    ..harness::Asked::default()
                },
                ..Flags::default()
            };
            let command = retry_with_base_fix(&IssueUrl::parse(URL).unwrap(), &flags);
            let Command::Run(run) = parse(&shell_words(&command)).unwrap() else {
                panic!("{command}")
            };
            assert_eq!(
                run.flags,
                Flags {
                    base_fix: Some(BaseFixAsk::Allow),
                    ..flags.clone()
                }
            );
            let command = retry_with_security_fix(None, &flags, &Default::default());
            let Command::Secure(pass) = parse(&shell_words(&command)).unwrap() else {
                panic!("{command}")
            };
            assert_eq!(
                pass.flags,
                Flags {
                    security_fix: Some(crate::security::FixAsk::Allow),
                    ..flags
                }
            );
        }
    }

    #[test]
    fn security_review_words_are_accepted_on_commands_that_start_runs() {
        for command in [URL, "pickup", "architect", "secure"] {
            for word in [
                "security-review",
                "--security-review",
                "no-security-review",
                "--no-security-review",
            ] {
                assert!(parse_strs(&[command, word]).is_ok(), "{command} {word}");
            }
        }
        assert!(parse_strs(&[URL, "security-review", "no-security-review"]).is_err());
        assert!(parse_strs(&[URL, "security-review", "--security-review"]).is_err());
    }

    #[test]
    fn security_close_words_are_accepted_on_commands_that_start_runs() {
        use crate::security::CloseAsk;
        for command in [URL, "pickup", "architect", "secure"] {
            for (word, expected) in [
                ("security-close", CloseAsk::Allow),
                ("--security-close", CloseAsk::Allow),
                ("no-security-close", CloseAsk::Forbid),
                ("--no-security-close", CloseAsk::Forbid),
            ] {
                let flags = match parse_strs(&[command, word]) {
                    Ok(Command::Run(run)) => run.flags,
                    Ok(Command::Pickup(pass) | Command::Secure(pass)) => pass.flags,
                    Ok(Command::Architect(architect)) => architect.flags,
                    _ => panic!("{command} {word}: unexpected command"),
                };
                assert_eq!(flags.security_close, Some(expected), "{command} {word}");
            }
        }
        assert!(parse_strs(&[URL, "security-close", "no-security-close"]).is_err());
        assert!(parse_strs(&[URL, "security-close", "--security-close"]).is_err());
        assert!(parse_strs(&["secure", "security-close", "no-security-fix"]).is_ok());
    }

    fn parse_strs(args: &[&str]) -> Result<Command> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        parse(&args)
    }

    /// The Run `args` parse to.
    fn run_args(args: &[&str]) -> RunArgs {
        match parse_strs(args) {
            Ok(Command::Run(run_args)) => *run_args,
            Ok(_) => panic!("{args:?}: not a Run"),
            Err(error) => panic!("{args:?}: {error:#}"),
        }
    }

    #[test]
    fn issue_numbers_leave_numeric_option_values_with_their_flags() {
        for input in ["106", "000106"] {
            for args in [
                vec![
                    "parallel", "2", "model", "123", "effort", "456", "email", "merge", input,
                ],
                vec![
                    input,
                    "--parallel",
                    "2",
                    "--model",
                    "123",
                    "--effort",
                    "456",
                    "--email",
                    "--merge",
                ],
            ] {
                let run = run_args(&args);
                assert_eq!(run.issue, IssueInput::Number(106.try_into().unwrap()));
                assert_eq!(run.flags.parallel, NonZeroUsize::new(2));
                assert_eq!(
                    run.flags.harness.model_and_effort.model.as_deref(),
                    Some("123")
                );
                assert_eq!(
                    run.flags.harness.model_and_effort.effort.as_deref(),
                    Some("456")
                );
                assert_eq!(run.flags.email, Some(NotificationAsk::Send(None)));
                assert_eq!(run.flags.goal, Some(Goal::Merged));
            }
        }
        for args in [
            vec!["model", "106"],
            vec!["effort", "106"],
            vec!["parallel", "106"],
        ] {
            assert_eq!(rejection(&args), "missing Issue URL");
        }
        let run = run_args(&["18446744073709551615"]);
        assert_eq!(run.issue, IssueInput::Number(u64::MAX.try_into().unwrap()));
    }

    /// The Architect run `args` parse to.
    fn architect_args(args: &[&str]) -> ArchitectArgs {
        match parse_strs(args) {
            Ok(Command::Architect(architect_args)) => architect_args,
            Ok(_) => panic!("{args:?}: not an Architect run"),
            Err(error) => panic!("{args:?}: {error:#}"),
        }
    }

    /// The error `args` are rejected with.
    fn rejection(args: &[&str]) -> String {
        match parse_strs(args) {
            Ok(_) => panic!("{args:?}: not rejected"),
            Err(error) => format!("{error:#}"),
        }
    }

    #[test]
    fn architect_takes_plan_only_with_or_without_a_focus_on_either_side_of_it() {
        let focus = || Some("the Spec run".to_string());
        for (args, expected) in [
            (vec!["architect", "--plan-only"], None),
            (vec!["architect", "the Spec run", "--plan-only"], focus()),
            (vec!["architect", "--plan-only", "the Spec run"], focus()),
        ] {
            let architect_args = architect_args(&args);
            assert_eq!(architect_args.focus, expected, "{args:?}");
            assert!(architect_args.plan_only, "{args:?}");
        }
    }

    #[test]
    fn architect_without_plan_only_dispatches_its_plan_with_or_without_a_focus() {
        for (args, focus) in [
            (vec!["architect"], None),
            (
                vec!["architect", "the Spec run"],
                Some("the Spec run".to_string()),
            ),
        ] {
            let architect_args = architect_args(&args);
            assert_eq!(architect_args.focus, focus, "{args:?}");
            assert!(!architect_args.plan_only, "{args:?}");
            assert_eq!(architect_args.flags, Flags::default(), "{args:?}");
        }
    }

    #[test]
    fn architect_takes_the_merge_and_parallel_flags_for_the_run_it_dispatches() {
        let two = NonZeroUsize::new(2);
        for (args, goal, parallel) in [
            (vec!["architect", "merge"], Some(Goal::Merged), None),
            (vec!["architect", "--merge"], Some(Goal::Merged), None),
            (
                vec!["architect", "no-merge"],
                Some(Goal::ReadyForReview),
                None,
            ),
            (
                vec!["architect", "--no-merge"],
                Some(Goal::ReadyForReview),
                None,
            ),
            (vec!["architect", "parallel", "2"], None, two),
            (
                vec!["architect", "--parallel", "2", "the Spec run", "merge"],
                Some(Goal::Merged),
                two,
            ),
        ] {
            assert_eq!(
                architect_args(&args).flags,
                Flags {
                    goal,
                    parallel,
                    ..Flags::default()
                },
                "{args:?}"
            );
        }
        let args = ["architect", "--parallel", "2", "the Spec run", "merge"];
        assert_eq!(architect_args(&args).focus.as_deref(), Some("the Spec run"));
    }

    #[test]
    fn architect_takes_the_base_fix_flags_for_the_run_it_dispatches_and_never_as_the_focus() {
        for (args, base_fix) in [
            (vec!["architect"], None),
            (vec!["architect", "base-fix"], Some(BaseFixAsk::Allow)),
            (vec!["architect", "--base-fix"], Some(BaseFixAsk::Allow)),
            (vec!["architect", "no-base-fix"], Some(BaseFixAsk::Forbid)),
            (
                vec!["architect", "the Spec run", "--no-base-fix", "merge"],
                Some(BaseFixAsk::Forbid),
            ),
        ] {
            let architect_args = architect_args(&args);
            assert_eq!(architect_args.flags.base_fix, base_fix, "{args:?}");
            let focus = args.contains(&"the Spec run").then_some("the Spec run");
            assert_eq!(architect_args.focus.as_deref(), focus, "{args:?}");
        }
    }

    #[test]
    fn architect_takes_the_email_flags_with_or_without_plan_only_and_never_as_the_focus() {
        let bare = || Some(NotificationAsk::Send(None));
        let to_me = || Some(NotificationAsk::Send(Some("me@example.com".to_string())));
        let focus = || Some("the Spec run".to_string());
        for (args, email, focus) in [
            (vec!["architect"], None, None),
            (vec!["architect", "email"], bare(), None),
            (vec!["architect", "--email", "--plan-only"], bare(), None),
            (vec!["architect", "email", "the Spec run"], bare(), focus()),
            (vec!["architect", "email", "merge"], bare(), None),
            (vec!["architect", "email", "me@example.com"], to_me(), None),
            (
                vec!["architect", "the Spec run", "--email", "me@example.com"],
                to_me(),
                focus(),
            ),
            (
                vec!["architect", "--plan-only", "no-email"],
                Some(NotificationAsk::Skip),
                None,
            ),
            (
                vec!["architect", "email-unless-merged", "the Spec run"],
                Some(NotificationAsk::SendUnlessMerged(None)),
                focus(),
            ),
            (
                vec![
                    "architect",
                    "--plan-only",
                    "--email-unless-merged",
                    "me@example.com",
                ],
                Some(NotificationAsk::SendUnlessMerged(Some(
                    "me@example.com".to_string(),
                ))),
                None,
            ),
            (
                vec!["architect", "--no-email", "the Spec run"],
                Some(NotificationAsk::Skip),
                focus(),
            ),
        ] {
            let architect_args = architect_args(&args);
            assert_eq!(architect_args.flags.email, email, "{args:?}");
            assert_eq!(architect_args.focus, focus, "{args:?}");
        }
    }

    #[test]
    fn architect_rejects_contradictory_and_repeated_email_flags() {
        for (args, error) in [
            (
                vec!["architect", "email", "--no-email"],
                "email, email-unless-merged and no-email can't be used together",
            ),
            (
                vec!["architect", "no-email", "--plan-only", "--email"],
                "email, email-unless-merged and no-email can't be used together",
            ),
            (
                vec!["architect", "--email", "me@example.com", "email"],
                "repeated argument: email",
            ),
            (
                vec!["architect", "email", "email-unless-merged"],
                "email, email-unless-merged and no-email can't be used together",
            ),
            (
                vec!["architect", "--email-unless-merged", "no-email"],
                "email, email-unless-merged and no-email can't be used together",
            ),
            (
                vec!["architect", "email-unless-merged", "--email-unless-merged"],
                "repeated argument: --email-unless-merged",
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn architect_rejects_contradictory_repeated_and_malformed_dispatch_flags() {
        for (args, error) in [
            (
                vec!["architect", "merge", "--no-merge"],
                "merge and no-merge can't be used together",
            ),
            (
                vec!["architect", "no-merge", "the Spec run", "merge"],
                "merge and no-merge can't be used together",
            ),
            (
                vec!["architect", "merge", "--merge"],
                "repeated argument: --merge",
            ),
            (
                vec!["architect", "parallel", "2", "parallel", "3"],
                "repeated argument: parallel",
            ),
            (
                vec!["architect", "base-fix", "--no-base-fix"],
                "base-fix and no-base-fix can't be used together",
            ),
            (
                vec!["architect", "no-base-fix", "the Spec run", "base-fix"],
                "base-fix and no-base-fix can't be used together",
            ),
            (
                vec!["architect", "base-fix", "--base-fix"],
                "repeated argument: --base-fix",
            ),
            (
                vec!["architect", "parallel"],
                "parallel must be followed by a whole number from 1 up",
            ),
            (
                vec!["architect", "parallel", "the Spec run"],
                "parallel must be followed by a whole number from 1 up, not the Spec run",
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn architect_rejects_the_dispatch_flags_with_plan_only_which_dispatches_nothing() {
        for args in [
            vec!["architect", "--plan-only", "merge"],
            vec!["architect", "--no-merge", "--plan-only"],
            vec!["architect", "the Spec run", "parallel", "2", "--plan-only"],
            vec!["architect", "--plan-only", "base-fix"],
            vec!["architect", "--no-base-fix", "--plan-only"],
        ] {
            assert_eq!(
                rejection(&args),
                "merge, no-merge, parallel, base-fix, no-base-fix, harness, model and effort \
                 can't be used with --plan-only: it dispatches no run for them to apply to",
                "{args:?}"
            );
        }
    }

    #[test]
    fn architect_takes_base_and_the_branch_after_it_before_or_after_the_focus_and_other_flags() {
        let focus = || Some("the Spec run".to_string());
        for (args, focus) in [
            (vec!["architect", "base", "develop"], None),
            (vec!["architect", "--base", "develop"], None),
            (
                vec!["architect", "base", "develop", "the Spec run"],
                focus(),
            ),
            (
                vec!["architect", "the Spec run", "merge", "--base", "develop"],
                focus(),
            ),
            (
                vec!["architect", "email", "base", "develop", "parallel", "2"],
                None,
            ),
        ] {
            let architect_args = architect_args(&args);
            assert_eq!(architect_args.base.as_deref(), Some("develop"), "{args:?}");
            assert_eq!(architect_args.focus, focus, "{args:?}");
        }
        assert_eq!(architect_args(&["architect", "the Spec run"]).base, None);
    }

    #[test]
    fn architect_takes_base_with_plan_only() {
        for args in [
            ["architect", "base", "develop", "--plan-only"],
            ["architect", "--plan-only", "--base", "develop"],
        ] {
            let architect_args = architect_args(&args);
            assert_eq!(architect_args.base.as_deref(), Some("develop"), "{args:?}");
            assert!(architect_args.plan_only, "{args:?}");
        }
    }

    #[test]
    fn architect_rejects_base_without_a_branch_and_base_given_twice() {
        for (args, error) in [
            (
                vec!["architect", "base"],
                "base must be followed by a branch",
            ),
            (
                vec!["architect", "the Spec run", "--base"],
                "--base must be followed by a branch",
            ),
            (
                vec!["architect", "base", "--plan-only"],
                "base must be followed by a branch, not --plan-only",
            ),
            (
                vec!["architect", "base", " "],
                "base must be followed by a branch",
            ),
            (
                vec!["architect", "base", "develop", "base", "main"],
                "repeated argument: base",
            ),
            (
                vec![
                    "architect",
                    "base",
                    "develop",
                    "--plan-only",
                    "--base",
                    "develop",
                ],
                "repeated argument: --base",
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn base_is_not_a_flag_of_a_run() {
        for (args, error) in [
            (
                vec![URL, "base", "develop"],
                "unexpected argument after the Issue URL: base",
            ),
            (
                vec!["--base", "develop", URL],
                "not a GitHub issue URL: --base",
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn architect_rejects_stray_arguments() {
        for (args, error) in [
            (
                vec!["architect", "the Spec run", "the Run", "--plan-only"],
                "unexpected argument after the focus: the Run",
            ),
            (
                vec!["architect", "--plan-only", "--plan-only"],
                "repeated argument: --plan-only",
            ),
            (
                vec!["architect", "--verbose", "--plan-only"],
                "unexpected argument after architect: --verbose",
            ),
            (vec!["architect", " ", "--plan-only"], "the focus is empty"),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn architect_is_a_command_only_as_the_first_argument() {
        for (args, error) in [
            (
                vec![URL, "architect"],
                "unexpected argument after the Issue URL: architect",
            ),
            (
                vec!["merge", "architect", "--plan-only"],
                "not a GitHub issue URL: architect",
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    /// The Pickup run `args` parse to.
    fn pickup_args(args: &[&str]) -> PassArgs {
        match parse_strs(args) {
            Ok(Command::Pickup(pickup_args)) => pickup_args,
            Ok(_) => panic!("{args:?}: not a Pickup run"),
            Err(error) => panic!("{args:?}: {error:#}"),
        }
    }

    #[test]
    fn pickup_takes_each_of_its_flags_with_or_without_dashes_in_any_order() {
        let none = PassArgs {
            skip_authors: Default::default(),
            base: None,
            flags: Flags::default(),
            order: None,
        };
        assert_eq!(pickup_args(&["pickup"]), none);
        let all = PassArgs {
            skip_authors: Default::default(),
            base: Some("develop".to_string()),
            flags: Flags {
                trust_authors: vec![],
                security_fix: None,
                security_close: None,
                security_review: None,
                goal: Some(Goal::Merged),
                self_merge_check: None,
                email: Some(NotificationAsk::Send(Some("me@example.com".to_string()))),
                parallel: NonZeroUsize::new(2),
                base_fix: Some(BaseFixAsk::Allow),
                harness: harness::Asked {
                    harness: Some(Harness::Codex),
                    model_and_effort: ModelAndEffort {
                        model: Some("gpt-6.1-sol".to_string()),
                        effort: Some("max".to_string()),
                    },
                },
            },
            order: None,
        };
        for args in [
            vec![
                "pickup",
                "merge",
                "parallel",
                "2",
                "harness",
                "codex",
                "base-fix",
                "email",
                "me@example.com",
                "model",
                "gpt-6.1-sol",
                "base",
                "develop",
                "effort",
                "max",
            ],
            vec![
                "pickup",
                "--effort",
                "max",
                "--base",
                "develop",
                "--model",
                "gpt-6.1-sol",
                "--email",
                "me@example.com",
                "--base-fix",
                "--harness",
                "codex",
                "--parallel",
                "2",
                "--merge",
            ],
        ] {
            assert_eq!(pickup_args(&args), all, "{args:?}");
        }
        let cautious = PassArgs {
            skip_authors: Default::default(),
            base: None,
            flags: Flags {
                trust_authors: vec![],
                security_fix: None,
                security_close: None,
                security_review: None,
                goal: Some(Goal::ReadyForReview),
                self_merge_check: None,
                email: Some(NotificationAsk::Skip),
                parallel: None,
                base_fix: Some(BaseFixAsk::Forbid),
                harness: harness::Asked::default(),
            },
            order: None,
        };
        for args in [
            ["pickup", "no-merge", "no-base-fix", "no-email"],
            ["pickup", "--no-email", "--no-merge", "--no-base-fix"],
        ] {
            assert_eq!(pickup_args(&args), cautious, "{args:?}");
        }
        let bare_email = pickup_args(&["pickup", "email", "merge"]);
        assert_eq!(bare_email.flags.email, Some(NotificationAsk::Send(None)));
        assert_eq!(bare_email.flags.goal, Some(Goal::Merged));
    }

    #[test]
    fn pickup_takes_an_order_word_with_or_without_dashes() {
        for (word, expected) in [
            ("lowest-first", PickupOrder::LowestFirst),
            ("--lowest-first", PickupOrder::LowestFirst),
            ("highest-first", PickupOrder::HighestFirst),
            ("--highest-first", PickupOrder::HighestFirst),
        ] {
            assert_eq!(
                pickup_args(&["pickup", word]).order,
                Some(expected),
                "{word}"
            );
        }
        assert_eq!(pickup_args(&["pickup"]).order, None);
        assert_eq!(
            pickup_args(&["pickup", "highest-first", "merge"]).order,
            Some(PickupOrder::HighestFirst)
        );
    }

    #[test]
    fn pickup_rejects_repeated_and_contradictory_order_words() {
        for (args, error) in [
            (
                vec!["pickup", "highest-first", "lowest-first"],
                "lowest-first and highest-first can't be used together",
            ),
            (
                vec!["pickup", "lowest-first", "--lowest-first"],
                "repeated argument: --lowest-first",
            ),
            (
                vec!["pickup", "highest-first", "highest-first"],
                "repeated argument: highest-first",
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn order_words_are_rejected_after_secure_and_an_issue_url() {
        for (args, error) in [
            (
                vec!["secure", "highest-first"],
                "unexpected argument after secure: highest-first",
            ),
            (
                vec!["secure", "--lowest-first"],
                "unexpected argument after secure: --lowest-first",
            ),
            (
                vec![URL, "highest-first"],
                "unexpected argument after the Issue URL: highest-first",
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn pickup_rejects_a_focus_plan_only_an_issue_url_and_any_other_argument() {
        for (args, error) in [
            (
                vec!["pickup", "the Spec run"],
                "unexpected argument after pickup: the Spec run",
            ),
            (
                vec!["pickup", "merge", "--plan-only"],
                "unexpected argument after pickup: --plan-only",
            ),
            (
                vec!["pickup", URL],
                "unexpected argument after pickup: https://github.com/acme/widgets/issues/7",
            ),
            (
                vec!["pickup", "--verbose"],
                "unexpected argument after pickup: --verbose",
            ),
            (
                vec!["pickup", "--spec-branch", "issue-7"],
                "unexpected argument after pickup: --spec-branch",
            ),
            (
                vec!["pickup", "pickup"],
                "unexpected argument after pickup: pickup",
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn pickup_rejects_repeated_contradictory_and_malformed_flags() {
        for (args, error) in [
            (
                vec!["pickup", "merge", "--no-merge"],
                "merge and no-merge can't be used together",
            ),
            (
                vec!["pickup", "no-merge", "no-merge"],
                "repeated argument: no-merge",
            ),
            (
                vec!["pickup", "base-fix", "no-base-fix"],
                "base-fix and no-base-fix can't be used together",
            ),
            (
                vec!["pickup", "--base-fix", "base-fix"],
                "repeated argument: base-fix",
            ),
            (
                vec!["pickup", "no-email", "email", "me@example.com"],
                "email, email-unless-merged and no-email can't be used together",
            ),
            (
                vec!["pickup", "email", "--email"],
                "repeated argument: --email",
            ),
            (
                vec!["pickup", "parallel", "2", "parallel", "3"],
                "repeated argument: parallel",
            ),
            (
                vec!["pickup", "parallel"],
                "parallel must be followed by a whole number from 1 up",
            ),
            (
                vec!["pickup", "parallel", "merge"],
                "parallel must be followed by a whole number from 1 up, not merge",
            ),
            (vec!["pickup", "base"], "base must be followed by a branch"),
            (
                vec!["pickup", "--base", "--merge"],
                "--base must be followed by a branch, not --merge",
            ),
            (
                vec!["pickup", "base", "develop", "base", "main"],
                "repeated argument: base",
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn pickup_is_a_command_only_as_the_first_argument() {
        for (args, error) in [
            (
                vec![URL, "pickup"],
                "unexpected argument after the Issue URL: pickup",
            ),
            (vec!["merge", "pickup"], "not a GitHub issue URL: pickup"),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }

    #[test]
    fn a_bare_flag_asks_for_email_to_and_an_address_after_the_flag_is_the_one_asked_for() {
        let to_flag_address = || NotificationAsk::Send(Some("flag@example.com".to_string()));
        for (args, asked) in [
            (vec![URL, "--email"], NotificationAsk::Send(None)),
            (vec![URL, "email"], NotificationAsk::Send(None)),
            (vec![URL, "--email", "flag@example.com"], to_flag_address()),
            (vec![URL, "email", "flag@example.com"], to_flag_address()),
            (vec!["--email", "flag@example.com", URL], to_flag_address()),
        ] {
            let run_args = run_args(&args);
            assert_eq!(run_args.flags.email, Some(asked), "{args:?}");
            assert_eq!(
                run_args.issue,
                IssueInput::Url(IssueUrl::parse(URL).unwrap()),
                "{args:?}"
            );
        }
    }

    #[test]
    fn the_flag_goes_anywhere_around_a_merge_goal_and_never_takes_the_issue_url() {
        let bare = || NotificationAsk::Send(None);
        let to_me = || NotificationAsk::Send(Some("me@example.com".to_string()));
        for (args, asked, goal) in [
            (vec!["--email", URL], bare(), None),
            (vec!["email", URL, "merge"], bare(), Some(Goal::Merged)),
            (vec!["merge", "--email", URL], bare(), Some(Goal::Merged)),
            (
                vec!["--email", "me@example.com", URL, "merge"],
                to_me(),
                Some(Goal::Merged),
            ),
            (vec![URL, "merge", "email"], bare(), Some(Goal::Merged)),
            (vec![URL, "--email", "merge"], bare(), Some(Goal::Merged)),
        ] {
            let run_args = run_args(&args);
            assert_eq!(
                run_args.issue,
                IssueInput::Url(IssueUrl::parse(URL).unwrap()),
                "{args:?}"
            );
            assert_eq!(run_args.flags.email, Some(asked), "{args:?}");
            assert_eq!(run_args.flags.goal, goal, "{args:?}");
        }
    }

    #[test]
    fn no_email_asks_for_no_notification_with_or_without_dashes() {
        for flag in ["no-email", "--no-email"] {
            assert_eq!(
                run_args(&[flag, URL]).flags.email,
                Some(NotificationAsk::Skip),
                "{flag}"
            );
        }
    }

    #[test]
    fn parallel_takes_the_number_after_it_with_or_without_dashes() {
        for flag in ["parallel", "--parallel"] {
            for args in [[flag, "1", URL], [URL, flag, "1"]] {
                assert_eq!(
                    run_args(&args).flags.parallel,
                    NonZeroUsize::new(1),
                    "{args:?}"
                );
            }
        }
    }

    #[test]
    fn harness_model_and_effort_take_the_word_after_them_on_a_run_an_architect_run_and_a_pickup_run()
     {
        let asked = |harness, model: Option<&str>, effort: Option<&str>| harness::Asked {
            harness,
            model_and_effort: ModelAndEffort {
                model: model.map(str::to_string),
                effort: effort.map(str::to_string),
            },
        };
        for (args, expected) in [
            (
                vec!["harness", "claude", URL],
                asked(Some(Harness::Claude), None, None),
            ),
            (
                vec![URL, "--model", "claude-opus-5-5", "merge", "effort", "high"],
                asked(None, Some("claude-opus-5-5"), Some("high")),
            ),
            (
                vec!["effort", "max", URL, "--harness", "codex"],
                asked(Some(Harness::Codex), None, Some("max")),
            ),
        ] {
            assert_eq!(run_args(&args).flags.harness, expected, "{args:?}");
        }
        let architect = architect_args(&[
            "architect",
            "the Spec run",
            "model",
            "opus",
            "harness",
            "claude",
        ]);
        assert_eq!(
            architect.flags.harness,
            asked(Some(Harness::Claude), Some("opus"), None)
        );
        assert_eq!(architect.focus.as_deref(), Some("the Spec run"));
        assert_eq!(
            pickup_args(&["pickup", "--effort", "low"]).flags.harness,
            asked(None, None, Some("low"))
        );
    }

    #[test]
    fn harness_model_and_effort_are_rejected_twice_without_a_value_or_with_plan_only() {
        let plan_only = "merge, no-merge, parallel, base-fix, no-base-fix, harness, model and \
                         effort can't be used with --plan-only: it dispatches no run for them \
                         to apply to";
        for (args, error) in [
            (
                vec![URL, "harness"],
                "harness must be followed by claude or codex or agy or grok or muse or opencode or kimi",
            ),
            (
                vec![URL, "harness", "gemini"],
                "harness must be followed by claude or codex or agy or grok or muse or opencode or kimi, not gemini",
            ),
            (
                vec!["--harness", "claude", URL, "harness", "codex"],
                "repeated argument: harness",
            ),
            (vec![URL, "model"], "model must be followed by a model"),
            (
                vec![URL, "--model", "--merge"],
                "--model must be followed by a model, not --merge",
            ),
            (
                vec!["model", "opus", URL, "model", "sonnet"],
                "repeated argument: model",
            ),
            (
                vec![URL, "effort"],
                "effort must be followed by an effort level",
            ),
            (
                vec!["pickup", "effort", "max", "--effort", "low"],
                "repeated argument: --effort",
            ),
            (
                vec!["architect", "--plan-only", "harness", "claude"],
                plan_only,
            ),
            (vec!["architect", "model", "opus", "--plan-only"], plan_only),
            (
                vec!["architect", "--plan-only", "--effort", "max"],
                plan_only,
            ),
        ] {
            assert_eq!(rejection(&args), error, "{args:?}");
        }
    }
}
