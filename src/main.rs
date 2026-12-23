#[cfg(not(target_os = "linux"))]
compile_error!(
    "thirdshift supports Linux only. On macOS, run it inside an Ubuntu 24.04 Linux VM (such as Lima). On Windows, use WSL2."
);

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod architect;
#[cfg(target_os = "linux")]
mod args;
#[cfg(target_os = "linux")]
mod asks;
#[cfg(target_os = "linux")]
mod base_fix;
#[cfg(target_os = "linux")]
mod branch;
#[cfg(target_os = "linux")]
mod child_run;
#[cfg(target_os = "linux")]
mod ci;
#[cfg(target_os = "linux")]
mod claim;
#[cfg(target_os = "linux")]
mod command;
#[cfg(target_os = "linux")]
mod command_limit;
#[cfg(target_os = "linux")]
mod config;
#[cfg(target_os = "linux")]
mod connection;
#[cfg(target_os = "linux")]
mod console;
#[cfg(target_os = "linux")]
mod cronjobs;
#[cfg(target_os = "linux")]
mod delivery;
#[cfg(target_os = "linux")]
mod email;
#[cfg(target_os = "linux")]
mod evals;
#[cfg(target_os = "linux")]
mod failed_run;
#[cfg(target_os = "linux")]
mod fix;
#[cfg(target_os = "linux")]
mod git;
#[cfg(target_os = "linux")]
mod github;
#[cfg(target_os = "linux")]
mod harness;
#[cfg(target_os = "linux")]
mod host;
#[cfg(target_os = "linux")]
mod host_work;
#[cfg(target_os = "linux")]
mod implement;
#[cfg(target_os = "linux")]
mod interrupt;
#[cfg(target_os = "linux")]
mod issue;
#[cfg(target_os = "linux")]
mod issue_route;
#[cfg(target_os = "linux")]
mod labels;
#[cfg(target_os = "linux")]
mod launch;
#[cfg(target_os = "linux")]
mod launch_directories;
#[cfg(target_os = "linux")]
mod local_time;
#[cfg(target_os = "linux")]
mod logs;
#[cfg(target_os = "linux")]
mod merge_label;
#[cfg(target_os = "linux")]
mod notification;
#[cfg(target_os = "linux")]
mod otlp_jsonl;
#[cfg(target_os = "linux")]
mod pass;
#[cfg(target_os = "linux")]
mod pickup;
#[cfg(target_os = "linux")]
mod plan_usage;
#[cfg(target_os = "linux")]
mod poll;
#[cfg(target_os = "linux")]
mod process;
#[cfg(target_os = "linux")]
mod processes;
#[cfg(target_os = "linux")]
mod progress;
#[cfg(target_os = "linux")]
mod prompt;
#[cfg(test)]
#[cfg(target_os = "linux")]
mod prompts_page;
#[cfg(target_os = "linux")]
mod proxy;
#[cfg(target_os = "linux")]
mod pull_request;
#[cfg(target_os = "linux")]
mod ready;
#[cfg(target_os = "linux")]
mod recovery;
#[cfg(target_os = "linux")]
mod release;
#[cfg(target_os = "linux")]
mod resend_key;
#[cfg(target_os = "linux")]
mod reservation;
#[cfg(target_os = "linux")]
mod resources;
#[cfg(target_os = "linux")]
mod review;
#[cfg(target_os = "linux")]
mod run;
#[cfg(target_os = "linux")]
mod run_ending;
#[cfg(target_os = "linux")]
mod sandbox;
#[cfg(target_os = "linux")]
mod scope;
#[cfg(target_os = "linux")]
mod scoring;
#[cfg(target_os = "linux")]
mod scratch;
#[cfg(target_os = "linux")]
mod security;
#[cfg(target_os = "linux")]
mod self_merge_check;
#[cfg(target_os = "linux")]
mod session;
#[cfg(target_os = "linux")]
mod setup;
#[cfg(target_os = "linux")]
mod skill;
#[cfg(target_os = "linux")]
mod skills;
#[cfg(target_os = "linux")]
mod skip_authors;
#[cfg(target_os = "linux")]
mod spec_run;
#[cfg(target_os = "linux")]
mod steward;
#[cfg(target_os = "linux")]
mod terminal;
#[cfg(test)]
#[cfg(target_os = "linux")]
mod test_support;
#[cfg(target_os = "linux")]
mod triage;
#[cfg(target_os = "linux")]
mod trial;
#[cfg(target_os = "linux")]
mod trust;
#[cfg(target_os = "linux")]
mod update;
// The Experiment runner will consume this independently tested module.
#[allow(dead_code)]
#[cfg(target_os = "linux")]
mod verdict;
#[cfg(target_os = "linux")]
mod worktree;

#[cfg(target_os = "linux")]
use std::process::ExitCode;

#[cfg(target_os = "linux")]
use architect::Outcome;
#[cfg(target_os = "linux")]
use args::{ArchitectArgs, Command, PassArgs, RunArgs};
#[cfg(target_os = "linux")]
use asks::Asks;
#[cfg(target_os = "linux")]
use command::{Ending, failure};
#[cfg(target_os = "linux")]
use config::UserConfig;
#[cfg(target_os = "linux")]
use logs::Begin;
#[cfg(target_os = "linux")]
use notification::About;
#[cfg(target_os = "linux")]
use pickup::Took;
#[cfg(target_os = "linux")]
use run::StartedBy;

#[cfg(target_os = "linux")]
const HELP: &str = "\
usage: thirdshift <Issue URL> [--trust-author <login>] Run the factory on the issue
       thirdshift <number>                            Resolve the issue from origin and run
       thirdshift merge <number> or thirdshift merge <Issue URL>  Run, then merge the pull request
       thirdshift --email <Issue URL>                 Run, then email the outcome
       thirdshift architect [<focus>]                 Review architecture, publish a plan and run it
       thirdshift architect [<focus>] --plan-only     Publish a plan and stop
       thirdshift architect base <branch> [<focus>]   Use <branch> as the Base branch
       thirdshift pickup [lowest-first|highest-first] Take the Ready issue at that end of the issue numbers (default lowest-first)
       thirdshift pickup base <branch> [skip-author <login>] [trust-author <login>]  Use <branch>; repeat to exclude or trust authors for the Pass
       thirdshift secure                              Audit and record findings privately
       thirdshift secure base <branch>                Use <branch> as the Base branch
       thirdshift review <PR URL> | --author <login> [merge | no-merge]  Review and fix one PR; --recommend-only posts findings
       thirdshift fix [<PR URL or number>]           Repair a PR or run a Fix Pass with optional behind <n> and merge-base-fix (Pass-only merge-base-fix: Self-merge new Base CI repairs)
       thirdshift triage [<Issue URL or number> | --file <path>] [base <branch>]  Triage an issue, Report or backlog Pass (--recommend-only, --trust-author <login> for issues)
       thirdshift release [<version> | --major | --minor | --patch] [--with-experiment] [--review]  Release or resume green shipped changes; no version runs a Pass
       thirdshift skill <skill> [issue <issue>]        Run one skill and print its final message
       thirdshift process [list] | processes       List Processes, marking Built-in processes (experimental)
       thirdshift process show <name>              Print a Process file exactly (experimental)
       thirdshift process <name> [issue <issue>]   Run a Custom process; pull-request <PR URL> selects a pull request (experimental)
       thirdshift process check <name> [issue <issue>]  Print Step choices and startup results; also accepts pull-request <PR URL> (experimental)
       thirdshift score                               Sample merged factory work and propose Bug origins
       thirdshift scores [<pull request>] [--mine] [--json]  Show Scores; --mine enters yours
       thirdshift bug-origins [<issue>] [--json]       Show origins; --confirm / --correct <pr> / --none settles one
       thirdshift email-test [<address>]              Send a test email through Resend
       thirdshift setup                               Choose defaults and write the User config
       thirdshift evals <action>                      Manage Eval data and Arms, including import-replays and check-runner; see the manual
       thirdshift experiment [<candidate> | --candidate-runner <name-or-file.toml>] [--baseline-runner <name-or-file.toml>] [options]  Compare Arms; Custom runners require --suite on process suites; --no-wait skips the host wait; --release uses the last tag
       thirdshift experiments [<id>] [--json]        List Experiments or show one; --name renames, --record-difficulty records A/A Difficulty, --leak decides Session evidence hits, --pair reads a pair blind and records your calls
       thirdshift recheck <id> <trial>|--pending|--batch ...  Review or record Score rechecks; see the manual
       thirdshift status [--all] [--group <group>]... [--json] [--machine <name> | --local]  List Fleet or local Commands and named Experiment waits, also shown in the Console
       thirdshift cronjobs [--fleet] [--json] | launch-directories [--json] | steward --check [--json]  List schedules, Launch directories, or a steward tick's fleet facts without changing anything; steward [harness <name>] [model <model>] [effort <level>] runs one read-only steward tick
       thirdshift resources [--json] | plan-usage [[--fleet | --machine <name> | --local] [--json] | --clear [<harness>] [--json] | --push [<destination>]]  Show host limits, or subscription Plan usage across the Fleet; --clear forgets this machine's cooldowns, --push reports them
       thirdshift start <owner/repo> <issue> [options] [--machine <name>]  Start detached work on a known repository
       thirdshift config [<key> [<value>]] [--json] [--machine <name>]  Read or change User config
       thirdshift trusted-apps [list | remove <login>]  List or forget GitHub Apps remembered on this hostname
       thirdshift console [--no-sign-in]              Serve this machine's Console on localhost
       thirdshift console install [--output <file>]   Print, or save, a service and proxy install script for sudo
       thirdshift console password [--email <address>]  Set a Console password privately
       thirdshift console sign-out [--email <address>] [--json]  End an account's sessions
       thirdshift console log [--json]                Read this machine's Console log
       thirdshift console token <create|list|revoke> ... | fleet <add|list|remove> ... | report <add|list|remove> ... | scopes ...  Manage tokens, Fleet, report destinations or address scopes; CLI-only
       thirdshift console whoami [--json] | openapi   Identify caller or print the API's OpenAPI description
       thirdshift console theme <name|list|import|export> ...  Choose, list, import or export Console Themes
       thirdshift console sections [--hide <section>] [--show <section>] [--json]  Choose visible sections
       thirdshift console other-accounts [none|readable|name,name] [--json]  Show or set local account visibility
       thirdshift show <command> [--spans | --span <id>] [--json] [--machine <name>]  Show a Command, its tree or a span
       thirdshift metrics [<command>] [--fleet | --machine <name> | --push [<destination>]] [--window <7d|30d|12w|all>] [<filters>] [--json]  Show Run metrics here or across the Fleet; --push sends them to a report destination
       thirdshift stop <command> [--machine <name>] [--requeue] [--json]  Stop a live Command and wait for cleanup
       thirdshift dismiss <command> [--machine <name>] [--undo] [--json]  Dismiss an Inbox row, or take it back
       thirdshift logs [--command <id>] [--json]      List this machine's logs
       thirdshift logs --file <id> [--follow | --json]  Read a log
       thirdshift logs <command> [--session <kind>] [--tail] [--follow | --json] [--machine <name>]  Read a log; --tail reads its last 4 KiB; remote reads return JSON; --export <dir> writes its whole Trace
       thirdshift update [--check] [--json] [--machine <name>]  Update, or check the latest version
       thirdshift version                             Print the version
       thirdshift help                                Print this reference
Start from the issue's clone. The Base branch is the branch checked out; positive issue numbers use origin, even in nested directories.
An issue with sub-issues starts a Spec run: its Tickets merge into a Spec branch; merge on a Spec merges the Spec PR. <focus> is one quoted free-text argument.
Shared options (before or after the Issue URL or number, or after a Pass command; -- prefixes accepted, once each, without opposites):
  merge / no-merge                    Merge / leave for review (self-merge-check / no-self-merge-check: require / skip the configured check)
  email [<address>] / no-email        Send a Run notification / skip it (email-unless-merged [<address>]: unless merged)
  base-fix / no-base-fix              Allow / forbid fixing inherited CI failures
  parallel <n>                       Run up to <n> Tickets at once (Spec runs; default 3)
  harness <name>, model <name>, effort <level>  Choose Harness (claude, codex, agy, grok, muse, opencode, kimi), Model and Effort
  security-review / no-security-review  Enable / disable a Ticket or Review run's Security review
  security-fix / no-security-fix     Allow / forbid fixing reproduced Security findings (security-close / no-security-close: closing after merge defaults on)
Pass commands (no supplied work): architect, pickup, secure, review --author <login>, fix, triage, release without version, process <name> without issue. All skip for a live Experiment on this OS account/host; targeted Commands run with a warning. base <branch>: architect/pickup/secure/fix/triage; author <login>: fix.
  --plan-only                        architect or a Custom process's architecture-review; publish and stop (architect: only base and email flags apply)
Defaults: ~/.thirdshift/config.toml; thirdshift setup writes every setting; commands override User config defaults. Full manual:
  https://thirdshift.app/docs/
";

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    child_run::name_this_process();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(result) = setup::sandbox::child(&args) {
        return result;
    }
    let _scratch = scratch::Guard;
    let RunArgs {
        issue,
        flags,
        given,
    } = match args::parse(&args) {
        Ok(Command::Help) => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("thirdshift {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(Command::FleetControl(command)) => return printed(command.run()),
        Ok(Command::Update { check, json }) => {
            return if check || json {
                printed(update::command(check, json))
            } else {
                outcome(update::update())
            };
        }
        Ok(Command::Setup) => return outcome(setup::setup()),
        Ok(Command::Score) => return score(),
        Ok(Command::BugOrigins(options)) => return printed(scoring::origins::execute(options)),
        Ok(Command::Scores {
            pull_request,
            mine,
            json,
        }) => {
            return printed(scoring::show(pull_request.as_deref(), mine, json));
        }
        // A finished check prints its report even when the runner fails it.
        Ok(Command::Evals(evals::Action::CheckRunner(request))) => {
            return match evals::check_runner::execute(&request) {
                Ok((report, ok)) => {
                    println!("{report}");
                    if ok {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                }
                Err(error) => failure(&error),
            };
        }
        Ok(Command::Evals(action)) => return printed(evals::execute(action)),
        Ok(Command::Experiment(options)) => {
            return match evals::experiment::run(*options) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::Experiments(args)) => return printed(evals::experiment::show(&args)),
        Ok(Command::Recheck(args)) => return printed(evals::experiment::recheck(&args)),
        Ok(Command::CronJobs { json, fleet }) => {
            return printed(if fleet {
                cronjobs::fleet::show(json)
            } else {
                cronjobs::show(json)
            });
        }
        Ok(Command::LaunchDirectories { json }) => return printed(launch_directories::show(json)),
        Ok(Command::Resources { json }) => return printed(resources::show(json)),
        Ok(Command::StewardCheck { json }) => return steward_check(json),
        Ok(Command::StewardTick { harness }) => return steward_tick(&harness),
        Ok(Command::PlanUsage(action)) => return printed(plan_usage::execute(action)),
        Ok(Command::TrustedApps(action)) => return printed(action.run()),
        Ok(Command::Config { key, value, json }) => {
            return printed(console::config(key.as_deref(), value.as_deref(), json));
        }
        Ok(Command::ConsoleInstall { output: None }) => {
            return match console::install() {
                Ok(script) => {
                    print!("{script}");
                    ExitCode::SUCCESS
                }
                Err(error) => failure(&error),
            };
        }
        Ok(Command::ConsoleInstall { output: Some(path) }) => {
            return outcome(console::install_to(std::path::Path::new(&path)));
        }
        Ok(Command::ConsolePassword(email)) => return outcome(console::password(email.as_deref())),
        Ok(Command::ConsoleTheme { name, json }) => {
            return printed(console::theme(name.as_deref(), json));
        }
        Ok(Command::ConsoleThemeImport(path)) => return printed(console::import_theme(&path)),
        Ok(Command::ConsoleOtherAccounts { value, json }) => {
            return printed(config::console::other_accounts(value.as_deref(), json));
        }
        Ok(Command::ConsoleThemeExport(name)) => return printed(console::export_theme(&name)),
        Ok(Command::ConsoleSections { hide, show, json }) => {
            return printed(console::sections(&hide, &show, json));
        }
        Ok(Command::ConsoleSignOut { email, json }) => {
            return match console::sign_out(email.as_deref(), json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::ConsoleLog { json }) => {
            return match console::print_log(json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::ConsoleToken(action)) => {
            return match console::tokens::run(action) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::ConsoleWhoami { json }) => return printed(console::whoami(json)),
        Ok(Command::ConsoleFleet(action)) => return printed(action.run()),
        Ok(Command::ConsoleReport(action)) => return printed(action.run()),
        Ok(Command::ConsoleScopes(command)) => return printed(command.run()),
        Ok(Command::ConsoleOpenApi) => return printed(console::openapi()),
        Ok(Command::Console { no_sign_in }) => {
            return match console::serve(no_sign_in) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::Stop {
            command,
            machine,
            requeue,
            json,
        }) => {
            if let Some(machine) = machine {
                return match console::fleet_actions::cli(
                    &machine,
                    &command,
                    console::fleet_actions::Action::Stop { requeue },
                    json,
                ) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => failure(&error),
                };
            }
            return match logs::stop::stop(&command, requeue, json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::Dismiss {
            command,
            machine,
            undo,
            json,
        }) => {
            if let Some(machine) = machine {
                return match console::fleet_actions::cli(
                    &machine,
                    &command,
                    console::fleet_actions::Action::Dismiss { undo },
                    json,
                ) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => failure(&error),
                };
            }
            return match logs::dismiss::dismiss(&command, undo, json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::Spans {
            command,
            span,
            json,
        }) => {
            return match logs::spans::show(&command, span.as_deref(), json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::Metrics(asked)) if asked.push => {
            return printed(console::report::push_by_hand(&asked));
        }
        Ok(Command::Metrics(asked)) => {
            return match logs::metrics::show(&asked) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::RemoteDetails { machine, route }) => {
            return printed(console::fleet::read::Remote::cli(&machine, &route));
        }
        Ok(Command::Show { command, json }) => {
            return match logs::status::inspect::show(&command, json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::Logs {
            command,
            session,
            follow,
            json,
            tail,
        }) => {
            return match logs::status::inspect::logs(
                &command,
                session.as_deref(),
                follow,
                json,
                tail,
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::LogsExport { command, directory }) => {
            return match logs::export::export(&command, &directory) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::LogsList { json, owner }) => {
            return match logs::catalog::show(json, owner.as_deref()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::LogFile { id, follow, json }) => {
            return match logs::catalog::print_file(&id, follow, json) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::Status {
            json,
            all,
            machine,
            local,
            groups,
        }) => {
            return match logs::status::show(json, all, machine.as_deref(), local, &groups) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failure(&error),
            };
        }
        Ok(Command::Release(args)) => return release(args),
        Ok(Command::Skill { name, issue }) => return printed(skill::run(&name, issue)),
        Ok(Command::Review(command)) => return printed(processes::review::run(command)),
        Ok(Command::Fix(command)) => return fix(command),
        Ok(Command::Process(action)) => {
            let verbatim = matches!(action, args::ProcessAction::Show(_));
            return match processes::execute(action) {
                Ok(text) if verbatim => {
                    print!("{text}");
                    ExitCode::SUCCESS
                }
                Ok(text) if text.is_empty() => ExitCode::SUCCESS,
                other => printed(other),
            };
        }
        Ok(Command::Trial(request)) => return printed(trial::run(&request)),
        Ok(Command::OomExec { program, args }) => match scope::oom_exec(&program, &args) {
            // Unreachable on success: `exec` replaces this process.
            Ok(()) => return ExitCode::SUCCESS,
            Err(error) => return failure(&error),
        },
        Ok(Command::EmailTest(to)) => {
            return outcome(
                UserConfig::load().and_then(|config| email::send_test(to, &config.email)),
            );
        }
        Ok(Command::Architect(architect_args)) => return architect(architect_args),
        Ok(Command::Triage(args)) => return triage(args),
        Ok(Command::Pickup(pickup_args)) => return pickup(pickup_args),
        Ok(Command::Secure(args)) => return secure(args),
        Ok(Command::Run(run_args)) => *run_args,
        Err(error) => return argument_error(format_args!("{error:#}")),
    };
    // A finding Step's child Ticket run carries this so its sessions stay
    // local even though the owning command is a Process, not a Security run.
    let _suppress_otlp = given
        .as_ref()
        .filter(|given| given.suppress_otlp)
        .map(|_| logs::SuppressOtlp::new());
    let issue = match launch::resolve_issue(issue) {
        Ok(issue) => issue,
        Err(error) => return failure(&error),
    };
    let begin = match &given {
        Some(given) => Begin::ChildRun(&given.stamp, given.command),
        None => Begin::Run(&issue),
    };
    let asks_of = |config: &UserConfig| match &given {
        Some(given) => Asks::of_child_run(&issue, given, config),
        None => Asks::of_run(&issue, &flags, config),
    };
    let ask = |config: &UserConfig| asks_of(config).notification;
    let (config, mut started) = match command::start_with_merge_check(
        begin,
        ask,
        About::Issue(&issue),
        given.is_none().then_some(&flags),
    ) {
        Ok(started) => started,
        Err(failure) => return failure,
    };
    let mut asks = asks_of(&config);
    let authors = config.implementation_authors(&issue.repo(), &flags.trust_authors);
    let security_fix_harness = flags.security_fix_harness(&config, flags.security_harness(&config));
    let started_by = given.as_ref().map_or(
        StartedBy::Command {
            authors: &authors,
            security_fix_harness: Some(&security_fix_harness),
        },
        |given| StartedBy::Child {
            kind: &given.kind,
            named_author: given.named_author.as_deref(),
        },
    );
    let process = given
        .as_ref()
        .and_then(|given| given.process.as_deref())
        .unwrap_or("ticket-run");
    let ended = run::run_process_to_end(&issue, &mut asks, started_by, process);
    started.built_with(&asks.harness);
    started.finish(Ending::Run(ended))
}

#[cfg(target_os = "linux")]
fn fix(args: args::FixArgs) -> ExitCode {
    let (config, mut started) = match command::start_with_merge_check(
        Begin::FixRun {
            pass: matches!(args.target, fix::Target::Pass { .. }),
        },
        |config| args.flags.notification(config),
        About::FixRun,
        Some(&args.flags),
    ) {
        Ok(started) => started,
        Err(failure) => return failure,
    };
    let mut harness = args.flags.harness(&config);
    let ended = fix::run(&args, &config, &mut harness, &mut started);
    started.built_with(&harness);
    started.finish(ended)
}

/// An Architect run: the Architecture review and its plan marked ready, then,
/// unless the command asked to stop at the plan, the plan dispatched as
/// `thirdshift <plan URL>` with the same flags would be, but on the Architect
/// run's Base branch, whatever the Launch directory has checked out. The
/// dispatched run's ending is the Architect run's, with the Base fix it took,
/// if any. One that stops at the plan, or whose review found no Strong
/// candidate and so published no plan to dispatch, puts the URL of the issue
/// it ended on on stdout: the plan, the idea issue the review filed, or the
/// issue that already covers its top recommendation. One whose review or
/// plan fails puts the cause and the session trace on stderr. One that is
/// skipped says why on stderr, and is no failure: at the Command limit, or
/// as another Architect run is still running, it puts nothing on stdout,
/// and as Architect plans are still open there, or Architect ideas wait for
/// triage there, the URL of each, or as it has a Ready issue, that issue's
/// URL. If asked, by the command or the User config, it sends one Run
/// notification, however it ended, short of being skipped; the run it
/// dispatched sends none of its own. The notification's checks are made
/// before any other work all the same, so a run that would be skipped fails
/// on them too. Its Command log, kept once it is past its skip checks, covers
/// that run too. The repository's Activity log records the skip, if it
/// differs from the last, or the start and end of its work. With
/// `activity.quiet_skips` set, a skipped run prints nothing at all.
#[cfg(target_os = "linux")]
fn architect(args: ArchitectArgs) -> ExitCode {
    let ask = |config: &UserConfig| args.flags.notification(config);
    let (config, mut started) = match command::start_with_merge_check(
        Begin::ArchitectRun,
        ask,
        About::ArchitectRun,
        Some(&args.flags),
    ) {
        Ok(started) => started,
        Err(failure) => return failure,
    };
    let mut harness = args.flags.harness(&config);
    let outcome = architect::run(
        args.focus.as_deref(),
        args.base.as_deref(),
        args.plan_only,
        &args.flags,
        &config,
        &mut harness,
    );
    started.built_with(&harness);
    started.finish(match outcome {
        Outcome::Skipped(skipped) => Ending::Skipped(skipped.into()),
        Outcome::Ran { review, dispatched } => Ending::Architect { review, dispatched },
    })
}

#[cfg(target_os = "linux")]
fn release(args: args::ReleaseArgs) -> ExitCode {
    if args.review && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return failure(&anyhow::anyhow!(
            "release --review requires a terminal on standard input"
        ));
    }
    if let Err(error) = release::outside_session() {
        return failure(&error);
    }
    let flags = asks::Flags {
        email: args.email,
        harness: args.harness,
        ..Default::default()
    };
    let (config, mut started) = match command::start(
        Begin::ReleaseRun {
            pass: args.version.is_none(),
        },
        |config| flags.notification(config),
        About::ReleaseRun,
    ) {
        Ok(started) => started,
        Err(failure) => return failure,
    };
    let mut harness = flags.harness(&config);
    started.built_with(&harness);
    match release::run(
        release::Request {
            version: args.version.as_deref(),
            bump: args.bump,
            with_experiment: args.with_experiment,
            review: args.review,
        },
        &mut harness,
    ) {
        Ok(None) => ExitCode::SUCCESS,
        result => started.finish(Ending::Release(result.map(Option::unwrap))),
    }
}

#[cfg(target_os = "linux")]
fn triage(args: args::TriageArgs) -> ExitCode {
    let input = match triage::Input::read(args.issue, args.file.as_deref()) {
        Ok(input) => input,
        Err(error) => return failure(&error),
    };
    if input.is_some() && !args.skip_authors.0.is_empty() {
        return argument_error(format_args!(
            "skip-author applies only to a Triage Pass, not an issue or Report"
        ));
    }
    if matches!(input, Some(triage::Input::Report(_))) && !args.trust_authors.is_empty() {
        return argument_error(format_args!(
            "trust-author applies only to an existing issue or a Triage Pass"
        ));
    }
    let flags = asks::Flags {
        email: args.email,
        harness: args.harness,
        ..Default::default()
    };
    let (config, mut started) = match command::start(
        Begin::TriageRun {
            pass: input.is_none(),
        },
        |config| flags.notification(config),
        About::TriageRun,
    ) {
        Ok(started) => started,
        Err(failure) => return failure,
    };
    let mut harness = flags.harness(&config);
    started.built_with(&harness);
    let repo = launch::repo().ok();
    let options = triage::Options {
        recommend_only: args.recommend_only,
        allow_ready_for_agent: args.allow_ready_for_agent || config.triage_allow_ready_for_agent,
        // Without an origin the run fails at once, before any session.
        read_machine: args.read_machine
            || repo
                .as_ref()
                .is_some_and(|repo| config.triage_reads_machine(repo)),
        read_token_files: &config.triage_read_token_files,
        authors: repo
            .as_ref()
            .map(|repo| config.triage_authors(repo, &args.trust_authors))
            .unwrap_or_default(),
    };
    let ending = match input {
        Some(input) => Ending::Triage(triage::run(
            &input,
            args.base.as_deref(),
            options,
            &mut harness,
        )),
        None => {
            match triage::run_pass(
                args.base.as_deref(),
                options,
                &flags,
                &config,
                &mut harness,
                &args.skip_authors,
            ) {
                Ok(triage::Outcome::Ran(ended)) => Ending::Triage(Ok(ended)),
                Ok(triage::Outcome::Skipped(skip)) => Ending::Skipped(skip),
                Err(failed) => Ending::Triage(Err(failed)),
            }
        }
    };
    started.finish(ending)
}

/// A Pickup run: the search for the Ready issue at its order's end of the
/// issue numbers in the Launch directory's repository, then that issue
/// dispatched as `thirdshift <Issue URL>` with the same flags would be, but
/// on the Pickup run's Base branch, whatever the Launch directory has
/// checked out. The dispatched run's ending
/// is the Pickup run's. One that is skipped, as when the repository is at the
/// User config's Failure limit, says why on stderr, puts nothing on stdout, and
/// is no failure. If asked, by the command or the User config, one that took
/// an issue sends one Run notification, naming the Pickup run and the kind
/// of run it dispatched, and that run sends none of its own; one that is skipped
/// sends none. The notification's checks are made before any other work all
/// the same, so a pass that would be skipped fails on them too. Its Command
/// log is kept once it has taken an issue, and covers the dispatched run.
/// The repository's Activity log records the skip, if it differs from the
/// last, or the start and end of its work. With `activity.quiet_skips` set, a
/// skipped pass prints nothing at all.
#[cfg(target_os = "linux")]
fn pickup(args: PassArgs) -> ExitCode {
    let ask = |config: &UserConfig| args.flags.notification(config);
    let (config, mut started) = match command::start_with_merge_check(
        Begin::PickupRun,
        ask,
        About::PickupRun,
        Some(&args.flags),
    ) {
        Ok(started) => started,
        Err(failure) => return failure,
    };
    let mut harness = args.flags.harness(&config);
    let order = args.order.unwrap_or(config.pickup_order);
    let took = pickup::run(
        args.base.as_deref(),
        &args.flags,
        &config,
        &mut harness,
        order,
        &args.skip_authors,
    );
    started.built_with(&harness);
    match took {
        Ok(pickup::Outcome::Took(Took {
            issue,
            is_spec,
            title,
            ended,
        })) => {
            started.took(&issue, title, is_spec);
            started.finish(Ending::Run(ended))
        }
        Ok(pickup::Outcome::Skipped(skipped)) => started.finish(Ending::Skipped(skipped.into())),
        Err(error) => failure(&error),
    }
}

/// A Security run, with one notification when asked, unless skipped.
#[cfg(target_os = "linux")]
fn secure(args: PassArgs) -> ExitCode {
    let (config, mut started) = match command::start_with_merge_check(
        Begin::SecurityRun,
        |config| args.flags.notification(config),
        About::SecurityRun,
        Some(&args.flags),
    ) {
        Ok(started) => started,
        Err(failure) => return failure,
    };
    let mut harness = args.flags.security_harness(&config);
    let outcome = security::run(args.base.as_deref(), &args.flags, &config, &mut harness);
    started.built_with(&harness);
    started.finish(match outcome {
        security::Outcome::Skipped(skipped) => Ending::Skipped(command::Skip {
            reason: skipped.to_string(),
            urls: Vec::new(),
        }),
        security::Outcome::Audited(audited) => Ending::Security(audited),
        security::Outcome::Fixed {
            ended,
            finding,
            audit,
            close,
        } => Ending::SecurityFix {
            ended,
            finding,
            audit,
            close,
        },
    })
}

#[cfg(target_os = "linux")]
fn score() -> ExitCode {
    let _lock = match scoring::lock() {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            logs::start_notice::skipped("another Scoring run is running on this machine");
            progress::step("Scoring run skipped: another Scoring run is running on this machine");
            return ExitCode::SUCCESS;
        }
        Err(error) => return failure(&error),
    };
    let started_at = chrono::Utc::now();
    let (config, started) = match command::start(
        Begin::ScoringRun,
        |_| notification::NotificationAsk::Skip,
        About::ScoringRun,
    ) {
        Ok(started) => started,
        Err(failure) => return failure,
    };
    started.finish(Ending::Scoring(
        scoring::sample(&config, started_at).map_err(Into::into),
    ))
}

/// A Console settings view or action, with machine-readable output on stdout.
#[cfg(target_os = "linux")]
fn printed(result: anyhow::Result<String>) -> ExitCode {
    match result {
        Ok(text) => {
            if !text.is_empty() {
                println!("{text}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => failure(&error),
    }
}

/// `steward`: one steward tick, skipped with success while another runs.
#[cfg(target_os = "linux")]
fn steward_tick(asked: &harness::Asked) -> ExitCode {
    let memory = match config::home() {
        Ok(home) => steward::memory::Memory::new(steward::fleet_directory(&home)),
        Err(error) => return failure(&error),
    };
    let _lock = match memory.lock() {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            logs::start_notice::skipped("another steward tick is running on this machine");
            progress::step("Steward tick skipped: another steward tick is running on this machine");
            return ExitCode::SUCCESS;
        }
        Err(error) => return failure(&error),
    };
    let (config, mut started) = match command::start(
        Begin::StewardTick,
        |config| steward::tick::notification_ask(&config.email),
        About::StewardTick,
    ) {
        Ok(started) => started,
        Err(failure) => return failure,
    };
    let harness = asks::choice(asked, &config);
    started.built_with(&harness);
    started.finish(Ending::Steward(
        steward::tick::run(&config, &memory, &harness).map_err(Into::into),
    ))
}

/// `steward --check`: print every section it read, then exit nonzero when
/// any section couldn't be read.
#[cfg(target_os = "linux")]
fn steward_check(json: bool) -> ExitCode {
    let check = match UserConfig::load().and_then(|config| steward::check::Check::read(&config)) {
        Ok(check) => check,
        Err(error) => return failure(&error),
    };
    if json {
        match serde_json::to_string_pretty(&check) {
            Ok(text) => println!("{text}"),
            Err(error) => return failure(&error.into()),
        }
    } else {
        print!("{}", check.text());
    }
    let unread = check.unread();
    if unread.is_empty() {
        return ExitCode::SUCCESS;
    }
    eprintln!(
        "thirdshift: fleet check incomplete: {} unread",
        unread.join(", ")
    );
    ExitCode::FAILURE
}

/// The end of a command other than a Run: the line that says how it went,
/// or its error, on stderr.
#[cfg(target_os = "linux")]
fn outcome(result: anyhow::Result<impl std::fmt::Display>) -> ExitCode {
    match result {
        Ok(outcome) => {
            progress::step(outcome);
            ExitCode::SUCCESS
        }
        Err(error) => failure(&error),
    }
}

/// An argument thirdshift can't use: the error, then the help, on stderr.
#[cfg(target_os = "linux")]
fn argument_error(error: std::fmt::Arguments) -> ExitCode {
    progress::step(error);
    eprint!("\n{HELP}");
    ExitCode::from(2)
}
