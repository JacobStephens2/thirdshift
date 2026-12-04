//! The command surface beyond the Run: `help`, `version`, and what an argument
//! thirdshift can't use prints. `update` has its own tests, in `update.rs`.

mod support;

use support::{RunResult, Scenario};

/// Assert that `text` lists every form of the command, each on its own line
/// with a description after it.
fn assert_help_text(text: &str) {
    for form in [
        "thirdshift <Issue URL>",
        "thirdshift <number>",
        "thirdshift merge <number>",
        "thirdshift merge <Issue URL>",
        "thirdshift --email <Issue URL>",
        "thirdshift architect [<focus>]",
        "thirdshift architect [<focus>] --plan-only",
        "thirdshift architect base <branch> [<focus>]",
        "thirdshift pickup",
        "thirdshift pickup base <branch>",
        "thirdshift secure",
        "thirdshift secure base <branch>",
        "thirdshift skill <skill> [issue <issue>]",
        "thirdshift process",
        "thirdshift process <name> [issue <issue>]",
        "thirdshift process check <name>",
        "thirdshift email-test [<address>]",
        "thirdshift setup",
        "thirdshift update",
        "thirdshift version",
        "thirdshift help",
    ] {
        let line = text.lines().find(|line| line.contains(form));
        let description = line
            .and_then(|line| line.split_once(form))
            .map(|(_, rest)| rest.trim());
        assert!(
            description.is_some_and(|description| !description.is_empty()),
            "expected {form:?} with a description in help: {text}"
        );
    }
}

#[test]
fn help_lists_every_form_of_the_command_on_stdout() {
    let scenario = Scenario::new();

    let help = scenario.run(&["help"]);

    assert_eq!(help.code, Some(0), "stderr: {}", help.stderr);
    assert_eq!(help.stderr, "");
    assert_help_text(&help.stdout);
    for alias in ["--help", "-h"] {
        let result = scenario.run(&[alias]);
        assert_eq!(result.code, Some(0), "{alias}: {}", result.stderr);
        assert_eq!(result.stderr, "", "{alias}");
        assert_eq!(result.stdout, help.stdout, "{alias}");
    }
}

#[test]
fn help_says_what_metrics_push_sends() {
    let scenario = Scenario::new();

    let help = scenario.run(&["help"]).stdout;

    let line = help
        .lines()
        .find(|line| line.contains("thirdshift metrics ["))
        .expect("help lists metrics");
    assert!(
        line.trim_end().ends_with("to a report destination"),
        "the metrics description stops mid-sentence: {line}"
    );
}

#[test]
fn help_does_not_mention_the_flag_aliases() {
    let scenario = Scenario::new();

    let help = scenario.run(&["help"]);

    // Whole words, as `-h` is also in `ready-for-human`.
    let words: Vec<&str> = help
        .stdout
        .split(|c: char| c.is_whitespace() || ",.:;()[]<>".contains(c))
        .collect();
    for alias in ["--help", "-h", "--version", "-V", "--merge"] {
        assert!(
            !words.contains(&alias),
            "help mentions {alias}: {}",
            help.stdout
        );
    }
}

#[test]
fn help_explains_both_self_merge_check_overrides() {
    let scenario = Scenario::new();

    let help = scenario.run(&["help"]);

    assert!(
        help.stdout.contains(
            "self-merge-check / no-self-merge-check: require / skip the configured check"
        ),
        "help should explain how to require or skip a configured check: {}",
        help.stdout
    );
}

#[test]
fn requiring_a_missing_self_merge_check_is_a_usage_error_before_work() {
    let scenario = Scenario::new();
    let issue = scenario.issue_url(7);
    let pull_request = "https://github.com/acme/widgets/pull/7";

    for args in [
        vec![issue.as_str(), "self-merge-check"],
        vec!["pickup", "--self-merge-check"],
        vec!["architect", "self-merge-check"],
        vec!["secure", "self-merge-check"],
        vec!["fix", "self-merge-check"],
        vec!["fix", "7", "self-merge-check"],
        vec!["review", "--author", "colleague", "self-merge-check"],
        vec!["review", pull_request, "self-merge-check"],
        vec!["process", "ticket-run", "issue", "7", "self-merge-check"],
        vec!["process", "ticket-run", "self-merge-check"],
    ] {
        let result = scenario.run(&args);

        assert_argument_error(
            &scenario,
            &result,
            "self-merge-check requires merge.self_merge_check for acme/widgets",
        );
        assert!(scenario.gh_calls().is_empty(), "{args:?} contacted GitHub");
        assert!(
            scenario.claude_calls().is_empty(),
            "{args:?} started a session"
        );
    }
}

#[test]
fn help_is_a_compact_reference_with_a_link_to_the_details() {
    let scenario = Scenario::new();

    let help = scenario.run(&["help"]).stdout;

    assert!(
        help.lines().count() <= 68,
        "help should fit in a short reference, got {} lines",
        help.lines().count()
    );
    assert_eq!(help.lines().last(), Some("  https://thirdshift.app/docs/"));
    for detail in [
        "[harness.claude]",
        "[pickup]",
        "[resend]",
        "codex exec",
        "Unready Ticket",
    ] {
        assert!(
            !help.contains(detail),
            "help repeats detailed documentation: {detail}"
        );
    }
    assert!(scenario.gh_calls().is_empty(), "help contacted GitHub");
    assert!(scenario.claude_calls().is_empty(), "help started a session");
}

const PLAN_ONLY_DISPATCHES_NOTHING: &str = "merge, no-merge, parallel, base-fix, no-base-fix, harness, model and \
     effort can't be used with --plan-only: it dispatches no run for them to apply to";

#[test]
fn architect_with_arguments_it_cant_use_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();

    for (args, error) in [
        (
            vec!["architect", "the Spec run", "the Run", "--plan-only"],
            "unexpected argument after the focus: the Run",
        ),
        (
            vec!["architect", "--plan-only", "--verbose"],
            "unexpected argument after architect: --verbose",
        ),
        (
            vec!["architect", "merge", "no-merge"],
            "merge and no-merge can't be used together",
        ),
        (
            vec!["architect", "parallel", "0"],
            "parallel must be followed by a whole number from 1 up, not 0",
        ),
        (
            vec!["architect", "--plan-only", "merge"],
            PLAN_ONLY_DISPATCHES_NOTHING,
        ),
        (
            vec!["architect", "no-merge", "--plan-only"],
            PLAN_ONLY_DISPATCHES_NOTHING,
        ),
        (
            vec!["architect", "--plan-only", "parallel", "2"],
            PLAN_ONLY_DISPATCHES_NOTHING,
        ),
        (
            vec!["architect", "base-fix", "--no-base-fix"],
            "base-fix and no-base-fix can't be used together",
        ),
        (
            vec!["architect", "--plan-only", "base-fix"],
            PLAN_ONLY_DISPATCHES_NOTHING,
        ),
        (
            vec!["architect", "no-base-fix", "--plan-only"],
            PLAN_ONLY_DISPATCHES_NOTHING,
        ),
        (
            vec!["architect", "the Spec run", "base"],
            "base must be followed by a branch",
        ),
        (
            vec!["architect", "--base", "--plan-only"],
            "--base must be followed by a branch, not --plan-only",
        ),
        (
            vec!["architect", "base", "main", "--plan-only", "--base", "main"],
            "repeated argument: --base",
        ),
    ] {
        let result = scenario.run(&args);

        assert_argument_error(&scenario, &result, error);
        assert!(
            scenario.claude_calls().is_empty(),
            "{args:?} started a review"
        );
    }
}

#[test]
fn pickup_with_arguments_it_cant_use_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();
    scenario.issue_labelled(7, &["ready-for-agent"]);

    for (args, error) in [
        (
            vec!["pickup", "the Spec run"],
            "unexpected argument after pickup: the Spec run",
        ),
        (
            vec!["pickup", "--plan-only"],
            "unexpected argument after pickup: --plan-only",
        ),
        (
            vec![
                "pickup",
                "merge",
                "https://github.com/acme/widgets/issues/7",
            ],
            "unexpected argument after pickup: https://github.com/acme/widgets/issues/7",
        ),
        (
            vec!["pickup", "merge", "--merge"],
            "repeated argument: --merge",
        ),
        (
            vec!["pickup", "merge", "no-merge"],
            "merge and no-merge can't be used together",
        ),
        (
            vec!["pickup", "self-merge-check", "--self-merge-check"],
            "repeated argument: --self-merge-check",
        ),
        (
            vec!["pickup", "no-self-merge-check", "--no-self-merge-check"],
            "repeated argument: --no-self-merge-check",
        ),
        (
            vec!["pickup", "no-self-merge-check", "--self-merge-check"],
            "self-merge-check and no-self-merge-check can't be used together",
        ),
        (
            vec!["pickup", "base-fix", "--no-base-fix"],
            "base-fix and no-base-fix can't be used together",
        ),
        (
            vec!["pickup", "email", "--no-email"],
            "email, email-unless-merged and no-email can't be used together",
        ),
        (
            vec!["pickup", "parallel", "0"],
            "parallel must be followed by a whole number from 1 up, not 0",
        ),
        (
            vec!["pickup", "parallel", "2", "--parallel", "2"],
            "repeated argument: --parallel",
        ),
        (vec!["pickup", "base"], "base must be followed by a branch"),
        (
            vec!["pickup", "base", "main", "--base", "main"],
            "repeated argument: --base",
        ),
    ] {
        let result = scenario.run(&args);

        assert_argument_error(&scenario, &result, error);
        assert!(scenario.claude_calls().is_empty(), "{args:?} started a Run");
        assert_eq!(scenario.issue_labels(7), ["ready-for-agent"], "{args:?}");
    }
}

#[test]
fn pickup_is_a_command_only_as_the_first_argument() {
    let scenario = Scenario::new();

    let result = scenario.run(&["merge", "pickup"]);

    assert_argument_error(&scenario, &result, "not a GitHub issue URL: pickup");
}

#[test]
fn base_on_a_run_is_an_argument_error() {
    let scenario = Scenario::new();
    let url = scenario.issue_url(7);

    let result = scenario.run(&[&url, "base", "main"]);

    assert_argument_error(
        &scenario,
        &result,
        "unexpected argument after the Issue URL: base",
    );
    assert!(scenario.claude_calls().is_empty(), "a Run started");
}

#[test]
fn version_prints_the_package_version_on_stdout() {
    let scenario = Scenario::new();

    for arg in ["version", "--version", "-V"] {
        let result = scenario.run(&[arg]);

        assert_eq!(result.code, Some(0), "{arg}: {}", result.stderr);
        assert_eq!(result.stderr, "", "{arg}");
        assert_eq!(
            result.stdout,
            format!("thirdshift {}\n", env!("CARGO_PKG_VERSION")),
            "{arg}"
        );
    }
}

/// Assert that thirdshift rejected its argument with exit 2: `error` first on
/// stderr, then the help text, and nothing on stdout.
fn assert_argument_error(scenario: &Scenario, result: &RunResult, error: &str) {
    assert_eq!(result.code, Some(2), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "");
    assert!(
        result.stderr.starts_with(&format!("thirdshift: {error}\n")),
        "expected error {error:?} first in stderr: {}",
        result.stderr
    );
    let help = scenario.run(&["help"]).stdout;
    assert!(
        result.stderr.ends_with(&help),
        "expected the help text in stderr: {}",
        result.stderr
    );
}

#[test]
fn no_argument_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();

    let result = scenario.run(&[]);

    assert_argument_error(&scenario, &result, "missing Issue URL");
}

#[test]
fn an_unknown_word_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();

    let result = scenario.run(&["frobnicate"]);

    assert_argument_error(&scenario, &result, "not a GitHub issue URL: frobnicate");
}

#[test]
fn a_url_that_is_not_a_github_issue_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();
    let url = "https://github.com/acme/widgets/pull/7";

    let result = scenario.run(&[url]);

    assert_argument_error(
        &scenario,
        &result,
        &format!("not a GitHub issue URL: {url}"),
    );
}

#[test]
fn merge_without_an_issue_url_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();

    for merge in ["merge", "--merge"] {
        let result = scenario.run(&[merge]);

        assert_argument_error(&scenario, &result, "missing Issue URL");
    }
}

#[test]
fn an_extra_argument_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();
    let url = scenario.issue_url(7);

    for (args, extra) in [
        (vec![url.as_str(), "extra"], "extra"),
        (vec!["merge", url.as_str(), "extra"], "extra"),
        (vec![url.as_str(), url.as_str()], url.as_str()),
        (vec![url.as_str(), "--no-merge", "frobnicate"], "frobnicate"),
    ] {
        let result = scenario.run(&args);

        assert_argument_error(
            &scenario,
            &result,
            &format!("unexpected argument after the Issue URL: {extra}"),
        );
        assert!(scenario.claude_calls().is_empty(), "{args:?} started a Run");
    }
}

#[test]
fn a_repeated_flag_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();
    let url = scenario.issue_url(7);

    for (args, repeated) in [
        (vec!["merge", url.as_str(), "merge"], "merge"),
        (vec!["--merge", url.as_str(), "--merge"], "--merge"),
        (vec!["merge", "--merge", url.as_str()], "--merge"),
        (vec![url.as_str(), "no-merge", "--no-merge"], "--no-merge"),
        (vec!["no-email", url.as_str(), "--no-email"], "--no-email"),
        (vec!["--email", url.as_str(), "--email"], "--email"),
        (
            vec!["email", "a@example.com", url.as_str(), "email"],
            "email",
        ),
        (
            vec![url.as_str(), "email", "--email", "b@example.com"],
            "--email",
        ),
        (vec!["base-fix", url.as_str(), "base-fix"], "base-fix"),
        (vec![url.as_str(), "base-fix", "--base-fix"], "--base-fix"),
        (
            vec!["no-base-fix", url.as_str(), "no-base-fix"],
            "no-base-fix",
        ),
        (
            vec![url.as_str(), "no-base-fix", "--no-base-fix"],
            "--no-base-fix",
        ),
        (
            vec!["parallel", "2", url.as_str(), "parallel", "2"],
            "parallel",
        ),
        (
            vec!["parallel", "2", "--parallel", "3", url.as_str()],
            "--parallel",
        ),
    ] {
        let result = scenario.run(&args);

        assert_argument_error(
            &scenario,
            &result,
            &format!("repeated argument: {repeated}"),
        );
        assert!(scenario.claude_calls().is_empty(), "{args:?} started a Run");
    }
}

#[test]
fn merge_with_no_merge_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();
    let url = scenario.issue_url(7);

    for args in [
        vec!["merge", url.as_str(), "no-merge"],
        vec!["--no-merge", "--merge", url.as_str()],
        vec![url.as_str(), "--merge", "no-merge"],
    ] {
        let result = scenario.run(&args);

        assert_argument_error(
            &scenario,
            &result,
            "merge and no-merge can't be used together",
        );
        assert!(scenario.claude_calls().is_empty(), "{args:?} started a Run");
    }
}

#[test]
fn email_with_no_email_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();
    let url = scenario.issue_url(7);

    for args in [
        vec!["email", url.as_str(), "no-email"],
        vec!["--no-email", "--email", "a@example.com", url.as_str()],
        vec![url.as_str(), "--email", "--no-email"],
    ] {
        let result = scenario.run(&args);

        assert_argument_error(
            &scenario,
            &result,
            "email, email-unless-merged and no-email can't be used together",
        );
        assert!(scenario.claude_calls().is_empty(), "{args:?} started a Run");
    }
}

#[test]
fn base_fix_with_no_base_fix_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();
    let url = scenario.issue_url(7);

    for args in [
        vec!["base-fix", url.as_str(), "no-base-fix"],
        vec!["--no-base-fix", "--base-fix", url.as_str()],
        vec![url.as_str(), "--base-fix", "no-base-fix"],
    ] {
        let result = scenario.run(&args);

        assert_argument_error(
            &scenario,
            &result,
            "base-fix and no-base-fix can't be used together",
        );
        assert!(scenario.claude_calls().is_empty(), "{args:?} started a Run");
    }
}

#[test]
fn no_merge_without_an_issue_url_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();

    for no_merge in ["no-merge", "--no-merge"] {
        let result = scenario.run(&[no_merge]);

        assert_argument_error(&scenario, &result, "missing Issue URL");
    }
}

#[test]
fn parallel_without_a_positive_whole_number_prints_an_error_and_the_help_to_stderr() {
    let scenario = Scenario::new();
    let url = scenario.issue_url(7);

    for (args, error) in [
        (
            vec!["parallel", "0", url.as_str()],
            "parallel must be followed by a whole number from 1 up, not 0",
        ),
        (
            vec!["--parallel", "-1", url.as_str()],
            "--parallel must be followed by a whole number from 1 up, not -1",
        ),
        (
            vec![url.as_str(), "parallel", "x"],
            "parallel must be followed by a whole number from 1 up, not x",
        ),
        (
            vec!["parallel", url.as_str()],
            "parallel must be followed by a whole number from 1 up, not https://github.com/acme/widgets/issues/7",
        ),
        (
            vec![url.as_str(), "parallel"],
            "parallel must be followed by a whole number from 1 up",
        ),
    ] {
        let result = scenario.run(&args);

        assert_argument_error(&scenario, &result, error);
        assert!(scenario.claude_calls().is_empty(), "{args:?} started a Run");
    }
}

#[test]
fn help_lists_shared_options_and_the_context_needed_to_use_them() {
    let scenario = Scenario::new();

    let help = scenario.run(&["help"]).stdout;

    for option in [
        "merge",
        "no-merge",
        "email [<address>]",
        "no-email",
        "base-fix",
        "no-base-fix",
        "parallel <n>",
        "harness <name>",
        "model <name>",
        "effort <level>",
        "security-review",
        "no-security-review",
        "security-fix",
        "no-security-fix",
        "security-close",
        "no-security-close",
        "base <branch>",
        "--plan-only",
    ] {
        assert!(help.contains(option), "help lacks {option:?}: {help}");
    }
    for context in [
        "before or after the Issue URL",
        "Spec run",
        "sub-issues",
        "Base branch",
        "branch checked out",
        "Pass",
        "<focus>",
        "claude, codex, agy, grok, muse, opencode, kimi",
        "~/.thirdshift/config.toml",
        "thirdshift setup",
        "User config",
        "manual",
    ] {
        assert!(help.contains(context), "help lacks {context:?}: {help}");
    }
}
