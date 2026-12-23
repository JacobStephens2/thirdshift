//! Pickup runs: `thirdshift pickup` takes the lowest-numbered Ready issue in
//! the repository, an open issue labelled `ready-for-agent` with no label
//! that makes an Unready Ticket, no Claim and no `base-fix` label, that is
//! not a sub-issue, has no open blocker and was never started or was handed
//! back after its last Claim ended, is not a
//! Spec whose Tickets are all closed without a resumable Spec branch, and has settled, and
//! dispatches it as `thirdshift <Issue URL>` would, a Spec run or a Run,
//! ending as that does. Each `ready-for-agent` issue it passes over on the
//! way gets a line saying why. With no Ready issue, with the repository at
//! its Failure limit, or while an Architect run or another Pickup run on the
//! repository is still running, it is skipped. Each pass that gets the lock
//! first sweeps `in-progress` and `agent-failed` off the repository's closed
//! issues, then `in-progress` off each open issue labelled `agent-failed`,
//! and takes `agent-failed` off each open one the Day shift handed back.
//! Asked for a Run notification, a pass that took an issue sends one naming
//! the Pickup run and the kind of run it dispatched; a skipped one sends none.

#[path = "pickup_run/base_ci.rs"]
mod base_ci;
mod support;

use std::fs;

use support::concurrency::{release as release_issue, waits_on};
use support::resend::{ResendStandIn, assert_one_issue_line, assert_saved_notification};
use support::{
    HeldRun, REPO, RunResult, Scenario, TimelineEvent, before_command_log, write_executable,
};

/// The label of an issue a Pickup run may take.
const READY_FOR_AGENT: &str = "ready-for-agent";

/// The label of a Claimed issue, which the dispatched run swaps the issue's
/// `ready-for-agent` for.
const IN_PROGRESS: &str = "in-progress";

/// The label a failed run swaps its Claim's `in-progress` for, which the
/// Failure limit counts.
const AGENT_FAILED: &str = "agent-failed";

/// No labels at all, as a run ready for review leaves on its issue.
const NO_LABELS: [&str; 0] = [];

/// Make issue `number` open and labelled `ready-for-agent` on the fake
/// GitHub, with `more` labels after it.
fn ready_issue(scenario: &Scenario, number: u32, more: &[&str]) {
    scenario.issue_is(number, "OPEN");
    scenario.issue_labelled(number, &[&[READY_FOR_AGENT], more].concat());
}

/// A script in which the agent for issue `issue` commits its work and opens
/// its PR into `base`, leaving the pushing to thirdshift.
fn agent_opens_pr(issue: u32, base: &str) -> String {
    format!(
        r#"
echo "{issue}" > issue-{issue}.txt
git add issue-{issue}.txt
git commit -q -m "Work on {issue}"
gh pr create --base {base} --head issue-{issue} --title "Work on {issue}" --body "Closes #{issue}"
"#
    )
}

/// A successful diagnosis followed by PR delivery for a bug-labelled issue.
fn agent_fixes_bug(issue: u32, base: &str) -> String {
    format!(
        "{}echo 'Bug reproduced: fixed' > \"$FAKE_CLAUDE_FINAL_MESSAGE\"\n",
        agent_opens_pr(issue, base),
    )
}

/// Keep fault scripts at their call sites while sharing wrapper installation.
fn install_git_wrapper(scenario: &Scenario, script: impl FnOnce(&str) -> String) {
    let git = std::process::Command::new("which")
        .arg("git")
        .output()
        .unwrap();
    assert!(git.status.success());
    let git = String::from_utf8(git.stdout).unwrap();
    write_executable(&scenario.path("bin/git"), &script(git.trim()));
}

/// The newest pull request from `head` on the fake GitHub.
fn pr_from(scenario: &Scenario, head: &str) -> serde_json::Value {
    let prs = scenario.gh_state()["prs"].clone();
    let from_head = prs
        .as_array()
        .unwrap()
        .iter()
        .rfind(|pr| pr["head"] == head);
    from_head
        .unwrap_or_else(|| panic!("no PR from {head}: {prs}"))
        .clone()
}

/// `stderr` after the line saying the Pickup run is starting.
fn after_start(stderr: &str) -> &str {
    support::after_start(stderr, "Pickup run starting")
}

/// Assert the Pickup run ended with `pr` in `outcome`, as a Run or a Spec
/// run that reached its goal does: exit 0, the PR's URL alone on stdout, and
/// the outcome as the last line on stderr.
fn assert_ended_with_pr(result: &RunResult, pr: &serde_json::Value, outcome: &str) {
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let url = pr["url"].as_str().unwrap();
    assert_eq!(result.stdout, format!("{url}\n"));
    assert_eq!(
        result.stderr.lines().last(),
        Some(format!("thirdshift: PR {url} is {outcome}").as_str()),
        "stderr: {}",
        result.stderr
    );
}

#[test]
fn the_lower_numbered_of_two_ready_issues_is_run_and_the_other_left_untouched() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 9, &["bug"]);
    ready_issue(&scenario, 7, &["bug"]);
    scenario.agent_does_for(7, &agent_fixes_bug(7, "main"));

    let result = scenario.run(&["pickup"]);

    let pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(&result, &pr, "ready for review");
    assert_eq!(pr["base"], "main");
    assert_eq!(pr["state"], "OPEN");
    assert_eq!(scenario.issue_labels(7), ["bug"]);
    assert_eq!(scenario.issue_labels(9), [READY_FOR_AGENT, "bug"]);
    assert!(scenario.origin_log("issue-9").is_none());
    let calls = scenario.claude_calls();
    assert_eq!(calls.len(), 1, "sessions: {calls:?}");
    let prompt = calls[0]["prompt"].as_str().unwrap();
    assert!(
        prompt.starts_with(&format!(
            "/thirdshift-diagnosing-bugs {}\n",
            scenario.issue_url(7)
        )),
        "{prompt}"
    );
    scenario.assert_cleaned_up("issue-7");
    assert_eq!(
        scenario.origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup"]),
        ""
    );
}

#[test]
fn an_issue_whose_run_ended_ready_for_review_with_no_label_left_is_not_taken_again() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &["bug"]);
    scenario.agent_does_for(7, &agent_fixes_bug(7, "main"));
    let first = scenario.run(&["pickup"]);
    assert_ended_with_pr(&first, &pr_from(&scenario, "issue-7"), "ready for review");
    assert_eq!(scenario.issue_labels(7), ["bug"]);

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert!(
        after_start(&result.stderr).ends_with(NO_READY_ISSUE),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(result.stdout, "");
    assert_eq!(scenario.claude_calls().len(), 1);
    assert_eq!(scenario.issue_labels(7), ["bug"]);
}

#[test]
fn a_ready_issue_omitted_by_rest_is_found_via_graphql_and_the_disagreement_is_logged() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 2814, &["bug"]);
    let mut gh = scenario.gh_state();
    gh["rest_omits"] = serde_json::json!([2814]);
    scenario.write_gh_state(&gh);
    scenario.agent_does_for(2814, &agent_fixes_bug(2814, "main"));

    let result = scenario.run(&["pickup"]);

    assert!(
        result.stderr.contains("taking Ready issue #2814"),
        "stderr:\n{}",
        result.stderr
    );
    let pr = pr_from(&scenario, "issue-2814");
    assert_ended_with_pr(&result, &pr, "ready for review");
    assert_eq!(scenario.issue_labels(2814), ["bug"]);
    assert_eq!(scenario.claude_calls().len(), 1);
    let activity = activity_log(&scenario);
    let disagreement_lines: Vec<_> = activity
        .lines()
        .filter(|line| line.contains("#2814") && line.contains("REST") && line.contains("GraphQL"))
        .collect();
    assert_eq!(disagreement_lines.len(), 1, "activity:\n{activity}");
    let stderr_disagreements: Vec<_> = result
        .stderr
        .lines()
        .filter(|line| line.contains("#2814") && line.contains("REST") && line.contains("GraphQL"))
        .collect();
    assert_eq!(stderr_disagreements.len(), 1, "stderr:\n{}", result.stderr);
}

#[test]
fn a_pickup_pass_adds_at_most_one_github_request_and_keeps_missing_issues_to_one_graphql_query() {
    // When REST and GraphQL agree on an empty candidate list, Pickup makes
    // only one extra GitHub request (`api graphql`) beyond the REST baseline.
    let idle = Scenario::new();
    let idle_result = idle.run(&["pickup"]);
    assert_skipped(&idle, &idle_result, NO_READY_ISSUE);
    let listing = |state: &str, label: &str| {
        vec![
            "api".to_string(),
            "--paginate".into(),
            "--jq".into(),
            ".[]".into(),
            format!(
                "repos/acme/widgets/issues?state={state}&labels={label}&sort=created&direction=desc&per_page=100"
            ),
        ]
    };
    let calls = idle.gh_calls();
    assert_eq!(calls.len(), 8, "calls: {calls:?}");
    assert_eq!(
        &calls[..7],
        &[
            vec!["api".to_string(), "rate_limit".into()],
            vec![
                "api".to_string(),
                "user".into(),
                "--hostname".into(),
                "github.com".into(),
            ],
            vec![
                "api".to_string(),
                "repos/acme/widgets/actions/runs?branch=main&event=push&per_page=1".into(),
            ],
            listing("closed", IN_PROGRESS),
            listing("closed", AGENT_FAILED),
            listing("open", AGENT_FAILED),
            listing("open", READY_FOR_AGENT),
        ]
    );
    assert_eq!(&calls[7][..2], &["api", "graphql"]);
    assert!(
        calls[7].iter().any(|arg| arg == "label=ready-for-agent"),
        "graphql call: {:?}",
        calls[7]
    );

    // Multiple omitted issues reuse the single GraphQL response for title and
    // labels instead of issuing per-issue REST lookups.
    let scenario = Scenario::new();
    ready_issue(&scenario, 2814, &["bug"]);
    ready_issue(&scenario, 2815, &["bug"]);
    let mut gh = scenario.gh_state();
    gh["rest_omits"] = serde_json::json!([2815, 2814]);
    scenario.write_gh_state(&gh);
    scenario.agent_does_for(2814, &agent_fixes_bug(2814, "main"));

    let result = scenario.run(&["pickup"]);

    let pr = pr_from(&scenario, "issue-2814");
    assert_ended_with_pr(&result, &pr, "ready for review");
    let graphql_listing_calls = scenario
        .gh_calls()
        .into_iter()
        .filter(|call| {
            call.starts_with(&["api".into(), "graphql".into()])
                && call.iter().any(|arg| arg == "label=ready-for-agent")
        })
        .count();
    assert_eq!(graphql_listing_calls, 1);
    let expected = "GitHub ready-for-agent listing disagreement: REST omitted #2814 and #2815 (found via GraphQL)";
    assert_eq!(activity_log(&scenario).matches(expected).count(), 1);
    assert_eq!(result.stderr.matches(expected).count(), 1);
}

#[test]
fn listing_disagreements_log_once_per_pass_across_retries_and_in_quiet_skips() {
    // Within one Pass, passing over a reserved issue reloads candidates but logs
    // the listing disagreement only once.
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &["bug"]);
    ready_issue(&scenario, 2814, &["bug"]);
    reserved_by_another_host(&scenario, 7);
    let mut gh = scenario.gh_state();
    gh["rest_omits"] = serde_json::json!([2814]);
    scenario.write_gh_state(&gh);
    scenario.agent_does_for(2814, &agent_fixes_bug(2814, "main"));

    let result = scenario.run(&["pickup"]);

    let pr = pr_from(&scenario, "issue-2814");
    assert_ended_with_pr(&result, &pr, "ready for review");
    assert!(
        result.stderr.contains(&unreservable(7)),
        "{}",
        result.stderr
    );
    let expected =
        "GitHub ready-for-agent listing disagreement: REST omitted #2814 (found via GraphQL)";
    assert_eq!(
        activity_log(&scenario).matches(expected).count(),
        1,
        "activity:\n{}",
        activity_log(&scenario)
    );
    assert_eq!(
        result.stderr.matches(expected).count(),
        1,
        "stderr:\n{}",
        result.stderr
    );

    // Even when the omitted issue is ineligible (`no Ready issue`) and
    // `activity.quiet_skips` silences stderr, the first Pass records the
    // disagreement in `activity.log` without breaking skip deduplication;
    // unchanged consecutive idle passes do not repeat it (ADR-0011), while a
    // changed disagreement writes a new line, and non-quiet stderr prints once
    // per Pass.
    let quiet = Scenario::new();
    quiet.user_config_is("[activity]\nquiet_skips = true\n");
    quiet.issue_is(2814, "OPEN");
    quiet.issue_labelled(2814, &[READY_FOR_AGENT, "needs-info"]);
    let mut gh = quiet.gh_state();
    gh["rest_omits"] = serde_json::json!([2814]);
    quiet.write_gh_state(&gh);

    for _ in 0..2 {
        let skipped = quiet.run(&["pickup"]);
        assert_eq!(skipped.code, Some(0), "stderr: {}", skipped.stderr);
        assert!(skipped.stdout.is_empty(), "stdout: {}", skipped.stdout);
        assert!(skipped.stderr.is_empty(), "stderr: {}", skipped.stderr);
    }
    let activity = activity_log(&quiet);
    assert_eq!(
        activity.matches(expected).count(),
        1,
        "activity:\n{activity}"
    );
    assert_eq!(
        activity
            .matches("Pickup run skipped: no Ready issue on acme/widgets")
            .count(),
        1,
        "activity:\n{activity}"
    );

    quiet.issue_is(2815, "OPEN");
    quiet.issue_labelled(2815, &[READY_FOR_AGENT, "needs-info"]);
    let mut gh = quiet.gh_state();
    gh["rest_omits"] = serde_json::json!([2814, 2815]);
    quiet.write_gh_state(&gh);
    let updated = quiet.run(&["pickup"]);
    assert_eq!(updated.code, Some(0), "stderr: {}", updated.stderr);
    assert!(updated.stderr.is_empty(), "stderr: {}", updated.stderr);
    let changed = "GitHub ready-for-agent listing disagreement: REST omitted #2814 and #2815 (found via GraphQL)";
    let activity = activity_log(&quiet);
    assert_eq!(
        activity.matches(changed).count(),
        1,
        "activity:\n{activity}"
    );

    // Turning off quiet_skips emits the disagreement once per Pass on stderr
    // while keeping activity.log deduplicated.
    quiet.user_config_is("[activity]\nquiet_skips = false\n");
    let non_quiet = quiet.run(&["pickup"]);
    assert_eq!(non_quiet.code, Some(0), "stderr: {}", non_quiet.stderr);
    assert_eq!(
        non_quiet.stderr.matches(changed).count(),
        1,
        "stderr:\n{}",
        non_quiet.stderr
    );
    assert_eq!(
        activity_log(&quiet).matches(changed).count(),
        1,
        "activity:\n{}",
        activity_log(&quiet)
    );
}

#[test]
fn a_ready_issue_omitted_by_graphql_is_still_found_via_rest_and_logged() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 2814, &["bug"]);
    let mut gh = scenario.gh_state();
    gh["graphql_omits"] = serde_json::json!([2814]);
    scenario.write_gh_state(&gh);
    scenario.agent_does_for(2814, &agent_fixes_bug(2814, "main"));

    let result = scenario.run(&["pickup"]);

    let pr = pr_from(&scenario, "issue-2814");
    assert_ended_with_pr(&result, &pr, "ready for review");
    let expected =
        "GitHub ready-for-agent listing disagreement: GraphQL omitted #2814 (found via REST)";
    assert_eq!(activity_log(&scenario).matches(expected).count(), 1);
    assert_eq!(result.stderr.matches(expected).count(), 1);
}

/// With Ready issues #7 and #9, `pickup` with `extra` takes `taken` and
/// leaves `left` labelled `ready-for-agent` with no branch on origin.
fn pickup_takes(extra: &[&str], taken: u32, left: u32) {
    let scenario = Scenario::new();
    ready_issue(&scenario, 9, &["bug"]);
    ready_issue(&scenario, 7, &["bug"]);
    scenario.agent_does_for(taken, &agent_fixes_bug(taken, "main"));

    let mut command = vec!["pickup"];
    command.extend(extra);
    let result = scenario.run(&command);

    let pr = pr_from(&scenario, &format!("issue-{taken}"));
    assert_ended_with_pr(&result, &pr, "ready for review");
    assert_eq!(
        scenario.issue_labels(left),
        [READY_FOR_AGENT, "bug"],
        "extra: {extra:?}"
    );
    assert!(scenario.origin_log(&format!("issue-{left}")).is_none());
    assert_eq!(
        scenario.claude_calls().len(),
        1,
        "sessions: {:?}",
        scenario.claude_calls()
    );
}

#[test]
fn the_higher_numbered_of_two_ready_issues_is_run_with_highest_first() {
    pickup_takes(&["highest-first"], 9, 7);
}

#[test]
fn the_lower_numbered_of_two_ready_issues_is_run_with_lowest_first() {
    pickup_takes(&["lowest-first"], 7, 9);
}

#[test]
fn pickup_order_in_the_user_config_sets_which_ready_issue_is_run() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 9, &["bug"]);
    ready_issue(&scenario, 7, &["bug"]);
    scenario.agent_does_for(9, &agent_fixes_bug(9, "main"));
    scenario.user_config_is("[pickup]\norder = \"highest-first\"\n");

    let result = scenario.run(&["pickup"]);

    let pr = pr_from(&scenario, "issue-9");
    assert_ended_with_pr(&result, &pr, "ready for review");
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT, "bug"]);
}

#[test]
fn a_pickup_order_flag_beats_pickup_order_in_the_user_config() {
    for (configured, flag, taken, left) in [
        ("lowest-first", "highest-first", 9, 7),
        ("highest-first", "lowest-first", 7, 9),
    ] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 9, &["bug"]);
        ready_issue(&scenario, 7, &["bug"]);
        scenario.agent_does_for(taken, &agent_fixes_bug(taken, "main"));
        scenario.user_config_is(&format!("[pickup]\norder = \"{configured}\"\n"));

        let result = scenario.run(&["pickup", flag]);

        let pr = pr_from(&scenario, &format!("issue-{taken}"));
        assert_ended_with_pr(&result, &pr, "ready for review");
        assert_eq!(
            scenario.issue_labels(left),
            [READY_FOR_AGENT, "bug"],
            "configured {configured}, flag {flag}"
        );
    }
}

#[test]
fn an_invalid_pickup_order_stops_the_pass_naming_the_file_and_key() {
    for order in ["\"lowest\"", "\"highest\"", "\"\"", "\"Lowest-First\""] {
        let scenario = ready_ticket();
        let path = scenario.user_config_is(&format!("[pickup]\norder = {order}\n"));

        let result = scenario.run(&["pickup"]);

        scenario.assert_rejected_before_any_work(
            &result,
            &format!(
                "thirdshift: pickup.order must be lowest-first or highest-first, not {order}, in the User config {}\n",
                path.display()
            ),
        );
        assert_eq!(result.code, Some(1), "{order}: {}", result.stderr);
        assert_eq!(scenario.gh_calls(), Vec::<Vec<String>>::new());
    }
    for order in ["true", "3"] {
        let scenario = ready_ticket();
        let path = scenario.user_config_is(&format!("[pickup]\norder = {order}\n"));

        let result = scenario.run(&["pickup"]);

        scenario.assert_rejected_before_any_work(
            &result,
            &format!(
                "thirdshift: pickup.order must be a quoted order in the User config {}\n",
                path.display()
            ),
        );
        assert_eq!(result.code, Some(1), "{order}: {}", result.stderr);
        assert_eq!(scenario.gh_calls(), Vec::<Vec<String>>::new());
    }
}

#[test]
fn a_rejecting_pre_push_hook_does_not_block_reserving_or_releasing_a_ready_issue() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.launch_has_rejecting_pre_push_hook();
    scenario.agent_does_for(7, &agent_opens_pr(7, "main"));

    let result = scenario.run(&["pickup"]);

    let pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(&result, &pr, "ready for review");
    assert_eq!(scenario.claude_calls().len(), 1, "{}", result.stderr);
    assert_eq!(
        scenario.origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup"]),
        "",
        "{}",
        result.stderr
    );
}

#[test]
fn two_machines_racing_for_a_ready_issue_start_exactly_one_run() {
    for race in [
        PickupRace::Issue,
        PickupRace::Spec,
        PickupRace::SuccessfulWinner,
    ] {
        pickup_race(race);
    }
}

#[test]
fn two_machines_racing_for_two_ready_issues_each_take_one() {
    pickup_race(PickupRace::TwoIssues);
}

#[test]
fn delayed_selector_after_failed_winner_still_starts_only_one_run() {
    pickup_race(PickupRace::FailedWinner);
}

#[test]
fn delayed_selector_after_failed_winner_passes_over_its_stale_selection_for_the_next() {
    pickup_race(PickupRace::FailedWinnerThenNext);
}

#[test]
fn stale_listing_must_not_adopt_an_active_claim_generation() {
    pickup_race(PickupRace::ActiveClaimHistory);
}

enum PickupRace {
    Issue,
    Spec,
    SuccessfulWinner,
    /// Issue, with #9 Ready too, which the loser takes.
    TwoIssues,
    FailedWinner,
    /// FailedWinner, with #9 Ready too, which the loser takes once its
    /// selection of #7 went stale.
    FailedWinnerThenNext,
    ActiveClaimHistory,
}

/// Two machines' Pickup runs both select #7 before either reserves it. The
/// selector held back, the loser, loses the reservation or finds its
/// selection stale, and moves on: to #9 when that is Ready too, otherwise
/// to a skip with no Ready issue it can reserve.
fn pickup_race(race: PickupRace) {
    let (is_spec, winner_finishes_first, winner_fails, active_history, next_ready) = match race {
        PickupRace::Issue => (false, false, false, false, false),
        PickupRace::Spec => (true, false, false, false, false),
        PickupRace::SuccessfulWinner => (false, true, false, false, false),
        PickupRace::TwoIssues => (false, false, false, false, true),
        PickupRace::FailedWinner => (false, true, true, false, false),
        PickupRace::FailedWinnerThenNext => (false, true, true, false, true),
        PickupRace::ActiveClaimHistory => (false, true, true, true, false),
    };
    let scenario = Scenario::new();
    // The generation check must protect even a repository that disables
    // settling, regardless of timestamp precision or either host's clock.
    scenario.user_config_is(&format!("[pickup]\nwait_minutes = 0\n{EMAIL_ALWAYS}"));
    // Only the loser can send a Run notification here: the winner's User
    // config asks for none.
    let resend = ResendStandIn::replying(200, ACCEPTED);
    ready_issue(&scenario, 7, &[]);
    if is_spec {
        scenario.spec_has_tickets(7, &[(8, &[])]);
    }
    if next_ready {
        ready_issue(&scenario, 9, &[]);
        scenario.agent_does_for(9, &agent_opens_pr(9, "main"));
    }
    fs::create_dir_all(scenario.path("machine-2")).unwrap();
    scenario.launch_git(&[
        "clone",
        "-q",
        &scenario.github_url(),
        scenario.path("machine-2/widgets").to_str().unwrap(),
    ]);
    fs::create_dir_all(scenario.path("other-home")).unwrap();
    fs::copy(
        scenario.path("home/.gitconfig"),
        scenario.path("other-home/.gitconfig"),
    )
    .unwrap();
    fs::create_dir_all(scenario.path("other-home/.thirdshift")).unwrap();
    fs::write(
        scenario.path("other-home/.thirdshift/config.toml"),
        "[pickup]\nwait_minutes = 0\n",
    )
    .unwrap();

    // Both hosts read Ready before either makes its Claim. Keep the first
    // host's empty origin listing even after the second has started work.
    install_git_wrapper(&scenario, |git| {
        format!(
            r#"#!/bin/sh
if [ "$HOLD_READY_READ" = 1 ] && [ "$*" = 'ls-remote --heads origin refs/heads/issue-7 refs/heads/issue-7-branch-*' ] && [ ! -f "$TMPDIR/ready-read" ]; then
    "{git}" "$@" > "$TMPDIR/ready-answer" || exit $?
    touch "$TMPDIR/ready-read"
    while [ -d "$TMPDIR" ] && [ ! -f "$TMPDIR/release-ready" ]; do sleep 0.02; done
    cat "$TMPDIR/ready-answer"
    exit 0
fi
exec "{git}" "$@"
"#,
        )
    });
    let ending = if winner_finishes_first && !winner_fails {
        agent_opens_pr(7, "main")
    } else {
        "exit 1\n".to_string()
    };
    // Coordination belongs to the fixture, independently of each Session's TMPDIR.
    let race_directory = scenario.path("tmp");
    let race_directory = race_directory.to_str().unwrap();
    scenario.agent_does(&format!("if [ \"$HOLD_READY_READ\" = 1 ]; then exit 1; fi\ntouch \"$PICKUP_RACE_DIR/winner-started\"\nwhile [ -d \"$PICKUP_RACE_DIR\" ] && [ ! -f \"$PICKUP_RACE_DIR/finish-winner\" ]; do sleep 0.02; done\n{ending}"));

    if active_history {
        // Preserve the old listing, then preserve the candidate response
        // sampled while the winner's Claim is active. This barrier lets a
        // correct search reject that history before any Issue branch read.
        fs::create_dir_all(scenario.path("bin/real")).unwrap();
        fs::rename(scenario.path("bin/gh"), scenario.path("bin/real/gh")).unwrap();
        write_executable(
            &scenario.path("bin/gh"),
            r#"#!/bin/sh
if [ "$HOLD_READY_READ" = 1 ]; then
    case "$1 $2 $*" in
    'api --paginate '*ready-for-agent*)
        if [ ! -f "$TMPDIR/listing-read" ]; then
            "$(dirname "$0")/real/gh" "$@" > "$TMPDIR/listing-answer" || exit $?
            touch "$TMPDIR/listing-read"
            while [ -d "$TMPDIR" ] && [ ! -f "$TMPDIR/release-listing" ]; do sleep 0.02; done
            cat "$TMPDIR/listing-answer"
            exit 0
        fi
        ;;
    'api graphql '*timelineItems*)
        if [ ! -f "$TMPDIR/candidate-read" ]; then
            "$(dirname "$0")/real/gh" "$@" > "$TMPDIR/candidate-answer" || exit $?
            touch "$TMPDIR/candidate-read"
            while [ -d "$TMPDIR" ] && [ ! -f "$TMPDIR/release-candidate" ]; do sleep 0.02; done
            cat "$TMPDIR/candidate-answer"
            exit 0
        fi
        ;;
    esac
fi
exec "$(dirname "$0")/real/gh" "$@"
"#,
        );
    }
    let started = if active_history {
        "tmp/listing-read"
    } else {
        "tmp/ready-read"
    };
    let stale = scenario.run_until(
        &["pickup"],
        &[
            [
                ("HOLD_READY_READ", "1"),
                ("PICKUP_RACE_DIR", race_directory),
            ]
            .as_slice(),
            &resend_env(&resend),
        ]
        .concat(),
        started,
    );
    let other_home = scenario.path("other-home");
    let winner = std::panic::catch_unwind(|| {
        scenario.run_from_until(
            &scenario.path("machine-2/widgets"),
            &["pickup"],
            &[
                ("HOME", other_home.to_str().unwrap()),
                ("PICKUP_RACE_DIR", race_directory),
            ],
            "tmp/winner-started",
        )
    });
    let winner = match winner {
        Ok(winner) => winner,
        Err(panic) => {
            fs::write(scenario.path("tmp/release-ready"), "").unwrap();
            fs::write(scenario.path("tmp/release-listing"), "").unwrap();
            fs::write(scenario.path("tmp/release-candidate"), "").unwrap();
            fs::write(scenario.path("tmp/finish-winner"), "").unwrap();
            stale.finish();
            std::panic::resume_unwind(panic);
        }
    };
    let candidate_seen = if active_history {
        fs::write(scenario.path("tmp/release-listing"), "").unwrap();
        let deadline = std::time::Instant::now() + support::WAIT_BOUND;
        while !scenario.path("tmp/candidate-read").exists() && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        scenario.path("tmp/candidate-read").exists()
    } else {
        true
    };
    let mut winner = Some(winner);
    let winner_result = if winner_finishes_first {
        fs::write(scenario.path("tmp/finish-winner"), "").unwrap();
        Some(winner.take().unwrap().finish())
    } else {
        None
    };
    // What the loser could change of #7: its labels, refs and pull requests.
    let of_7 = || {
        let refs: Vec<String> = scenario
            .origin_git(&["show-ref"])
            .lines()
            .filter(|line| line.ends_with("issue-7") || line.ends_with("pickup/7"))
            .map(String::from)
            .collect();
        let prs: Vec<serde_json::Value> = scenario.gh_state()["prs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|pr| pr["head"] == "issue-7")
            .cloned()
            .collect();
        (scenario.issue_labels(7), refs, prs)
    };
    let before = of_7();
    fs::write(scenario.path("tmp/release-ready"), "").unwrap();
    fs::write(scenario.path("tmp/release-candidate"), "").unwrap();
    let stale = stale.finish();
    let after = of_7();
    fs::write(scenario.path("tmp/finish-winner"), "").unwrap();
    if let Some(winner) = winner {
        winner.finish();
    }

    assert!(
        candidate_seen,
        "stale selector never sampled active Claim history"
    );
    assert_eq!(stale.code, Some(0), "{}", stale.stderr);
    if let Some(winner) = winner_result {
        assert_eq!(
            winner.code,
            Some(if winner_fails { 1 } else { 0 }),
            "{}",
            winner.stderr
        );
    }
    // With the winner's Claim active in its history, or its pull request
    // open, the loser's search passes #7 over without reserving it.
    let skipped = if active_history || (winner_finishes_first && !winner_fails) {
        "thirdshift: no Ready issue on acme/widgets"
    } else {
        assert!(stale.stderr.contains(&unreservable(7)), "{}", stale.stderr);
        "thirdshift: no Ready issue on acme/widgets it can reserve, past #7; \
         check refs/heads/thirdshift/pickup/7 on origin if it stays reserved"
    };
    assert_eq!(after, before);
    let sessions: Vec<String> = scenario
        .claude_calls()
        .iter()
        .map(|call| call["prompt"].as_str().unwrap().to_string())
        .collect();
    let issue_of = |prompt: &String, number: u32| {
        let url = scenario.issue_url(number);
        prompt.contains(&format!("{url}\n")) || prompt.ends_with(&url)
    };
    if next_ready {
        assert_ended_with_pr(&stale, &pr_from(&scenario, "issue-9"), "ready for review");
        assert_eq!(sessions.len(), 2, "{sessions:?}");
        assert_eq!(
            sessions.iter().filter(|prompt| issue_of(prompt, 7)).count(),
            1,
            "{sessions:?}"
        );
        assert_eq!(
            sessions.iter().filter(|prompt| issue_of(prompt, 9)).count(),
            1,
            "{sessions:?}"
        );
        assert_eq!(scenario.issue_labels(9), NO_LABELS);
        assert_eq!(resend.requests().len(), 1, "{}", stale.stderr);
    } else {
        assert!(stale.stdout.is_empty(), "{}", stale.stdout);
        assert!(resend.requests().is_empty(), "{:?}", resend.requests());
        assert_eq!(sessions.len(), 1, "{}", stale.stderr);
        assert_eq!(
            stale.stderr.lines().last(),
            Some(skipped),
            "{}",
            stale.stderr
        );
    }
}

#[test]
fn pickup_reservation_records_the_host_holding_it() {
    let scenario = Scenario::new();
    let hostname = std::process::Command::new("hostname").output().unwrap();
    assert!(hostname.status.success());
    let hostname = String::from_utf8(hostname.stdout).unwrap();
    let held = pickup_run_held_on_issue_7(&scenario);
    let message = scenario.origin_git(&[
        "show",
        "-s",
        "--format=%B",
        "refs/heads/thirdshift/pickup/7",
    ]);
    release(&scenario);
    held.finish();

    assert!(
        message
            .lines()
            .any(|line| line == format!("Host: {}", hostname.trim())),
        "reservation did not identify its host: {message}"
    );
}

#[test]
fn pickup_reservation_does_not_publish_unrelated_local_head() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.launch_git(&["checkout", "-qb", "private-local-work"]);
    scenario.commit_locally(
        "private-local.txt",
        "local-only-content",
        "Unpublished local work",
    );
    scenario.agent_does(AGENT_WAITS_FOR_RELEASE);
    let held = scenario.run_until(&["pickup", "base", "main"], &[], "started");
    let published = scenario.origin_git(&["ls-tree", "-r", "refs/heads/thirdshift/pickup/7"]);
    release(&scenario);
    held.finish();
    assert!(
        !published.contains("private-local.txt"),
        "reservation published local file: {published}"
    );
}

/// Reserve issue `number` on origin as another host's Pickup run would, its
/// reservation commit's message `message`.
fn reserved_elsewhere(scenario: &Scenario, number: u32, message: &str) {
    let tree = scenario.launch_git(&["mktree"]);
    let token = scenario.launch_git(&["commit-tree", tree.trim(), "-m", message]);
    scenario.launch_git(&[
        "push",
        "origin",
        &format!("{}:refs/heads/thirdshift/pickup/{number}", token.trim()),
    ]);
}

/// Reserve issue `number` on origin as a live Pickup run on another host
/// would.
fn reserved_by_another_host(scenario: &Scenario, number: u32) {
    reserved_elsewhere(
        scenario,
        number,
        &format!(
            "thirdshift Pickup reservation for {}\n\nToken: other-token\nHost: other-host\nLaunch: /other/widgets\nProcess: 123\nStarted: 2026-10-01 00:00:00 UTC",
            scenario.issue_url(number)
        ),
    );
}

/// The line a Pickup run gives Ready issue `number`, which it could not
/// reserve.
fn unreservable(number: u32) -> String {
    format!(
        "thirdshift: #{number} is reserved by another run or is no longer Ready; \
         check refs/heads/thirdshift/pickup/{number} on origin if it stays reserved\n"
    )
}

#[test]
fn a_ready_issue_another_host_reserved_is_passed_over_for_the_next_in_its_order() {
    for (order, reserved, taken) in [("lowest-first", 7, 9), ("highest-first", 9, 7)] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        ready_issue(&scenario, 8, &["needs-info"]);
        ready_issue(&scenario, 9, &[]);
        reserved_by_another_host(&scenario, reserved);
        let reservation = scenario.origin_git(&[
            "rev-parse",
            &format!("refs/heads/thirdshift/pickup/{reserved}"),
        ]);
        scenario.agent_does_for(taken, &agent_opens_pr(taken, "main"));

        let result = scenario.run(&["pickup", order]);

        let pr = pr_from(&scenario, &format!("issue-{taken}"));
        assert_ended_with_pr(&result, &pr, "ready for review");
        let url = scenario.issue_url(taken);
        assert!(
            after_start(&result.stderr).starts_with(&format!(
                "{}thirdshift: #8 labelled needs-info\n\
                 thirdshift: taking Ready issue #{taken} \"Issue {taken}\", as thirdshift {url} would\n",
                unreservable(reserved)
            )),
            "{order}: {}",
            result.stderr
        );
        assert_eq!(scenario.claude_calls().len(), 1, "{order}");
        assert_eq!(
            scenario.issue_labels(reserved),
            [READY_FOR_AGENT],
            "{order}"
        );
        assert!(scenario.origin_log(&format!("issue-{reserved}")).is_none());
        // The other host's reservation is never released or replaced.
        assert_eq!(
            scenario.origin_git(&[
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                "refs/heads/thirdshift/pickup"
            ]),
            format!(
                "{} refs/heads/thirdshift/pickup/{reserved}\n",
                reservation.trim()
            ),
            "{order}"
        );
    }
}

#[test]
fn with_every_ready_issue_reserved_elsewhere_the_pass_is_skipped_with_no_notification() {
    let scenario = Scenario::new();
    scenario.user_config_is(EMAIL_ALWAYS);
    ready_issue(&scenario, 7, &[]);
    ready_issue(&scenario, 9, &[]);
    reserved_by_another_host(&scenario, 7);
    reserved_by_another_host(&scenario, 9);
    let before = scenario.origin_git(&["show-ref"]);
    let github = scenario.gh_state();
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        &format!(
            "{}{}thirdshift: no Ready issue on acme/widgets it can reserve, past #7 and #9; \
             check refs/heads/thirdshift/pickup/7, refs/heads/thirdshift/pickup/9 on origin \
             if one stays reserved\n",
            unreservable(7),
            unreservable(9)
        ),
    );
    assert!(resend.requests().is_empty());
    assert_eq!(scenario.origin_git(&["show-ref"]), before);
    assert_eq!(scenario.gh_state(), github);
}

#[test]
fn an_issue_that_stopped_being_ready_once_reserved_is_released_and_the_next_taken() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    ready_issue(&scenario, 9, &[]);
    scenario.agent_does_for(9, &agent_opens_pr(9, "main"));
    // The Day shift takes ready-for-agent off #7 just after it is reserved.
    install_git_wrapper(&scenario, |git| {
        format!(
            r#"#!/bin/sh
"{git}" "$@" || exit $?
case "$1 $*" in
push*' '[0-9a-f]*:refs/heads/thirdshift/pickup/7) gh fake labels 7 '[]' ;;
esac
"#,
        )
    });

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-9"), "ready for review");
    assert!(
        after_start(&result.stderr).starts_with(&unreservable(7)),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.claude_calls().len(), 1);
    assert!(scenario.issue_labels(7).is_empty());
    assert!(scenario.origin_log("issue-7").is_none());
    assert_eq!(
        scenario.origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup"]),
        ""
    );
}

#[test]
fn the_next_ready_issue_tried_is_reserved_recording_the_host_holding_it() {
    let scenario = Scenario::new();
    let hostname = std::process::Command::new("hostname").output().unwrap();
    assert!(hostname.status.success());
    let hostname = String::from_utf8(hostname.stdout).unwrap();
    ready_issue(&scenario, 7, &[]);
    ready_issue(&scenario, 9, &[]);
    reserved_by_another_host(&scenario, 7);
    scenario.agent_does(AGENT_WAITS_FOR_RELEASE);
    let held = scenario.run_until(&["pickup"], &[], "started");
    let message = scenario.origin_git(&[
        "show",
        "-s",
        "--format=%B",
        "refs/heads/thirdshift/pickup/9",
    ]);
    release(&scenario);
    held.finish();

    assert!(
        message
            .lines()
            .any(|line| line == format!("Host: {}", hostname.trim())),
        "reservation did not identify its host: {message}"
    );
}

#[test]
fn a_rejected_reservation_of_the_next_ready_issue_fails_before_any_claim_or_session() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    ready_issue(&scenario, 9, &[]);
    reserved_by_another_host(&scenario, 7);
    let hook = scenario.origin_dir().join("hooks/pre-receive");
    write_executable(
        &hook,
        "#!/bin/sh\nif grep -q refs/heads/thirdshift/pickup/9; then echo 'reservations forbidden' >&2; exit 1; fi\n",
    );
    let before = scenario.origin_git(&["show-ref"]);
    let github = scenario.gh_state();

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result.stderr.contains(&unreservable(7)),
        "{}",
        result.stderr
    );
    assert!(
        result
            .stderr
            .contains("could not reserve refs/heads/thirdshift/pickup/9"),
        "{}",
        result.stderr
    );
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.origin_git(&["show-ref"]), before);
    assert_eq!(scenario.gh_state(), github);
}

#[test]
fn an_uncertain_push_reserving_the_next_ready_issue_retains_it_without_dispatching() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    ready_issue(&scenario, 9, &[]);
    reserved_by_another_host(&scenario, 7);
    install_git_wrapper(&scenario, |git| {
        format!(
            r#"#!/bin/sh
case "$*" in
*refs/heads/thirdshift/pickup/9*)
    if [ "$1" = push ]; then
        "{git}" "$@" || exit $?
        echo 'lost push acknowledgement' >&2
        exit 1
    fi
    ;;
esac
exec "{git}" "$@"
"#,
        )
    });

    let failed = scenario.run(&["pickup"]);

    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    assert!(
        failed.stderr.contains("check origin by hand"),
        "{}",
        failed.stderr
    );
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.issue_labels(9), [READY_FOR_AGENT]);
    assert!(
        !scenario
            .origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup/9"])
            .is_empty()
    );
    assert!(scenario.origin_log("issue-9").is_none());
}

#[test]
fn a_legacy_reservation_without_a_host_is_not_stolen() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    reserved_elsewhere(
        &scenario,
        7,
        "thirdshift Pickup reservation for https://github.com/acme/widgets/issues/7\n\nToken: old-token\nLaunch: /old/widgets\nProcess: 123\nStarted: 2026-10-01 00:00:00 UTC",
    );
    let before = scenario.origin_git(&["show-ref"]);
    let github = scenario.gh_state();

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("reserved by another run"),
        "{}",
        result.stderr
    );
    assert!(result.stdout.is_empty());
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.origin_git(&["show-ref"]), before);
    assert_eq!(scenario.gh_state(), github);
}

#[test]
fn ending_a_pickup_does_not_delete_a_replaced_reservation() {
    let scenario = Scenario::new();
    let held = pickup_run_held_on_issue_7(&scenario);
    let replacement = scenario.origin_git(&["rev-parse", "main"]);
    scenario.origin_git(&[
        "update-ref",
        "refs/heads/thirdshift/pickup/7",
        replacement.trim(),
    ]);

    release(&scenario);
    let result = held.finish();

    assert!(
        result
            .stderr
            .contains("could not release Pickup reservation"),
        "{}",
        result.stderr
    );
    assert_eq!(
        scenario.origin_git(&["rev-parse", "refs/heads/thirdshift/pickup/7"]),
        replacement
    );
}

#[test]
fn a_reservation_push_rejection_fails_before_any_claim_or_session() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    let hook = scenario.origin_dir().join("hooks/pre-receive");
    write_executable(
        &hook,
        "#!/bin/sh\necho 'reservations forbidden' >&2\nexit 1\n",
    );
    let before = scenario.origin_git(&["show-ref"]);
    let github = scenario.gh_state();

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("could not reserve refs/heads/thirdshift/pickup/7"),
        "{}",
        result.stderr
    );
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.origin_git(&["show-ref"]), before);
    assert_eq!(scenario.gh_state(), github);
}

#[test]
fn an_uncertain_successful_push_is_retained_until_the_next_pass_proves_its_owner_died() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.agent_does_for(7, &agent_opens_pr(7, "main"));
    install_git_wrapper(&scenario, |git| {
        format!(
            r#"#!/bin/sh
if [ "$1" = push ] && [ ! -e '{once}' ]; then
  case "$*" in *--force-with-lease=refs/heads/thirdshift/pickup/7:*)
    touch '{once}'
    "{git}" "$@" || exit $?
    echo 'lost push acknowledgement' >&2
    exit 1
  ;; esac
fi
exec "{git}" "$@"
"#,
            once = scenario.path("lost-acknowledgement").display(),
        )
    });

    let failed = scenario.run(&["pickup"]);
    let reservation = scenario.origin_git(&["rev-parse", "refs/heads/thirdshift/pickup/7"]);
    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    assert!(
        failed.stderr.contains("check origin by hand"),
        "{}",
        failed.stderr
    );
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert_eq!(
        scenario.origin_git(&["rev-parse", "refs/heads/thirdshift/pickup/7"]),
        reservation
    );
    assert!(scenario.origin_log("issue-7").is_none());

    let retried = scenario.run(&["pickup"]);
    assert_eq!(retried.code, Some(0), "{}", retried.stderr);
    assert!(
        retried
            .stderr
            .contains("released orphaned reservation refs/heads/thirdshift/pickup/7"),
        "{}",
        retried.stderr
    );
    assert_eq!(scenario.claude_calls().len(), 1);
    assert!(
        scenario
            .launch_git(&["ls-remote", "origin", "refs/heads/thirdshift/pickup/7"])
            .is_empty()
    );
}

#[test]
fn an_interrupted_pickup_releases_its_reservation_after_ending_its_claim() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.agent_does(AGENT_WAITS_FOR_RELEASE);
    let mut held = scenario.run_until(&["pickup"], &[], "started");
    assert!(
        !scenario
            .origin_git(&["show-ref", "--heads", "thirdshift/pickup/7"])
            .is_empty()
    );

    held.signal("INT");
    release(&scenario);
    let result = held.finish();

    assert_ne!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario.origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup"]),
        ""
    );
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
}

/// What a skipped Pickup run says when the scenario's repository has no
/// Ready issue.
const NO_READY_ISSUE: &str = "thirdshift: no Ready issue on acme/widgets\n";

/// What a Pickup run says when it passed over each `ready-for-agent` issue
/// with one of `lines`, in order, and so found no Ready issue.
fn no_ready_issue_after(lines: &[&str]) -> String {
    let lines: String = lines
        .iter()
        .map(|line| format!("thirdshift: {line}\n"))
        .collect();
    lines + NO_READY_ISSUE
}

/// Assert the Pickup run was skipped with `reason` as its one line: exit 0,
/// that line alone on stderr after the one saying it is starting, nothing on stdout, and no session started.
fn assert_skipped(scenario: &Scenario, result: &RunResult, reason: &str) {
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(after_start(&result.stderr), reason);
    assert_eq!(result.stdout, "");
    assert!(scenario.claude_calls().is_empty(), "a session was started");
}

#[test]
fn an_issue_without_ready_for_agent_is_never_taken_and_with_no_ready_issue_the_pass_is_skipped() {
    let scenario = Scenario::new();
    scenario.issue_labelled(7, &["bug"]);
    scenario.issue_is(8, "OPEN");
    let github = scenario.gh_state();

    let result = scenario.run(&["pickup"]);

    assert_skipped(&scenario, &result, NO_READY_ISSUE);
    assert_eq!(scenario.gh_state(), github);
}

#[test]
fn a_closed_issue_labelled_ready_for_agent_is_not_taken() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.issue_is(7, "CLOSED");

    let result = scenario.run(&["pickup"]);

    assert_skipped(&scenario, &result, NO_READY_ISSUE);
}

#[test]
fn an_issue_that_also_has_a_label_that_makes_an_unready_ticket_is_not_taken() {
    // Whatever its case: GitHub's label names are case-insensitive.
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &["Needs-Info"]);

    let result = scenario.run(&["pickup"]);

    // The line names the label as thirdshift spells it.
    let passed_over = no_ready_issue_after(&["#7 labelled needs-info"]);
    assert_skipped(&scenario, &result, &passed_over);
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT, "Needs-Info"]);
}

#[test]
fn pickup_preflight_advice_uses_the_issue_url_only_before_the_first_claim() {
    for is_spec in [false, true] {
        for never_claimed in [false, true] {
            let scenario = Scenario::new();
            ready_issue(&scenario, 7, &[]);
            if is_spec {
                scenario.spec_has_tickets(7, &[(8, &[])]);
            }
            if !never_claimed {
                hand_back_spec(&scenario);
            }
            let path = scenario.path("manual-checkout");
            scenario.launch_git(&[
                "worktree",
                "add",
                "-b",
                "issue-7",
                path.to_str().unwrap(),
                "main",
            ]);
            let head = scenario.launch_git(&["rev-parse", "issue-7"]);
            let registrations = scenario.launch_git(&["worktree", "list", "--porcelain"]);

            let result = scenario.run(&["pickup"]);

            assert_eq!(result.code, Some(1), "{}", result.stderr);
            assert!(
                result
                    .stderr
                    .contains("the local branch issue-7 is not on origin"),
                "{}",
                result.stderr
            );
            assert!(
                result.stderr.contains("Occupied checkout"),
                "{}",
                result.stderr
            );
            let original = "rerun the original thirdshift command";
            let explicit = "run thirdshift https://github.com/acme/widgets/issues/7 from the Launch directory on the Base branch";
            assert!(
                result
                    .stderr
                    .contains(if never_claimed { explicit } else { original }),
                "{}",
                result.stderr
            );
            assert!(
                !result
                    .stderr
                    .contains(if never_claimed { original } else { explicit }),
                "{}",
                result.stderr
            );
            assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
            assert!(scenario.claude_calls().is_empty());
            assert_eq!(scenario.launch_git(&["rev-parse", "issue-7"]), head);
            assert_eq!(
                scenario.launch_git(&["worktree", "list", "--porcelain"]),
                registrations
            );
        }
    }
}

#[test]
fn an_issue_with_an_issue_branch_on_origin_is_not_taken() {
    for branch in ["issue-7", "issue-7-branch-2"] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        scenario.origin_has_branch(branch, "main", &["Earlier work"]);

        let result = scenario.run(&["pickup"]);

        let line = format!(
            "#7 started: {branch} is on origin and thirdshift never claimed it; run thirdshift https://github.com/acme/widgets/issues/7 to continue it"
        );
        assert_skipped(&scenario, &result, &no_ready_issue_after(&[&line]));
        assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT], "{branch}");
    }
}

#[test]
fn an_issue_with_a_pull_request_from_an_issue_branch_in_any_state_is_not_taken() {
    for state in ["OPEN", "MERGED", "CLOSED"] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        let pr = scenario.github_has_pr("issue-7", "main", state);

        let result = scenario.run(&["pickup"]);

        let line = format!(
            "#7 started: PR {pr} and thirdshift never claimed it; run thirdshift https://github.com/acme/widgets/issues/7 to continue it"
        );
        assert_skipped(&scenario, &result, &no_ready_issue_after(&[&line]));
        assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT], "{state}");
    }
}

#[test]
fn when_a_later_issue_is_ready_the_earlier_ones_lines_are_printed_and_it_is_taken() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    let pr = scenario.github_has_pr("issue-7", "main", "CLOSED");
    ready_issue(&scenario, 8, &["wontfix"]);
    ready_issue(&scenario, 9, &[IN_PROGRESS]);
    // Neither #7's Issue branch nor its pull request is one of #70's.
    ready_issue(&scenario, 70, &[]);
    scenario.agent_does_for(70, &agent_opens_pr(70, "main"));
    // Never looked at: the pass ends with the first Ready issue.
    ready_issue(&scenario, 71, &["needs-info"]);

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-70"), "ready for review");
    let url = scenario.issue_url(70);
    let lines = format!(
        "thirdshift: #7 started: PR {pr} and thirdshift never claimed it; run thirdshift https://github.com/acme/widgets/issues/7 to continue it\n\
         thirdshift: #8 labelled wontfix\n\
         thirdshift: #9 labelled in-progress\n\
         thirdshift: taking Ready issue #70 \"Issue 70\", as thirdshift {url} would\n"
    );
    assert!(
        after_start(&result.stderr).starts_with(&lines),
        "stderr: {}",
        result.stderr
    );
    assert!(!result.stderr.contains("#71"), "stderr: {}", result.stderr);
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert_eq!(scenario.issue_labels(70), NO_LABELS);
}

#[test]
fn a_spec_that_is_a_ready_issue_is_taken_and_its_tickets_get_no_lines() {
    // #7 is a Ticket of the Spec #20, numbered below it, and #21 one numbered
    // above it: both labelled `ready-for-agent`, as the Spec is.
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    ready_issue(&scenario, 20, &[]);
    ready_issue(&scenario, 21, &[]);
    scenario.spec_has_tickets(20, &[(7, &[]), (21, &[])]);
    scenario.agent_does_for(7, &agent_opens_pr(7, "issue-20"));
    scenario.agent_does_for(21, &agent_opens_pr(21, "issue-20"));

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-20"), "ready for review");
    let taking = format!(
        "thirdshift: taking Ready issue #20 \"Issue 20\", as thirdshift {} would\n",
        scenario.issue_url(20)
    );
    assert!(
        after_start(&result.stderr).starts_with(&taking),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(20), NO_LABELS);
    for ticket in [7, 21] {
        let pr = pr_from(&scenario, &format!("issue-{ticket}"));
        assert_eq!(pr["base"], "issue-20");
        assert_eq!(pr["state"], "MERGED");
    }
}

#[test]
fn an_issue_with_an_open_blocker_is_not_taken_and_with_that_blocker_closed_it_is() {
    let scenario = ready_ticket();
    scenario.issue_blocked_by(7, &[5, 6]);
    scenario.issue_is(5, "CLOSED");
    scenario.issue_is(6, "OPEN");

    let blocked = scenario.run(&["pickup"]);

    let passed_over = no_ready_issue_after(&["#7 blocked by #6"]);
    assert_skipped(&scenario, &blocked, &passed_over);
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);

    scenario.issue_is(6, "CLOSED");
    let unblocked = scenario.run(&["pickup"]);

    assert_ended_with_pr(
        &unblocked,
        &pr_from(&scenario, "issue-7"),
        "ready for review",
    );
}

#[test]
fn a_blocker_in_another_repository_is_named_with_its_repository_at_no_extra_request() {
    let blocked_by = |urls: serde_json::Value| {
        let scenario = ready_ticket();
        scenario.issue_blocked_by(7, &[5, 6]);
        let mut state = scenario.gh_state();
        state["issue_urls"] = urls;
        scenario.write_gh_state(&state);
        let result = scenario.run(&["pickup"]);
        (scenario, result)
    };
    let (local, local_result) = blocked_by(serde_json::json!({}));
    let (scenario, result) = blocked_by(serde_json::json!({
        "5": "https://github.com/other/widgets/issues/5",
        "6": "https://github.com/ACME/Widgets/issues/6",
    }));

    assert_skipped(
        &local,
        &local_result,
        &no_ready_issue_after(&["#7 blocked by #5, #6"]),
    );
    let passed_over = no_ready_issue_after(&["#7 blocked by other/widgets#5, #6"]);
    assert_skipped(&scenario, &result, &passed_over);
    assert_eq!(scenario.gh_calls(), local.gh_calls());
}

/// What a Pickup run says of #7 when it was labelled `ready-for-agent` too
/// recently to have settled.
const LABELLED_TOO_RECENTLY: &str =
    "#7 not settled: labelled ready-for-agent less than 5 minutes ago";

#[test]
fn an_issue_labelled_ready_for_agent_less_than_five_minutes_ago_is_not_taken() {
    let scenario = ready_ticket();
    // Its other labels, however recent, and an earlier `ready-for-agent`
    // don't count: only the last time `ready-for-agent` was applied does.
    scenario.issue_timeline(
        7,
        &[
            (TimelineEvent::Labelled(READY_FOR_AGENT), 60),
            (TimelineEvent::Labelled(READY_FOR_AGENT), 4),
            (TimelineEvent::Labelled("bug"), 1),
        ],
    );

    let result = scenario.run(&["pickup"]);

    let passed_over = no_ready_issue_after(&[LABELLED_TOO_RECENTLY]);
    assert_skipped(&scenario, &result, &passed_over);
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
}

#[test]
fn an_issue_labelled_ready_for_agent_more_than_five_minutes_ago_is_taken() {
    let scenario = ready_ticket();
    scenario.issue_timeline(
        7,
        &[
            (TimelineEvent::Labelled(READY_FOR_AGENT), 6),
            (TimelineEvent::Labelled("bug"), 1),
        ],
    );

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
}

#[test]
fn pickup_wait_in_the_user_config_shortens_lengthens_or_disables_settling() {
    for (wait, ago, taken) in [(1, 2, true), (30, 6, false), (0, 0, true)] {
        for (event, shaped) in [
            (
                TimelineEvent::Labelled(READY_FOR_AGENT),
                "labelled ready-for-agent",
            ),
            (TimelineEvent::SubIssueAdded, "a sub-issue added or removed"),
            (
                TimelineEvent::SubIssueRemoved,
                "a sub-issue added or removed",
            ),
            (
                TimelineEvent::BlockedByAdded,
                "a \"blocked by\" link added or removed",
            ),
            (
                TimelineEvent::BlockedByRemoved,
                "a \"blocked by\" link added or removed",
            ),
        ] {
            let scenario = ready_ticket();
            scenario.user_config_is(&format!("[pickup]\nwait_minutes = {wait}\n"));
            scenario.issue_timeline(
                7,
                &[
                    (TimelineEvent::Labelled(READY_FOR_AGENT), 600),
                    (event, ago),
                ],
            );

            let result = scenario.run(&["pickup"]);

            if taken {
                assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
            } else {
                let line = format!("#7 not settled: {shaped} less than {wait} minutes ago");
                assert_skipped(&scenario, &result, &no_ready_issue_after(&[&line]));
                assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
            }
        }
    }
}

#[test]
fn zero_pickup_wait_ignores_server_timestamps_ahead_of_local_clock() {
    let scenario = ready_ticket();
    scenario.user_config_is("[pickup]\nwait_minutes = 0\n");
    scenario.issue_timeline(7, &[(TimelineEvent::Labelled(READY_FOR_AGENT), -1)]);

    let result = scenario.run(&["pickup"]);

    assert_eq!(
        scenario.claude_calls().len(),
        1,
        "Pickup did not dispatch with zero wait:\n{}",
        result.stderr
    );
    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
}

#[test]
fn a_spec_labelled_long_ago_whose_sub_issues_or_blockers_changed_less_than_five_minutes_ago_is_not_taken()
 {
    for (event, changed) in [
        (TimelineEvent::SubIssueAdded, "a sub-issue"),
        (TimelineEvent::SubIssueRemoved, "a sub-issue"),
        (TimelineEvent::BlockedByAdded, "a \"blocked by\" link"),
        (TimelineEvent::BlockedByRemoved, "a \"blocked by\" link"),
    ] {
        let scenario = ready_spec("");
        scenario.issue_timeline(
            7,
            &[
                (TimelineEvent::Labelled(READY_FOR_AGENT), 600),
                (TimelineEvent::SubIssueAdded, 590),
                (event, 4),
            ],
        );

        let result = scenario.run(&["pickup"]);

        let line = format!("#7 not settled: {changed} added or removed less than 5 minutes ago");
        assert_skipped(&scenario, &result, &no_ready_issue_after(&[&line]));
        assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    }
}

/// What a Pickup run says of #7 when it is a Spec whose Tickets are all
/// closed, with nothing started on it.
const EVERY_TICKET_CLOSED: &str = "#7 every Ticket is closed";

/// An open issue labelled `ready-for-agent`, #7, that is a Spec whose
/// Tickets, #5 and #6, are both closed, with no Spec branch.
fn spec_with_every_ticket_closed() -> Scenario {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.spec_has_tickets(7, &[(5, &[]), (6, &[])]);
    scenario.issue_is(5, "CLOSED");
    scenario.issue_is(6, "CLOSED");
    scenario
}

fn hand_back_spec(scenario: &Scenario) {
    scenario.issue_timeline(
        7,
        &[
            (TimelineEvent::Labelled(IN_PROGRESS), 90),
            (TimelineEvent::Unlabelled(IN_PROGRESS), 61),
            (TimelineEvent::Labelled(READY_FOR_AGENT), 60),
        ],
    );
}

#[test]
fn pickup_continues_an_all_closed_spec_through_review_and_delivery() {
    for open_pr in [false, true] {
        let scenario = spec_with_every_ticket_closed();
        scenario.origin_has_branch("issue-7", "main", &["Landed Tickets"]);
        let existing_pr = open_pr.then(|| scenario.github_has_pr("issue-7", "main", "OPEN"));
        hand_back_spec(&scenario);

        let result = scenario.run(&["pickup"]);

        let pr = pr_from(&scenario, "issue-7");
        assert_ended_with_pr(&result, &pr, "ready for review");
        assert_eq!(sessions(&scenario), ["7"], "no Ticket may run again");
        assert_eq!(scenario.claude_calls()[0]["branch"], "issue-7");
        assert_eq!(pr["isDraft"], false);
        if let Some(url) = existing_pr {
            assert_eq!(pr["url"], url);
        }
        assert_eq!(scenario.issue_labels(7), NO_LABELS);
        assert_eq!(
            scenario.origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup"]),
            ""
        );
        assert!(
            result.stderr.contains("labelling #7 in-progress"),
            "{}",
            result.stderr
        );
    }
}

#[test]
fn an_all_closed_spec_continues_its_latest_numbered_branch() {
    let scenario = spec_with_every_ticket_closed();
    scenario.origin_has_branch("issue-7", "main", &["First attempt"]);
    scenario.github_has_pr("issue-7", "main", "MERGED");
    scenario.origin_has_branch("issue-7-branch-3", "main", &["Landed Tickets"]);
    let url = scenario.github_has_pr("issue-7-branch-3", "main", "OPEN");
    hand_back_spec(&scenario);

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(
        &result,
        &pr_from(&scenario, "issue-7-branch-3"),
        "ready for review",
    );
    assert_eq!(result.stdout, format!("{url}\n"));
    assert_eq!(sessions(&scenario), ["7"]);
    assert_eq!(scenario.claude_calls()[0]["branch"], "issue-7-branch-3");
}

#[test]
fn an_all_closed_spec_still_requires_a_resumable_latest_branch_and_a_hand_back() {
    for case in [
        "no branch",
        "PR only",
        "CLOSED",
        "MERGED",
        "newer finished",
        "no hand-back",
    ] {
        let scenario = spec_with_every_ticket_closed();
        if case != "no branch" && case != "PR only" {
            scenario.origin_has_branch("issue-7", "main", &["Landed Tickets"]);
        }
        match case {
            "PR only" => {
                scenario.github_has_pr("issue-7", "main", "OPEN");
            }
            "CLOSED" | "MERGED" => {
                scenario.github_has_pr("issue-7", "main", "OPEN");
                scenario.github_has_pr("issue-7", "main", case);
            }
            "newer finished" => {
                scenario.github_has_pr("issue-7", "main", "OPEN");
                scenario.github_has_pr("issue-7-branch-2", "main", "MERGED");
            }
            _ => {}
        }
        if case != "no hand-back" {
            hand_back_spec(&scenario);
        }
        let github = scenario.gh_state();

        let result = scenario.run(&["pickup"]);

        let reason = if case == "no hand-back" {
            "#7 started: issue-7 is on origin and thirdshift never claimed it; run thirdshift https://github.com/acme/widgets/issues/7 to continue it"
        } else {
            EVERY_TICKET_CLOSED
        };
        assert_skipped(&scenario, &result, &no_ready_issue_after(&[reason]));
        assert_eq!(scenario.gh_state(), github, "{case}");
    }
}

/// Change GitHub after the candidate response has been sampled, so the
/// following Tickets read sees a different state through the real CLI.
fn after_spec_candidate(scenario: &Scenario, change: &str) {
    fs::create_dir_all(scenario.path("bin/real")).unwrap();
    fs::rename(scenario.path("bin/gh"), scenario.path("bin/real/gh")).unwrap();
    write_executable(
        &scenario.path("bin/gh"),
        &format!(
            r#"#!/bin/sh
real="$(dirname "$0")/real/gh"
case "$*" in
'api graphql '*timelineItems*)
    "$real" "$@" > "$TMPDIR/spec-candidate" || exit $?
    if [ ! -f "$TMPDIR/spec-changed" ]; then
        touch "$TMPDIR/spec-changed"
        {change}
    fi
    cat "$TMPDIR/spec-candidate"
    exit 0
    ;;
esac
exec "$real" "$@"
"#
        ),
    );
}

#[test]
fn tickets_closing_between_reads_or_after_reservation_follow_the_continuation_rule() {
    for after_reservation in [false, true] {
        for branch in [false, true] {
            let scenario = spec_with_every_ticket_closed();
            scenario.issue_is(5, "OPEN");
            scenario.issue_is(6, "OPEN");
            if branch {
                scenario.origin_has_branch("issue-7", "main", &["Landed Tickets"]);
                hand_back_spec(&scenario);
            }
            if after_reservation {
                install_git_wrapper(&scenario, |git| {
                    format!(
                        r#"#!/bin/sh
"{git}" "$@" || exit $?
case "$*" in
push*' '[0-9a-f]*:refs/heads/thirdshift/pickup/7)
    gh fake issue 5 CLOSED
    gh fake issue 6 CLOSED
    ;;
esac
"#
                    )
                });
            } else {
                after_spec_candidate(
                    &scenario,
                    "\"$real\" fake issue 5 CLOSED\n\"$real\" fake issue 6 CLOSED",
                );
            }

            let result = scenario.run(&["pickup"]);

            if branch {
                assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
                assert_eq!(sessions(&scenario), ["7"]);
            } else {
                assert_eq!(result.code, Some(0), "{}", result.stderr);
                assert!(scenario.claude_calls().is_empty(), "a session was started");
                let reason = if after_reservation {
                    unreservable(7)
                } else {
                    format!("thirdshift: {EVERY_TICKET_CLOSED}\n")
                };
                assert!(result.stderr.contains(&reason), "{}", result.stderr);
                assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
            }
            assert_eq!(
                scenario.origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup"]),
                ""
            );
        }
    }
}

#[test]
fn an_all_closed_spec_with_an_empty_later_ticket_read_is_still_passed_over() {
    let scenario = spec_with_every_ticket_closed();
    scenario.origin_has_branch("issue-7", "main", &["Landed Tickets"]);
    hand_back_spec(&scenario);
    after_spec_candidate(&scenario, "\"$real\" fake sub-issues 7 '[]'");

    let result = scenario.run(&["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        &no_ready_issue_after(&[EVERY_TICKET_CLOSED]),
    );
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert_eq!(
        scenario
            .gh_calls_of("pr", "list")
            .iter()
            .filter(|args| args.iter().any(|arg| arg == "head:issue-7"))
            .count(),
        1
    );
}

#[test]
fn an_all_closed_spec_losing_its_branch_after_reservation_is_not_dispatched() {
    let scenario = spec_with_every_ticket_closed();
    scenario.origin_has_branch("issue-7", "main", &["Landed Tickets"]);
    hand_back_spec(&scenario);
    install_git_wrapper(&scenario, |git| {
        format!(
            r#"#!/bin/sh
"{git}" "$@" || exit $?
case "$*" in
push*' '[0-9a-f]*:refs/heads/thirdshift/pickup/7)
    "{git}" push origin :refs/heads/issue-7 ;;
esac
"#
        )
    });

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(scenario.claude_calls().is_empty());
    assert!(
        result.stderr.contains(&unreservable(7)),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert_eq!(
        scenario.origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup"]),
        ""
    );
}

#[test]
fn pickup_rechecks_the_spec_branch_when_tickets_close_during_refresh() {
    let scenario = spec_with_every_ticket_closed();
    scenario.issue_is(5, "OPEN");
    scenario.origin_has_branch("issue-7", "main", &["Landed Tickets"]);
    hand_back_spec(&scenario);
    let wrapper = scenario.path("bin/gh");
    let delegate = scenario.path("bin/real/gh");
    fs::create_dir_all(delegate.parent().unwrap()).unwrap();
    fs::rename(&wrapper, &delegate).unwrap();
    write_executable(
        &wrapper,
        r#"#!/bin/sh
set -eu
real="$(dirname "$0")/real/gh"
case "$*" in
    'api graphql '*"subIssues { totalCount }"*)
        if [ -e "$TMPDIR/first-ticket-read" ] && [ ! -e "$TMPDIR/closed-on-refresh" ]; then
            git --git-dir="$PICKUP_TEST_ORIGIN" update-ref -d refs/heads/issue-7
            "$real" fake issue 5 CLOSED
            touch "$TMPDIR/closed-on-refresh"
        else
            touch "$TMPDIR/first-ticket-read"
        fi
        ;;
esac
exec "$real" "$@"
"#,
    );
    let origin = scenario.origin_dir();
    let result = scenario.run_with_env(
        &["pickup"],
        &[("PICKUP_TEST_ORIGIN", origin.to_str().unwrap())],
    );
    assert!(
        scenario.path("tmp/closed-on-refresh").exists(),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains(&unreservable(7)),
        "{}",
        result.stderr
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
}

#[test]
fn a_spec_whose_tickets_are_all_closed_is_passed_over_and_the_next_ready_issue_is_taken() {
    let scenario = spec_with_every_ticket_closed();
    ready_issue(&scenario, 9, &[]);
    scenario.agent_does_for(9, &agent_opens_pr(9, "main"));

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-9"), "ready for review");
    let lines = format!(
        "thirdshift: {EVERY_TICKET_CLOSED}\n\
         thirdshift: taking Ready issue #9 \"Issue 9\", as thirdshift {} would\n",
        scenario.issue_url(9)
    );
    assert!(
        after_start(&result.stderr).starts_with(&lines),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert_eq!(scenario.issue_labels(9), NO_LABELS);
    assert_eq!(sessions(&scenario), ["9"]);
}

#[test]
fn with_only_a_spec_whose_tickets_are_all_closed_the_pass_is_skipped_changing_nothing() {
    let scenario = spec_with_every_ticket_closed();
    scenario.user_config_is(EMAIL_ALWAYS);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let github = scenario.gh_state();

    let result = run_with_resend(&scenario, &resend, &["pickup"]);

    let passed_over = no_ready_issue_after(&[EVERY_TICKET_CLOSED]);
    assert_skipped(&scenario, &result, &passed_over);
    assert_eq!(scenario.gh_state(), github);
    assert!(resend.requests().is_empty());
}

#[test]
fn a_spec_with_one_ticket_still_open_is_taken() {
    let scenario = ready_spec("");
    scenario.issue_is(8, "CLOSED");

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert_eq!(scenario.issue_labels(7), NO_LABELS);
    assert_eq!(sessions(&scenario), ["9", "7"]);
}

/// An open issue labelled `ready-for-agent`, #7, that is a Spec whose only
/// Ticket, #8, is labelled `needs-info`, and whose session would open its PR
/// into the Spec branch.
fn spec_with_an_unready_ticket() -> Scenario {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.spec_has_tickets(7, &[(8, &[])]);
    scenario.issue_labelled(8, &["needs-info"]);
    scenario.agent_does_for(8, &agent_opens_pr(8, "issue-7"));
    scenario
}

#[test]
fn a_spec_whose_only_open_ticket_is_unready_is_passed_over_changing_nothing() {
    let scenario = spec_with_an_unready_ticket();
    scenario.user_config_is(EMAIL_ALWAYS);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let github = scenario.gh_state();

    let result = run_with_resend(&scenario, &resend, &["pickup"]);

    let passed_over =
        no_ready_issue_after(&["#7 has no Ticket that can start: #8 labelled needs-info"]);
    assert_skipped(&scenario, &result, &passed_over);
    assert_eq!(scenario.gh_state(), github);
    assert_eq!(
        scenario.origin_log("issue-7"),
        None,
        "the Spec branch was pushed"
    );
    assert!(resend.requests().is_empty());
}

#[test]
fn a_spec_whose_open_tickets_are_all_blocked_names_why_each_cant_start() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.spec_has_tickets(7, &[(8, &[9]), (9, &[]), (10, &[30])]);
    scenario.issue_labelled(9, &["ready-for-human"]);
    let github = scenario.gh_state();

    let result = scenario.run(&["pickup"]);

    let passed_over = no_ready_issue_after(&[
        "#7 has no Ticket that can start: #8 blocked by #9; #9 labelled ready-for-human; \
         #10 blocked by #30 (outside the Spec)",
    ]);
    assert_skipped(&scenario, &result, &passed_over);
    assert_eq!(scenario.gh_state(), github);
}

#[test]
fn a_spec_with_one_startable_ticket_and_one_unready_ticket_is_taken() {
    let scenario = ready_spec("");
    scenario.issue_labelled(8, &[READY_FOR_AGENT, "needs-info"]);

    let result = scenario.run(&["pickup"]);

    assert!(
        result.stderr.contains("taking Ready issue #7 \"Issue 7\""),
        "stderr: {}",
        result.stderr
    );
    // Ticket #8 only waits, so the Spec run hands its Spec back.
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert_eq!(sessions(&scenario), ["9"]);
}

#[test]
fn a_waiting_spec_is_passed_over_until_its_ticket_can_start_then_continued() {
    let scenario = ready_spec("");
    scenario.issue_labelled(8, &["needs-info"]);
    let waited = scenario.run(&["pickup"]);
    assert_eq!(waited.code, Some(1), "stderr: {}", waited.stderr);
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    // The Claim and its hand-back, as thirdshift's label edits recorded them,
    // moved an hour back so the Spec has settled.
    let mut gh = scenario.gh_state();
    let events = gh["timeline"]["7"].as_array_mut().unwrap();
    let names: Vec<_> = events
        .iter()
        .map(|event| format!("{} {}", event["event"], event["label"]))
        .collect();
    assert_eq!(
        names,
        [
            r#""unlabeled" "ready-for-agent""#,
            r#""labeled" "in-progress""#,
            r#""unlabeled" "in-progress""#,
            r#""labeled" "ready-for-agent""#
        ]
    );
    for event in events {
        let at = chrono::DateTime::parse_from_rfc3339(event["at"].as_str().unwrap()).unwrap();
        let earlier = at - chrono::TimeDelta::hours(1);
        event["at"] = earlier.format("%Y-%m-%dT%H:%M:%SZ").to_string().into();
    }
    scenario.write_gh_state(&gh);

    let passed_over = scenario.run(&["pickup"]);
    assert_eq!(
        after_start(&passed_over.stderr),
        no_ready_issue_after(&["#7 has no Ticket that can start: #8 labelled needs-info"])
    );

    scenario.issue_labelled(8, &[READY_FOR_AGENT]);
    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert_eq!(scenario.issue_labels(7), NO_LABELS);
    assert_eq!(sessions(&scenario), ["9", "8", "7"]);
}

#[test]
fn a_handed_back_spec_with_no_startable_ticket_is_passed_over() {
    let scenario = spec_with_an_unready_ticket();
    scenario.origin_has_branch("issue-7", "main", &["Earlier Spec run"]);
    scenario.issue_timeline(
        7,
        &[
            (TimelineEvent::Labelled(IN_PROGRESS), 90),
            (TimelineEvent::Unlabelled(IN_PROGRESS), 61),
            (TimelineEvent::Labelled(READY_FOR_AGENT), 60),
        ],
    );
    let github = scenario.gh_state();

    let result = scenario.run(&["pickup"]);

    let passed_over =
        no_ready_issue_after(&["#7 has no Ticket that can start: #8 labelled needs-info"]);
    assert_skipped(&scenario, &result, &passed_over);
    assert_eq!(scenario.gh_state(), github);
}

#[test]
fn once_its_ticket_is_no_longer_unready_the_next_pass_takes_the_spec() {
    let scenario = spec_with_an_unready_ticket();
    let passed_over = scenario.run(&["pickup"]);
    assert_eq!(
        after_start(&passed_over.stderr),
        no_ready_issue_after(&["#7 has no Ticket that can start: #8 labelled needs-info"])
    );

    scenario.issue_labelled(8, &[READY_FOR_AGENT]);
    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert_eq!(scenario.issue_labels(7), NO_LABELS);
    assert_eq!(sessions(&scenario), ["8", "7"]);
}

/// A Ready issue, #7, that is a Spec with two Tickets that don't block each
/// other, #8 and #9. Each Ticket's session opens its PR into the Spec branch,
/// #9's after doing `before_ticket_9`.
fn ready_spec(before_ticket_9: &str) -> Scenario {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.spec_has_tickets(7, &[(8, &[]), (9, &[])]);
    scenario.agent_does_for(8, &agent_opens_pr(8, "issue-7"));
    scenario.agent_does_for(
        9,
        &format!("{before_ticket_9}\n{}", agent_opens_pr(9, "issue-7")),
    );
    scenario
}

/// A Ready issue, #7, with no sub-issues, whose session opens its PR into
/// `main`.
fn ready_ticket() -> Scenario {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.agent_does_for(7, &agent_opens_pr(7, "main"));
    scenario
}

/// The issue number each agent session was for, the first Issue URL its
/// prompt names, in order.
fn sessions(scenario: &Scenario) -> Vec<String> {
    scenario
        .claude_calls()
        .iter()
        .map(|call| {
            let prompt = call["prompt"].as_str().unwrap();
            let (_, after) = prompt.split_once("/issues/").unwrap();
            after.chars().take_while(char::is_ascii_digit).collect()
        })
        .collect()
}

#[test]
fn a_ready_issue_with_sub_issues_is_run_as_a_spec_run_and_ends_as_that_spec_run_does() {
    let scenario = ready_spec("");

    let result = scenario.run(&["pickup"]);

    let spec_pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(&result, &spec_pr, "ready for review");
    assert_eq!(spec_pr["base"], "main");
    assert_eq!(spec_pr["state"], "OPEN");
    assert_eq!(spec_pr["isDraft"], false);
    assert_eq!(scenario.issue_labels(7), NO_LABELS);
    let mut sessions = sessions(&scenario);
    assert_eq!(sessions.pop().as_deref(), Some("7"), "the Spec review");
    sessions.sort();
    assert_eq!(sessions, ["8", "9"]);
    for ticket in [8, 9] {
        let pr = pr_from(&scenario, &format!("issue-{ticket}"));
        assert_eq!(pr["base"], "issue-7");
        assert_eq!(pr["state"], "MERGED");
    }
    scenario.assert_cleaned_up("issue-7");
}

#[test]
fn a_dispatched_run_that_fails_fails_the_pickup_run_as_a_failed_run_does() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.agent_does_for(7, "echo work > work.txt\nexit 1");

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "");
    let last = *before_command_log(&result.stderr).last().unwrap();
    assert!(
        last.starts_with("thirdshift: session trace: ") && last.ends_with("-implement.logs.jsonl"),
        "stderr: {}",
        result.stderr
    );
    assert!(scenario.origin_log("issue-7").is_some(), "work not pushed");
}

#[test]
fn parallel_reaches_a_dispatched_spec_run() {
    // #9's session only succeeds if #8 landed on the Spec branch before it
    // started, as it has only when the Tickets run one at a time.
    let scenario = ready_spec("test -f issue-8.txt");

    let result = scenario.run(&["pickup", "parallel", "1"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert_eq!(sessions(&scenario), ["8", "9", "7"]);
}

#[test]
fn parallel_is_ignored_without_error_for_an_issue_that_is_not_a_spec() {
    for flag in ["parallel", "--parallel"] {
        let scenario = ready_ticket();

        let result = scenario.run(&["pickup", flag, "2"]);

        assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    }
}

#[test]
fn merge_reaches_the_dispatched_run() {
    let scenario = ready_ticket();

    let result = scenario.run(&["pickup", "merge"]);

    let pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(&result, &pr, "merged");
    assert_eq!(pr["state"], "MERGED");
}

#[test]
fn pickup_merge_always_obeys_the_self_merge_check_without_a_merge_label() {
    for (check_exit, state, outcome) in [
        (
            1,
            "OPEN",
            "ready for review waiting for Self-merge check held: pickup hold",
        ),
        (0, "MERGED", "merged"),
    ] {
        let scenario = ready_ticket();
        scenario.origin_has_commit(
            "main",
            "check",
            &format!("#!/bin/sh\necho pickup hold\nexit {check_exit}\n"),
            "Add check",
        );
        scenario.user_config_is(
            "[merge]\nalways = true\nself_merge_check = { \"acme/widgets\" = \"check\" }\n",
        );

        let result = scenario.run(&["pickup"]);

        let pr = pr_from(&scenario, "issue-7");
        assert_ended_with_pr(&result, &pr, outcome);
        assert_eq!(pr["state"], state, "{}", result.stderr);
        assert_eq!(pr["isDraft"], false);
        assert!(
            result
                .stderr
                .contains(&format!("Self-merge check \"check\" exited {check_exit}")),
            "{}",
            result.stderr
        );
        assert_eq!(
            scenario.gh_calls_of("pr", "merge").len(),
            usize::from(check_exit == 0)
        );
    }
}

#[test]
fn pickup_leaves_an_open_self_merge_check_hold_for_the_day_shift() {
    let scenario = ready_ticket();
    scenario.origin_has_commit(
        "main",
        "check",
        "#!/bin/sh\necho Day shift decides\nexit 1\n",
        "Add check",
    );
    scenario.user_config_is(
        "[merge]\nalways = true\nself_merge_check = { \"acme/widgets\" = \"check\" }\n",
    );
    let held = scenario.run(&["pickup"]);
    let pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(
        &held,
        &pr,
        "ready for review waiting for Self-merge check held: Day shift decides",
    );
    let held_url = pr["url"].as_str().unwrap();
    let held_head = scenario.origin_git(&["rev-parse", "issue-7"]);

    ready_issue(&scenario, 7, &[]);
    scenario.issue_timeline(
        7,
        &[
            (TimelineEvent::Labelled(IN_PROGRESS), 90),
            (TimelineEvent::Unlabelled(IN_PROGRESS), 61),
            (TimelineEvent::Labelled(READY_FOR_AGENT), 60),
        ],
    );
    ready_issue(&scenario, 8, &[]);
    scenario.agent_does_for(8, &agent_opens_pr(8, "main"));

    fs::create_dir_all(scenario.path("home/.thirdshift/logs/acme/unrelated/activity.log")).unwrap();
    let pr_lists_for_held_issue = || {
        scenario
            .gh_calls_of("pr", "list")
            .iter()
            .filter(|args| args.iter().any(|arg| arg == "head:issue-7"))
            .count()
    };
    let prior_pr_lists = pr_lists_for_held_issue();

    let later = scenario.run(&["pickup", "no-merge"]);

    assert_eq!(later.code, Some(0), "{}", later.stderr);
    assert!(
        later.stderr.contains(&format!(
            "#7 waits for the Day shift on PR {held_url}: Self-merge check held: Day shift decides"
        )),
        "{}",
        later.stderr
    );
    assert_eq!(sessions(&scenario), ["7", "8"], "{}", later.stderr);
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert_eq!(scenario.origin_git(&["rev-parse", "issue-7"]), held_head);
    assert_eq!(pr_from(&scenario, "issue-7")["state"], "OPEN");
    assert_eq!(pr_lists_for_held_issue() - prior_pr_lists, 1);
}

const RED: &str = r#"[{"name": "test", "conclusion": "failure"}]"#;

const GREEN: &str = r#"[{"name": "test", "conclusion": "success"}]"#;

/// A Ready issue, #7, whose Run opens its PR with `test` red on its head and
/// on `main`: an Inherited failure. The agent for the Base fix issue, #8, the
/// next issue, fixes it.
fn ready_ticket_that_inherits_a_failure() -> Scenario {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.agent_does_for(
        7,
        &format!(
            r#"{}
gh fake checks "$(git rev-parse HEAD)" '{RED}'
gh fake checks "$(git rev-parse origin/main)" '{RED}'
"#,
            agent_opens_pr(7, "main")
        ),
    );
    scenario.agent_does_for(
        8,
        &format!(
            r#"
echo "fixed" > ci-fix.txt
git add ci-fix.txt
git commit -q -m "Fix CI on main"
gh pr create --base main --head issue-8 --title "Fix CI on main" --body "Closes #8"
gh fake checks "$(git rev-parse HEAD)" '{GREEN}'
"#
        ),
    );
    scenario
}

#[test]
fn base_fix_reaches_the_dispatched_run() {
    let scenario = ready_ticket_that_inherits_a_failure();

    let result = scenario.run(&["pickup", "base-fix"]);

    assert!(
        result.stderr.contains(
            "thirdshift: starting Base fix #8 into main: https://github.com/acme/widgets/issues/8\n",
        ),
        "stderr: {}",
        result.stderr
    );
    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert_eq!(pr_from(&scenario, "issue-8")["state"], "MERGED");
}

#[test]
fn a_run_that_fails_on_an_inherited_failure_offers_the_command_that_retries_its_issue_by_hand() {
    let scenario = ready_ticket_that_inherits_a_failure();

    let result = scenario.run(&["pickup", "merge", "parallel", "2", "base", "main"]);

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    // Not a Spec, so without the `parallel` that would fail its Run by hand.
    let retry = format!("thirdshift {} merge base-fix\n", scenario.issue_url(7));
    assert!(result.stderr.contains(&retry), "stderr: {}", result.stderr);
}

#[test]
fn base_makes_the_named_branch_the_dispatched_runs_base_branch_whatever_is_checked_out() {
    for (flag, detached) in [("base", false), ("--base", true)] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        scenario.agent_does_for(7, &agent_opens_pr(7, "develop"));
        scenario.origin_has_branch("develop", "main", &["Develop work"]);
        if detached {
            scenario.launch_git(&["checkout", "-q", "--detach"]);
        }
        let checked_out = scenario.launch_git(&["branch", "--show-current"]);

        let result = scenario.run(&["pickup", flag, "develop"]);

        let pr = pr_from(&scenario, "issue-7");
        assert_ended_with_pr(&result, &pr, "ready for review");
        assert_eq!(pr["base"], "develop", "detached: {detached}");
        assert_eq!(
            scenario.origin_log("issue-7").unwrap(),
            ["Work on 7", "Develop work", "Initial commit"],
            "detached: {detached}"
        );
        assert_eq!(
            scenario.launch_git(&["branch", "--show-current"]),
            checked_out
        );
        scenario.assert_cleaned_up("issue-7");
    }
}

#[test]
fn base_makes_the_named_branch_the_dispatched_spec_runs_base_branch() {
    let scenario = ready_spec("");
    scenario.origin_has_branch("develop", "main", &["Develop work"]);

    let result = scenario.run(&["pickup", "base", "develop", "merge"]);

    let spec_pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(&result, &spec_pr, "merged");
    assert_eq!(spec_pr["base"], "develop");
    assert_eq!(
        scenario.origin_file("develop", "issue-8.txt").as_deref(),
        Some("8\n")
    );
    assert!(scenario.origin_file("main", "issue-8.txt").is_none());
}

/// Assert the Pickup run was stopped by a preflight check with `message`,
/// exit 1, before any work: no session or issue read/change. Quota admission
/// may have checked the resource and authenticated account first.
fn assert_stopped_by_preflight(scenario: &Scenario, result: &RunResult, message: &str) {
    scenario.assert_rejected_before_any_work(result, message);
    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    let calls = scenario.gh_calls();
    assert!(
        calls.is_empty()
            || calls
                == [
                    vec!["api", "rate_limit"],
                    vec!["api", "user", "--hostname", "github.com"]
                ],
        "GitHub work beyond quota admission: {calls:?}"
    );
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
}

#[test]
fn a_detached_head_without_base_stops_the_pass_before_any_label_changes() {
    let scenario = ready_ticket();
    scenario.launch_git(&["checkout", "-q", "--detach"]);

    let result = scenario.run(&["pickup"]);

    assert_stopped_by_preflight(
        &scenario,
        &result,
        "thirdshift: HEAD is detached; check out the branch the work should be based on, \
         or name it with base <branch>\n",
    );
}

#[test]
fn a_base_branch_ahead_of_origin_stops_the_pass_before_any_label_changes() {
    let scenario = ready_ticket();
    scenario.commit_locally("local.txt", "local\n", "Local work");

    let result = scenario.run(&["pickup"]);

    assert_stopped_by_preflight(
        &scenario,
        &result,
        "local main is 1 commit(s) ahead of origin/main; push them first",
    );
}

#[test]
fn a_named_branch_that_is_not_on_origin_stops_the_pass_before_any_label_changes() {
    let scenario = ready_ticket();

    let result = scenario.run(&["pickup", "base", "nowhere"]);

    assert_stopped_by_preflight(
        &scenario,
        &result,
        "base branch nowhere does not exist on origin or locally; \
         create or obtain that branch first, or select a valid Base branch",
    );
}

#[test]
fn a_missing_git_identity_stops_the_pass_before_any_label_changes() {
    let scenario = ready_ticket();
    scenario.git_email_is(None);

    let result = scenario.run(&["pickup"]);

    assert_stopped_by_preflight(&scenario, &result, "git user.email is not set");
}

#[test]
fn an_origin_that_is_not_on_github_stops_the_pass_before_any_label_changes() {
    let scenario = ready_ticket();
    scenario.set_origin_url("https://gitlab.com/acme/widgets.git");

    let result = scenario.run(&["pickup"]);

    assert_stopped_by_preflight(
        &scenario,
        &result,
        "origin https://gitlab.com/acme/widgets.git is not a GitHub repository",
    );
}

/// What a skipped Pickup run or Architect run says when one other Command is
/// running on the scenario's repository, at the default Command limit.
const AT_THE_COMMAND_LIMIT: &str = "thirdshift: at the Command limit on acme/widgets: 1 Command is running, pass.command_limit is 1\n";

/// A script in which the agent touches `started` in the scenario root, then
/// waits there until the test touches `release`, or until the scenario is
/// gone, as after a test that failed while holding it.
const AGENT_WAITS_FOR_RELEASE: &str = r#"
root=$(dirname "$FAKE_CLAUDE_RECORD")
touch "$root/started"
while [ -d "$root" ] && [ ! -e "$root/release" ]; do sleep 0.05; done
"#;

/// Let an agent held by [`AGENT_WAITS_FOR_RELEASE`] go on.
fn release(scenario: &Scenario) {
    fs::write(scenario.path("release"), "").unwrap();
}

#[test]
fn a_pickup_run_is_skipped_while_an_architect_run_on_the_repository_is_still_running() {
    let scenario = Scenario::new();
    scenario.agent_does(AGENT_WAITS_FOR_RELEASE);
    let architect = scenario.run_until(&["architect", "--plan-only"], &[], "started");
    // Labelled only now, as a Ready issue would have skipped the Architect
    // run.
    ready_issue(&scenario, 7, &[]);
    let (github, gh_calls) = (scenario.gh_state(), scenario.gh_calls());

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(after_start(&result.stderr), AT_THE_COMMAND_LIMIT);
    assert_eq!(result.stdout, "");
    assert_eq!(scenario.claude_calls().len(), 1, "a session was started");
    assert_eq!(scenario.gh_state(), github);
    assert_eq!(
        scenario.gh_calls(),
        [gh_calls, vec![vec!["api".into(), "rate_limit".into()]]].concat()
    );
    assert_eq!(scenario.entries("work"), [REPO, "widgets-architect"]);
    release(&scenario);
    architect.finish();
}

#[test]
fn a_pickup_run_or_an_architect_run_is_skipped_while_a_pickup_runs_dispatched_run_is_still_going() {
    for (second, starting) in [
        ("pickup", "Pickup run starting"),
        ("architect", "Architect run starting"),
    ] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        ready_issue(&scenario, 9, &[]);
        scenario.agent_does_for(
            7,
            &format!("{AGENT_WAITS_FOR_RELEASE}{}", agent_opens_pr(7, "main")),
        );
        let first = scenario.run_until(&["pickup"], &[], "started");
        let (github, gh_calls) = (scenario.gh_state(), scenario.gh_calls());

        let skipped = scenario.run(&[second]);

        assert_eq!(skipped.code, Some(0), "stderr: {}", skipped.stderr);
        assert_eq!(
            support::after_start(&skipped.stderr, starting),
            AT_THE_COMMAND_LIMIT,
            "{second}"
        );
        assert_eq!(skipped.stdout, "");
        assert_eq!(scenario.claude_calls().len(), 1, "a session was started");
        assert_eq!(scenario.gh_state(), github);
        assert_eq!(
            scenario.gh_calls(),
            [gh_calls, vec![vec!["api".into(), "rate_limit".into()]]].concat()
        );
        release(&scenario);
        let first = first.finish();
        assert_ended_with_pr(&first, &pr_from(&scenario, "issue-7"), "ready for review");
        assert_eq!(scenario.issue_labels(9), [READY_FOR_AGENT]);
    }
}

#[test]
fn once_a_pickup_run_has_ended_the_next_takes_the_next_ready_issue() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    ready_issue(&scenario, 9, &[]);
    scenario.agent_does_for(7, &agent_opens_pr(7, "main"));
    scenario.agent_does_for(9, &agent_opens_pr(9, "main"));
    let first = scenario.run(&["pickup"]);
    assert_ended_with_pr(&first, &pr_from(&scenario, "issue-7"), "ready for review");

    let second = scenario.run(&["pickup"]);

    assert_ended_with_pr(&second, &pr_from(&scenario, "issue-9"), "ready for review");
    let third = scenario.run(&["pickup"]);
    assert_eq!(third.code, Some(0), "stderr: {}", third.stderr);
    assert_eq!(after_start(&third.stderr), NO_READY_ISSUE);
    assert_eq!(third.stdout, "");
    assert_eq!(sessions(&scenario), ["7", "9"]);
}

/// A User config that lets two Commands run on a repository at once.
const COMMAND_LIMIT_2: &str = "[pass]\ncommand_limit = 2\n";

/// What a skipped Pass says when `running` Commands fill the scenario's
/// repository at a Command limit of `limit` above 1.
fn at_command_limit(running: usize, limit: usize) -> String {
    format!(
        "thirdshift: at the Command limit on acme/widgets: {running} Commands are running, \
         pass.command_limit is {limit}\n"
    )
}

fn activity_log(scenario: &Scenario) -> String {
    fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
        .unwrap_or_default()
}

#[test]
fn at_a_command_limit_of_2_two_pickup_runs_run_at_once_and_a_third_is_skipped_naming_the_count() {
    let scenario = Scenario::new();
    scenario.user_config_is(COMMAND_LIMIT_2);
    for issue in [7, 9] {
        ready_issue(&scenario, issue, &[]);
        scenario.agent_does_for(
            issue,
            &format!("{}{}", waits_on(issue), agent_opens_pr(issue, "main")),
        );
    }
    ready_issue(&scenario, 11, &[]);
    let first = scenario.run_until(&["pickup"], &[], "started-7");
    let second = scenario.run_until(&["pickup"], &[], "started-9");
    let (github, gh_calls) = (scenario.gh_state(), scenario.gh_calls());

    let third = scenario.run(&["pickup"]);
    let fourth = scenario.run(&["pickup"]);
    let status = scenario.run(&["status", "--json"]);

    for skipped in [&third, &fourth] {
        assert_eq!(skipped.code, Some(0), "stderr: {}", skipped.stderr);
        assert_eq!(after_start(&skipped.stderr), at_command_limit(2, 2));
        assert_eq!(skipped.stdout, "");
    }
    assert_eq!(scenario.gh_state(), github);
    assert_eq!(
        scenario.gh_calls(),
        [gh_calls, vec![vec!["api".into(), "rate_limit".into()]; 2]].concat()
    );
    let reason = "Pickup run skipped: at the Command limit on acme/widgets: \
                  2 Commands are running, pass.command_limit is 2";
    assert_eq!(
        activity_log(&scenario).matches(reason).count(),
        1,
        "{}",
        activity_log(&scenario)
    );
    let status: serde_json::Value = serde_json::from_str(&status.stdout).unwrap();
    let commands = status["commands"].as_array().unwrap();
    let mut taken: Vec<_> = commands
        .iter()
        .map(|command| {
            assert_eq!(command["kind"], "Pickup run", "{status}");
            assert_eq!(command["state"], "live", "{status}");
            command["dispatched"][0]["issue"]["number"]
                .as_u64()
                .unwrap()
        })
        .collect();
    taken.sort();
    assert_eq!(taken, [7, 9], "{status}");
    release_issue(&scenario, 7);
    release_issue(&scenario, 9);
    assert_ended_with_pr(
        &first.finish(),
        &pr_from(&scenario, "issue-7"),
        "ready for review",
    );
    assert_ended_with_pr(
        &second.finish(),
        &pr_from(&scenario, "issue-9"),
        "ready for review",
    );
    assert_eq!(scenario.issue_labels(11), [READY_FOR_AGENT]);
}

#[test]
fn a_ticket_run_started_by_hand_is_never_refused_at_the_limit_and_fills_a_slot_that_skips_a_pass() {
    let scenario = Scenario::new();
    for issue in [7, 9] {
        ready_issue(&scenario, issue, &[]);
    }
    scenario.issue_is(5, "OPEN");
    for issue in [5, 7, 9] {
        scenario.agent_does_for(
            issue,
            &format!("{}{}", waits_on(issue), agent_opens_pr(issue, "main")),
        );
    }
    release_issue(&scenario, 9);
    let pickup = scenario.run_until(&["pickup"], &[], "started-7");

    // The repository is at its Command limit of 1, and still the Ticket run
    // starts its session.
    let by_hand = scenario.run_until(&[&scenario.issue_url(5)], &[], "started-5");
    release_issue(&scenario, 7);
    assert_ended_with_pr(
        &pickup.finish(),
        &pr_from(&scenario, "issue-7"),
        "ready for review",
    );

    let skipped = scenario.run(&["pickup"]);

    assert_eq!(skipped.code, Some(0), "stderr: {}", skipped.stderr);
    assert_eq!(after_start(&skipped.stderr), AT_THE_COMMAND_LIMIT);
    assert_eq!(scenario.issue_labels(9), [READY_FOR_AGENT]);
    release_issue(&scenario, 5);
    let by_hand = by_hand.finish();
    assert_eq!(by_hand.code, Some(0), "stderr: {}", by_hand.stderr);
    assert_eq!(
        by_hand.stdout,
        format!(
            "{}\n",
            pr_from(&scenario, "issue-5")["url"].as_str().unwrap()
        )
    );
    let next = scenario.run(&["pickup"]);
    assert_ended_with_pr(&next, &pr_from(&scenario, "issue-9"), "ready for review");
}

#[test]
fn at_the_default_command_limit_a_pass_beside_a_hand_started_ticket_run_names_the_count_and_limit()
{
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.issue_is(5, "OPEN");
    scenario.agent_does_for(5, &format!("{}{}", waits_on(5), agent_opens_pr(5, "main")));
    let by_hand = scenario.run_until(&[&scenario.issue_url(5)], &[], "started-5");

    let skipped = scenario.run(&["pickup"]);

    assert_eq!(skipped.code, Some(0), "stderr: {}", skipped.stderr);
    assert_eq!(after_start(&skipped.stderr), AT_THE_COMMAND_LIMIT);
    release_issue(&scenario, 5);
    by_hand.finish();
}

#[test]
fn a_killed_pickup_run_or_ticket_run_frees_its_slot_for_the_next_pass() {
    for by_hand in [false, true] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        ready_issue(&scenario, 9, &[]);
        scenario.issue_is(5, "OPEN");
        // The killed Command's agent waits; the next Pass's opens its PR.
        let (killed, taken) = if by_hand { (5, 7) } else { (7, 9) };
        scenario.agent_does_for(
            killed,
            &format!("{}{}", waits_on(killed), agent_opens_pr(killed, "main")),
        );
        scenario.agent_does_for(taken, &agent_opens_pr(taken, "main"));
        let started = format!("started-{killed}");
        let mut held = if by_hand {
            scenario.run_until(&[&scenario.issue_url(5)], &[], &started)
        } else {
            scenario.run_until(&["pickup"], &[], &started)
        };
        held.kill();

        let next = scenario.run(&["pickup"]);

        assert_ended_with_pr(
            &next,
            &pr_from(&scenario, &format!("issue-{taken}")),
            "ready for review",
        );
        release_issue(&scenario, killed);
        assert_eq!(held.finish().code, None);
    }
}

#[test]
fn a_pass_is_skipped_while_a_thirdshift_from_before_the_command_limit_holds_its_lock_and_takes_it_itself()
 {
    let scenario = Scenario::new();
    let legacy = scenario.path("home/.thirdshift/architect-locks/acme/widgets.lock");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    let old_pass = fs::File::create(&legacy).unwrap();
    old_pass.try_lock().unwrap();
    ready_issue(&scenario, 7, &[]);
    scenario.agent_does_for(7, &format!("{}{}", waits_on(7), agent_opens_pr(7, "main")));

    let skipped = scenario.run(&["pickup"]);

    assert_eq!(skipped.code, Some(0), "stderr: {}", skipped.stderr);
    assert_eq!(after_start(&skipped.stderr), AT_THE_COMMAND_LIMIT);
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    drop(old_pass);
    let pickup = scenario.run_until(&["pickup"], &[], "started-7");
    let old_pass = fs::File::create(&legacy).unwrap();
    assert!(
        matches!(old_pass.try_lock(), Err(fs::TryLockError::WouldBlock)),
        "a Pass did not hold the lock a thirdshift from before the Command limit tries"
    );
    release_issue(&scenario, 7);
    assert_ended_with_pr(
        &pickup.finish(),
        &pr_from(&scenario, "issue-7"),
        "ready for review",
    );
    old_pass.try_lock().unwrap();
}

#[test]
fn an_older_pass_stays_excluded_until_the_last_overlapping_new_pass_ends() {
    let scenario = Scenario::new();
    scenario.user_config_is(COMMAND_LIMIT_2);
    for issue in [7, 9] {
        ready_issue(&scenario, issue, &[]);
        scenario.agent_does_for(
            issue,
            &format!("{}{}", waits_on(issue), agent_opens_pr(issue, "main")),
        );
    }
    let first = scenario.run_until(&["pickup"], &[], "started-7");
    let second = scenario.run_until(&["pickup"], &[], "started-9");
    release_issue(&scenario, 7);
    assert_eq!(first.finish().code, Some(0));
    let legacy = scenario.path("home/.thirdshift/architect-locks/acme/widgets.lock");
    let old_pass = fs::File::create(legacy).unwrap();
    let lock_result = old_pass.try_lock();
    release_issue(&scenario, 9);
    second.finish();
    assert!(
        matches!(lock_result, Err(fs::TryLockError::WouldBlock)),
        "an older Pass acquired the legacy lock while the second Pickup run was live: {lock_result:?}"
    );
}

#[test]
fn an_older_pass_cannot_restart_while_a_newer_pickup_is_live() {
    let scenario = Scenario::new();
    scenario.user_config_is(COMMAND_LIMIT_2);
    let legacy = scenario.path("home/.thirdshift/architect-locks/acme/widgets.lock");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    let old_pass = fs::File::create(&legacy).unwrap();
    old_pass.try_lock().unwrap();
    ready_issue(&scenario, 7, &[]);
    scenario.agent_does_for(7, &format!("{}{}", waits_on(7), agent_opens_pr(7, "main")));
    let skipped = scenario.run(&["pickup"]);
    assert_eq!(skipped.code, Some(0), "stderr: {}", skipped.stderr);
    assert_eq!(
        after_start(&skipped.stderr),
        "thirdshift: an older thirdshift's Pass is running on acme/widgets\n"
    );
    drop(old_pass);
    let pickup = scenario.run_until(&["pickup"], &[], "started-7");
    let restarted_old_pass = fs::File::create(&legacy).unwrap();
    let lock_result = restarted_old_pass.try_lock();
    release_issue(&scenario, 7);
    pickup.finish();
    assert!(
        matches!(lock_result, Err(fs::TryLockError::WouldBlock)),
        "an older Pass restarted while the newer Pickup run was live: {lock_result:?}"
    );
}

#[test]
fn at_a_command_limit_of_2_a_pickup_run_is_skipped_until_a_pass_from_before_the_command_limit_ends()
{
    let scenario = Scenario::new();
    scenario.user_config_is(COMMAND_LIMIT_2);
    let legacy = scenario.path("home/.thirdshift/architect-locks/acme/widgets.lock");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    let old_pass = fs::File::create(&legacy).unwrap();
    old_pass.try_lock().unwrap();
    ready_issue(&scenario, 7, &[]);
    ready_issue(&scenario, 9, &[]);
    scenario.agent_does_for(7, &format!("{}{}", waits_on(7), agent_opens_pr(7, "main")));
    scenario.agent_does_for(9, &agent_opens_pr(9, "main"));
    let skipped = scenario.run(&["pickup"]);
    assert_eq!(skipped.code, Some(0), "stderr: {}", skipped.stderr);
    assert_eq!(
        after_start(&skipped.stderr),
        "thirdshift: an older thirdshift's Pass is running on acme/widgets\n"
    );
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert_eq!(scenario.issue_labels(9), [READY_FOR_AGENT]);
    assert!(scenario.claude_calls().is_empty());
    drop(old_pass);
    let first = scenario.run_until(&["pickup"], &[], "started-7");
    let second = scenario.run(&["pickup"]);
    assert_ended_with_pr(&second, &pr_from(&scenario, "issue-9"), "ready for review");
    release_issue(&scenario, 7);
    assert_ended_with_pr(
        &first.finish(),
        &pr_from(&scenario, "issue-7"),
        "ready for review",
    );
}

#[test]
fn at_a_command_limit_of_2_an_architect_run_or_a_security_run_is_skipped_beside_a_pass_from_before_the_command_limit()
 {
    let scenario = Scenario::new();
    scenario.user_config_is(COMMAND_LIMIT_2);
    let legacy = scenario.path("home/.thirdshift/architect-locks/acme/widgets.lock");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    let old_pass = fs::File::create(&legacy).unwrap();
    old_pass.try_lock().unwrap();

    for (args, starting) in [
        (vec!["architect", "--plan-only"], "Architect run starting"),
        (vec!["secure"], "Security run starting"),
    ] {
        let skipped = scenario.run(&args);

        assert_eq!(
            skipped.code,
            Some(0),
            "{args:?}: stderr: {}",
            skipped.stderr
        );
        assert_eq!(
            support::after_start(&skipped.stderr, starting),
            "thirdshift: an older thirdshift's Pass is running on acme/widgets\n",
            "{args:?}"
        );
        assert_eq!(skipped.stdout, "");
    }
    assert!(scenario.claude_calls().is_empty(), "a session started");
    drop(old_pass);
}

const KEY: &str = "re_test_123";

const ACCEPTED: &str = r#"{"id":"49a3999c-0ce1-4ea6-ab68-afcd6dc2e794"}"#;

/// The environment for a Pickup run against `resend`, with a Resend API key.
fn resend_env(resend: &ResendStandIn) -> [(&str, &str); 2] {
    [
        ("THIRDSHIFT_RESEND_URL", resend.url()),
        ("RESEND_API_KEY", KEY),
    ]
}

/// Run thirdshift with `args` against `resend`, with a Resend API key in the
/// environment.
fn run_with_resend(scenario: &Scenario, resend: &ResendStandIn, args: &[&str]) -> RunResult {
    scenario.run_with_env(args, &resend_env(resend))
}

/// The subject and the text of the one Run notification `resend` received.
fn the_one_notification(resend: &ResendStandIn) -> (String, String) {
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let body = &requests[0].body;
    let part = |name: &str| body[name].as_str().unwrap().to_string();
    let text = part("text");
    assert_one_issue_line(&text);
    (part("subject"), text)
}

/// A Ready issue, #7, titled, with no sub-issues, whose session opens its PR
/// into `main`.
fn titled_ready_ticket() -> Scenario {
    let scenario = ready_ticket();
    scenario.issue_titled(7, "Sharpen the widgets");
    scenario
}

/// The User config of a machine where every Run and every Pickup run that
/// takes an issue sends a Run notification.
const EMAIL_ALWAYS: &str = "[email]\nalways = true\nto = \"config@example.com\"\n";

#[test]
fn a_pickup_routes_its_notification_to_the_repository_address() {
    for origin in [
        "https://github.com/acme/widgets.git",
        "git@github.com:acme/widgets.git",
        "ssh://git@github.com/acme/widgets.git",
    ] {
        let scenario = titled_ready_ticket();
        scenario.set_origin_url(origin);
        scenario.user_config_is(&format!(
            "{EMAIL_ALWAYS}[email.to_by_repo]\n\"Acme/Widgets\" = \"personal@example.com\"\n\
             \"acme/work\" = \"work@example.com\"\n"
        ));
        let resend = ResendStandIn::replying(200, ACCEPTED);

        let result = run_with_resend(&scenario, &resend, &["pickup"]);

        assert_eq!(result.code, Some(0), "{origin}: {}", result.stderr);
        assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
        let requests = resend.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert_eq!(requests[0].body["to"], "personal@example.com");
        assert_saved_notification(&scenario, "pickup", &requests[0]);
    }
}

#[test]
fn a_pass_that_took_an_issue_sends_one_notification_when_asked() {
    let scenario = titled_ready_ticket();
    scenario.user_config_is(EMAIL_ALWAYS);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    let requests = resend.requests();
    // Exactly one: the dispatched run sends none of its own.
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].body["to"], "config@example.com");
    assert_saved_notification(&scenario, "pickup", &requests[0]);
    assert!(
        !scenario
            .path("home/.thirdshift/logs/acme/widgets/commands/issue")
            .exists()
    );
}

#[test]
fn the_notification_of_a_run_left_ready_for_review_is_that_runs() {
    let scenario = titled_ready_ticket();
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup", "email", "me@example.com"]);

    let pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(&result, &pr, "ready for review");
    let (subject, text) = the_one_notification(&resend);
    assert_eq!(
        subject,
        "[thirdshift] acme/widgets#7 Sharpen the widgets: ready for review"
    );
    let logs = scenario.log_files(
        "home/.thirdshift/logs/acme/widgets/commands/pickup",
        "jsonl",
    );
    assert_eq!(logs.len(), 1, "logs: {logs:?}");
    let log = scenario
        .path("home/.thirdshift/logs/acme/widgets/commands/pickup")
        .join(&logs[0]);
    let commands = scenario.log_files("home/.thirdshift/logs/acme/widgets/commands/pickup", "log");
    assert_eq!(commands.len(), 1, "Command logs: {commands:?}");
    let command_log = scenario
        .path("home/.thirdshift/logs/acme/widgets/commands/pickup")
        .join(&commands[0]);
    assert!(
        text.starts_with(&format!(
            "Result:       ready for review\n\
             Issue:        https://github.com/acme/widgets/issues/7\n\
             Title:        Sharpen the widgets\n\
             Command:      Pickup run, which dispatched a Ticket run\n\
             Pull request: {}\n\
             Session trace:  {}\n\
             Command log:  {}\n\
             Built with claude 9.8.7 · default model · default effort (configured)\n\
             Sent by:      thirdshift\n\
             Host:         ",
            pr["url"].as_str().unwrap(),
            log.display(),
            command_log.display()
        )),
        "{text}"
    );
    assert!(text.contains("\nTook:         "), "{text}");
}

#[test]
fn the_notification_of_a_merge_run_says_it_merged() {
    let scenario = titled_ready_ticket();
    scenario.user_config_is(EMAIL_ALWAYS);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup", "merge"]);

    let pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(&result, &pr, "merged");
    let (subject, text) = the_one_notification(&resend);
    assert_eq!(
        subject,
        "[thirdshift] acme/widgets#7 Sharpen the widgets: merged"
    );
    let pull_request = format!(
        "Result:       merged\nIssue:        https://github.com/acme/widgets/issues/7\nTitle:        Sharpen the widgets\nCommand:      Pickup run, which dispatched a Ticket run\nPull request: {}\n",
        pr["url"].as_str().unwrap()
    );
    assert!(text.starts_with(&pull_request), "{text}");
}

#[test]
fn the_notification_of_a_failed_run_has_its_pull_request_and_its_cause() {
    let scenario = titled_ready_ticket();
    scenario.agent_does_for(7, &format!("{}exit 3\n", agent_opens_pr(7, "main")));
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup", "--email", "me@example.com"]);

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    let (subject, text) = the_one_notification(&resend);
    assert_eq!(
        subject,
        "[thirdshift] acme/widgets#7 Sharpen the widgets: failed"
    );
    assert!(
        text.starts_with(&format!(
            "Result:       failed\n\
             Issue:        https://github.com/acme/widgets/issues/7\n\
             Title:        Sharpen the widgets\n\
             Command:      Pickup run, which dispatched a Ticket run\n\
             Pull request: {}\n\
             Cause:        claude exited 3\n\
             Session trace:  ",
            pr_from(&scenario, "issue-7")["url"].as_str().unwrap()
        )),
        "{text}"
    );
}

#[test]
fn the_notification_of_an_interrupted_run_says_it_was_interrupted() {
    let scenario = titled_ready_ticket();
    scenario.agent_does_for(
        7,
        r#"touch "$(dirname "$FAKE_CLAUDE_RECORD")/started"
sleep 60"#,
    );
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = scenario.run_and_signal_with_env(
        &["pickup", "--email", "me@example.com"],
        &resend_env(&resend),
        "started",
        "TERM",
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    let (subject, text) = the_one_notification(&resend);
    assert_eq!(
        subject,
        "[thirdshift] acme/widgets#7 Sharpen the widgets: interrupted"
    );
    assert!(
        text.starts_with(
            "Result:       interrupted\nIssue:        https://github.com/acme/widgets/issues/7\n"
        ),
        "{text}"
    );
    assert!(!text.contains("Cause:"), "{text}");
}

#[test]
fn the_notification_of_a_spec_run_is_that_spec_runs_with_a_line_per_ticket() {
    let scenario = ready_spec("");
    scenario.issue_titled(7, "Sharpen every widget");
    scenario.user_config_is(EMAIL_ALWAYS);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup"]);

    let spec_pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(&result, &spec_pr, "ready for review");
    // Exactly one: neither the Spec run nor a Ticket's Run sends its own.
    let (subject, text) = the_one_notification(&resend);
    assert_eq!(
        subject,
        "[thirdshift] acme/widgets#7 Sharpen every widget: ready for review"
    );
    let pull_request = format!(
        "Result:       ready for review\nIssue:        https://github.com/acme/widgets/issues/7\nTitle:        Sharpen every widget\nCommand:      Pickup run, which dispatched a Spec run\nPull request: {}\n",
        spec_pr["url"].as_str().unwrap()
    );
    assert!(text.starts_with(&pull_request), "{text}");
    let (_, tickets) = text.split_once("\nTickets:\n").expect(&text);
    for ticket in [8, 9] {
        let pr = pr_from(&scenario, &format!("issue-{ticket}"));
        let line = format!("#{ticket} landed with {}\n", pr["url"].as_str().unwrap());
        assert!(tickets.contains(&line), "expected {line:?} in: {text}");
    }
}

#[test]
fn the_notification_of_a_failed_spec_run_has_each_tickets_outcome() {
    let scenario = ready_spec("exit 3");
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup", "email", "me@example.com"]);

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    let (subject, text) = the_one_notification(&resend);
    assert!(subject.ends_with(": failed"), "{subject}");
    assert!(
        text.starts_with(
            "Result:       failed\nIssue:        https://github.com/acme/widgets/issues/7\n"
        ),
        "{text}"
    );
    let (_, tickets) = text.split_once("\nTickets:\n").expect(&text);
    let landed = pr_from(&scenario, "issue-8");
    let landed = format!("#8 landed with {}\n", landed["url"].as_str().unwrap());
    assert!(tickets.contains(&landed), "expected {landed:?} in: {text}");
    assert!(tickets.contains("#9 failed: "), "{text}");
}

#[test]
fn a_spec_notification_promotes_exhausted_usage_and_keeps_other_failures() {
    // #9 exhausts usage only once #11's session has started: a Ticket
    // started after the exhaustion is recorded would not start its session.
    let scenario = ready_spec(&format!(
        "{}echo 'API error 429: Subscription quota exhausted. Your usage window resets at 2026-10-24T03:28:16Z.' > \"$FAKE_MUSE_ERROR\"\nexit 1",
        waits_on(9)
    ));
    scenario.spec_has_tickets(7, &[(8, &[]), (9, &[]), (10, &[9]), (11, &[])]);
    scenario.agent_does_for(
        11,
        "touch \"$(dirname \"$FAKE_CLAUDE_RECORD\")/release-9\"\necho 'stream protocol error' > \"$FAKE_MUSE_ERROR\"\nexit 1",
    );
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(
        &scenario,
        &resend,
        &["pickup", "harness", "muse", "email", "me@example.com"],
    );

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    let (subject, text) = the_one_notification(&resend);
    assert!(subject.ends_with(": failed"), "{subject}");
    let (summary, tickets) = text.split_once("\nTickets:\n").expect(&text);
    assert!(
        summary.contains("Usage limit:  Harness usage allowance exhausted in Tickets #9. Retry when usage is available.\n"),
        "{text}"
    );
    for detail in [
        "#8 landed with ",
        // Its child Run ended as a Paused Command.
        "#9 paused: no allowed route has available Plan usage",
        "#10 blocked by #9",
        "#11 failed: muse exited 1: stream protocol error",
    ] {
        assert!(tickets.contains(detail), "{text}");
    }
    assert_saved_notification(&scenario, "pickup", &resend.requests()[0]);
}

#[test]
fn a_pass_skipped_for_having_no_ready_issue_sends_no_notification() {
    let scenario = Scenario::new();
    scenario.user_config_is(EMAIL_ALWAYS);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup"]);

    assert_skipped(&scenario, &result, NO_READY_ISSUE);
    assert!(resend.requests().is_empty());
    assert!(
        !scenario
            .path("home/.thirdshift/logs/acme/widgets/commands")
            .exists()
    );
}

/// Start a Pickup run that takes #7, made a Ready issue here, and holds the
/// repository's lock until [`release`], its session waiting once started.
fn pickup_run_held_on_issue_7(scenario: &Scenario) -> HeldRun {
    ready_issue(scenario, 7, &[]);
    scenario.agent_does_for(
        7,
        &format!("{AGENT_WAITS_FOR_RELEASE}{}", agent_opens_pr(7, "main")),
    );
    scenario.run_until(&["pickup"], &[], "started")
}

#[test]
fn a_pass_skipped_for_the_lock_sends_no_notification() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 9, &[]);
    let first = pickup_run_held_on_issue_7(&scenario);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let skipped = run_with_resend(&scenario, &resend, &["pickup", "email", "me@example.com"]);

    assert_eq!(skipped.code, Some(0), "stderr: {}", skipped.stderr);
    assert_eq!(after_start(&skipped.stderr), AT_THE_COMMAND_LIMIT);
    assert_eq!(skipped.stdout, "");
    release(&scenario);
    first.finish();
    assert!(resend.requests().is_empty());
}

#[test]
fn asked_for_a_notification_with_no_address_known_the_pass_stops_before_any_work() {
    let scenario = ready_ticket();
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup", "--email"]);

    assert_stopped_by_preflight(&scenario, &result, "no email address");
    assert!(resend.requests().is_empty());
}

#[test]
fn asked_for_a_notification_with_no_resend_api_key_the_pass_stops_before_any_work() {
    let scenario = ready_ticket();
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = scenario.run_with_env(
        &["pickup", "email", "me@example.com"],
        &[("THIRDSHIFT_RESEND_URL", resend.url())],
    );

    assert_stopped_by_preflight(&scenario, &result, "no Resend API key");
    assert!(resend.requests().is_empty());
}

#[test]
fn a_pass_that_would_be_skipped_for_having_no_ready_issue_still_stops_on_the_notifications_checks()
{
    let scenario = Scenario::new();
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup", "--email"]);

    scenario.assert_rejected_before_any_work(&result, "no email address");
    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    assert_eq!(scenario.gh_calls(), Vec::<Vec<String>>::new());
    assert!(resend.requests().is_empty());
}

#[test]
fn a_pass_that_would_be_skipped_for_the_lock_still_stops_on_the_notifications_checks() {
    let scenario = Scenario::new();
    let first = pickup_run_held_on_issue_7(&scenario);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let stopped = run_with_resend(&scenario, &resend, &["pickup", "--email"]);

    assert_eq!(stopped.code, Some(1), "stderr: {}", stopped.stderr);
    assert!(
        stopped.stderr.contains("no email address"),
        "stderr: {}",
        stopped.stderr
    );
    assert_eq!(stopped.stdout, "");
    release(&scenario);
    first.finish();
    assert!(resend.requests().is_empty());
}

#[test]
fn the_notifications_checks_come_before_the_checks_on_the_clone() {
    let scenario = ready_ticket();
    scenario.launch_git(&["checkout", "-q", "--detach"]);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup", "--email"]);

    assert_stopped_by_preflight(&scenario, &result, "no email address");
    assert!(
        !result.stderr.contains("HEAD is detached"),
        "stderr: {}",
        result.stderr
    );
}

#[test]
fn a_pass_that_cant_tell_whether_its_issue_is_a_spec_fails_before_saying_it_took_it() {
    let scenario = titled_ready_ticket();
    scenario.gh_fails("api graphql");
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup", "email", "me@example.com"]);

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    assert!(
        !result.stderr.contains("taking Ready issue"),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert!(scenario.claude_calls().is_empty(), "a session was started");
    assert!(resend.requests().is_empty());
}

#[test]
fn a_notification_that_cant_be_sent_is_a_warning_that_changes_neither_the_exit_code_nor_stdout() {
    for (script, code) in [(agent_opens_pr(7, "main"), 0), ("exit 3".to_string(), 1)] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        scenario.agent_does_for(7, &script);
        let unasked = scenario.run(&["pickup"]);
        assert_eq!(unasked.code, Some(code), "stderr: {}", unasked.stderr);

        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        scenario.agent_does_for(7, &script);
        let resend = ResendStandIn::replying(500, "upstream exploded");

        let result = run_with_resend(&scenario, &resend, &["pickup", "email", "me@example.com"]);

        assert_eq!(result.code, Some(code), "stderr: {}", result.stderr);
        assert_eq!(result.stdout, unasked.stdout);
        assert_eq!(resend.requests().len(), 1);
        let last = result.stderr.lines().last().unwrap();
        assert!(
            last.contains("warning: could not send the Run notification")
                && last.contains("upstream exploded"),
            "stderr: {}",
            result.stderr
        );
    }
}

/// Make each of `issues` open and labelled `agent-failed` on the fake
/// GitHub: an issue a failed run swapped its Claim for `agent-failed` on.
fn failed_issues(scenario: &Scenario, issues: &[u32]) {
    for issue in issues {
        scenario.issue_is(*issue, "OPEN");
        scenario.issue_labelled(*issue, &[AGENT_FAILED]);
    }
}

#[test]
fn a_failure_limit_skip_names_every_failure_lowest_first_without_extra_github_requests() {
    let scenario = Scenario::new();
    failed_issues(&scenario, &[953, 924, 936]);

    let result = scenario.run(&["pickup"]);

    let listing = |state: &str, label: &str| {
        vec![
            "api".to_string(),
            "--paginate".into(),
            "--jq".into(),
            ".[]".into(),
            format!(
                "repos/acme/widgets/issues?state={state}&labels={label}&sort=created&direction=desc&per_page=100"
            ),
        ]
    };
    assert_eq!(
        scenario.gh_calls(),
        [
            vec!["api".to_string(), "rate_limit".into()],
            vec![
                "api".to_string(),
                "user".into(),
                "--hostname".into(),
                "github.com".into()
            ],
            vec![
                "api".to_string(),
                "repos/acme/widgets/actions/runs?branch=main&event=push&per_page=1".into(),
            ],
            listing("closed", IN_PROGRESS),
            listing("closed", AGENT_FAILED),
            listing("open", AGENT_FAILED),
        ]
    );
    assert_skipped(
        &scenario,
        &result,
        "thirdshift: at the Failure limit on acme/widgets: #924, #936 and #953 are labelled \
         agent-failed, pickup.failure_limit is 3\n",
    );
}

#[test]
fn a_pass_skipped_for_the_failure_limit_sends_no_notification() {
    let scenario = ready_ticket();
    failed_issues(&scenario, &[1, 2, 3]);
    scenario.user_config_is(EMAIL_ALWAYS);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run_with_resend(&scenario, &resend, &["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        "thirdshift: at the Failure limit on acme/widgets: #1, #2 and #3 are labelled \
         agent-failed, pickup.failure_limit is 3\n",
    );
    assert!(resend.requests().is_empty());
}

#[test]
fn pickup_failure_limit_in_the_user_config_raises_and_lowers_the_failure_limit() {
    // Raised, three failures no longer stop the pass.
    let scenario = ready_ticket();
    failed_issues(&scenario, &[1, 2, 3]);
    scenario.user_config_is("[pickup]\nfailure_limit = 4\n");

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");

    // Lowered, one failure stops it.
    let scenario = ready_ticket();
    failed_issues(&scenario, &[1]);
    scenario.user_config_is("[pickup]\nfailure_limit = 1\n");

    let result = scenario.run(&["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        "thirdshift: at the Failure limit on acme/widgets: #1 is labelled agent-failed, \
         pickup.failure_limit is 1\n",
    );
}

#[test]
fn claims_whose_pull_requests_are_ready_draft_or_merged_never_count() {
    let scenario = ready_ticket();
    for (number, state, draft) in [(1, "OPEN", false), (2, "OPEN", true), (3, "MERGED", false)] {
        scenario.issue_is(number, "OPEN");
        scenario.issue_labelled(number, &[IN_PROGRESS]);
        scenario.github_has_pr(&format!("issue-{number}"), "main", state);
        if draft {
            let mut github = scenario.gh_state();
            github["prs"].as_array_mut().unwrap().last_mut().unwrap()["isDraft"] = true.into();
            scenario.write_gh_state(&github);
        }
    }
    scenario.user_config_is("[pickup]\nfailure_limit = 1\n");

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    for number in [1, 2, 3] {
        assert_eq!(scenario.issue_labels(number), [IN_PROGRESS]);
    }
}

#[test]
fn a_closed_issue_labelled_agent_failed_does_not_count_and_is_swept() {
    let scenario = ready_ticket();
    failed_issues(&scenario, &[1, 2, 3]);
    scenario.issue_is(3, "CLOSED");
    scenario.issue_labelled(3, &["bug", IN_PROGRESS, AGENT_FAILED]);

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert!(
        result
            .stderr
            .contains("thirdshift: taking in-progress and agent-failed off #3, which is closed\n"),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(3), ["bug"]);
}

#[test]
fn a_failure_the_day_shift_handed_back_loses_agent_failed_and_does_not_count() {
    let scenario = ready_ticket();
    failed_issues(&scenario, &[11, 12, 13, 14]);
    // Handed back, with or without the Claim taken off: Ready, but above #7.
    scenario.issue_labelled(11, &[IN_PROGRESS, AGENT_FAILED, READY_FOR_AGENT]);
    scenario.issue_labelled(12, &[AGENT_FAILED, READY_FOR_AGENT]);
    // Neither `in-progress` nor `needs-triage`, as a failure now leaves it:
    // still counted.
    scenario.issue_labelled(13, &[AGENT_FAILED, "bug"]);
    // Still waiting for triage, so still counted.
    scenario.issue_labelled(14, &[AGENT_FAILED, "needs-triage"]);
    scenario.user_config_is("[pickup]\nfailure_limit = 3\n");

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    for (number, off) in [(11, "in-progress and agent-failed"), (12, "agent-failed")] {
        let line =
            format!("thirdshift: taking {off} off #{number}, which the Day shift handed back\n");
        assert!(result.stderr.contains(&line), "stderr: {}", result.stderr);
    }
    assert!(!result.stderr.contains("#13"), "stderr: {}", result.stderr);
    assert!(
        !result.stderr.contains("took over"),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(11), [READY_FOR_AGENT]);
    assert_eq!(scenario.issue_labels(12), [READY_FOR_AGENT]);
    assert_eq!(scenario.issue_labels(13), [AGENT_FAILED, "bug"]);
    assert_eq!(scenario.issue_labels(14), [AGENT_FAILED, "needs-triage"]);

    // With #13 and #14 counted, a Failure limit of 2 stops the next pass.
    scenario.user_config_is("[pickup]\nfailure_limit = 2\n");
    let result = scenario.run(&["pickup"]);
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert!(
        after_start(&result.stderr).starts_with(
            "thirdshift: at the Failure limit on acme/widgets: #13 and #14 are labelled \
             agent-failed, pickup.failure_limit is 2\n"
        ),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(13), [AGENT_FAILED, "bug"]);
}

#[test]
fn a_failure_whose_label_cannot_be_taken_off_is_a_warning_and_is_not_counted() {
    let scenario = ready_ticket();
    scenario.issue_is(31, "OPEN");
    // Handed back: Ready, but above #7.
    scenario.issue_labelled(31, &[AGENT_FAILED, READY_FOR_AGENT]);
    scenario.user_config_is("[pickup]\nfailure_limit = 1\n");
    scenario.gh_fails("api --method DELETE repos/acme/widgets/issues/31/labels/agent-failed");

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert!(
        result
            .stderr
            .contains("thirdshift: warning: could not take agent-failed off #31: "),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(31), [AGENT_FAILED, READY_FOR_AGENT]);
}

#[test]
fn the_sweep_takes_in_progress_off_each_open_failure_keeping_its_other_labels_and_still_counts_it()
{
    let scenario = ready_ticket();
    // Failed under the old rules, which kept the Claim beside agent-failed.
    for number in [1, 2] {
        scenario.issue_is(number, "OPEN");
    }
    scenario.issue_labelled(1, &["bug", IN_PROGRESS, AGENT_FAILED]);
    scenario.issue_labelled(2, &[IN_PROGRESS, AGENT_FAILED, "needs-triage"]);
    scenario.user_config_is("[pickup]\nfailure_limit = 2\n");

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    for number in [1, 2] {
        let line = format!(
            "thirdshift: taking in-progress off #{number}, which is labelled agent-failed\n"
        );
        assert!(result.stderr.contains(&line), "stderr: {}", result.stderr);
    }
    assert!(
        after_start(&result.stderr).ends_with(
            "thirdshift: at the Failure limit on acme/widgets: #1 and #2 are labelled \
             agent-failed, pickup.failure_limit is 2\n"
        ),
        "stderr: {}",
        result.stderr
    );
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.issue_labels(1), ["bug", AGENT_FAILED]);
    assert_eq!(scenario.issue_labels(2), [AGENT_FAILED, "needs-triage"]);
}

#[test]
fn a_sweep_that_cannot_take_in_progress_off_an_open_failure_is_a_warning_and_the_pass_carries_on() {
    let scenario = ready_ticket();
    scenario.issue_is(1, "OPEN");
    scenario.issue_labelled(1, &[IN_PROGRESS, AGENT_FAILED]);
    scenario.gh_fails("api --method DELETE repos/acme/widgets/issues/1/labels/in-progress");

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert!(
        result
            .stderr
            .contains("thirdshift: warning: could not take in-progress off #1: "),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(1), [IN_PROGRESS, AGENT_FAILED]);
}

#[test]
fn a_pickup_failure_limit_that_is_not_a_whole_number_from_1_up_stops_the_pass_naming_the_file_and_key()
 {
    for limit in ["0", "-1", "1.5", "\"3\"", "true"] {
        let scenario = ready_ticket();
        let path = scenario.user_config_is(&format!("[pickup]\nfailure_limit = {limit}\n"));

        let result = scenario.run(&["pickup"]);

        scenario.assert_rejected_before_any_work(
            &result,
            &format!(
                "thirdshift: pickup.failure_limit must be a whole number from 1 up in the User \
                 config {}\n",
                path.display()
            ),
        );
        assert_eq!(result.code, Some(1), "{limit}: {}", result.stderr);
        assert_eq!(scenario.gh_calls(), Vec::<Vec<String>>::new());
    }
}

#[test]
fn an_old_pickup_limit_is_ignored_with_a_warning_naming_pickup_failure_limit() {
    let scenario = ready_ticket();
    failed_issues(&scenario, &[1]);
    scenario.issue_is(2, "OPEN");
    scenario.issue_labelled(2, &[IN_PROGRESS]);
    let path = scenario.user_config_is("[pickup]\nlimit = 1\n");

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    let warning = format!(
        "thirdshift: warning: pickup.limit is ignored: a Pickup run now counts the issues it \
         failed on, up to pickup.failure_limit; remove pickup.limit from the User config {}\n",
        path.display()
    );
    assert_eq!(
        result.stderr.matches(&warning).count(),
        1,
        "stderr: {}",
        result.stderr
    );
}

#[test]
fn an_invalid_pickup_wait_stops_the_pass_naming_the_file_and_key() {
    for wait in ["-1", "1.5", "\"30\"", "true", "9223372036854775807"] {
        let scenario = ready_ticket();
        let path = scenario.user_config_is(&format!("[pickup]\nwait_minutes = {wait}\n"));

        let result = scenario.run(&["pickup"]);

        scenario.assert_rejected_before_any_work(
            &result,
            &format!(
                "thirdshift: pickup.wait_minutes must be a whole number of minutes from 0 up \
                 within the supported range in the User config {}\n",
                path.display()
            ),
        );
        assert_eq!(result.code, Some(1), "{wait}: {}", result.stderr);
        assert_eq!(scenario.gh_calls(), Vec::<Vec<String>>::new());
    }
}

/// Make issue `number` closed on the fake GitHub, still labelled
/// `in-progress`, after the labels `before` it: an issue merged by hand,
/// which no Self-merge took the Claim off.
fn closed_issue_in_progress(scenario: &Scenario, number: u32, before: &[&str]) {
    scenario.issue_is(number, "CLOSED");
    scenario.issue_labelled(number, &[before, &[IN_PROGRESS]].concat());
}

/// What the Sweep says as it takes `in-progress` off closed issue #3.
const SWEEPING_3: &str = "thirdshift: taking in-progress off #3, which is closed\n";

#[test]
fn the_sweep_does_not_run_on_a_pass_skipped_for_the_lock() {
    let scenario = Scenario::new();
    closed_issue_in_progress(&scenario, 3, &["bug"]);
    scenario.agent_does(AGENT_WAITS_FOR_RELEASE);
    let architect = scenario.run_until(&["architect", "--plan-only"], &[], "started");
    // Labelled only now, as a Ready issue would have skipped the Architect
    // run.
    ready_issue(&scenario, 7, &[]);

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(after_start(&result.stderr), AT_THE_COMMAND_LIMIT);
    assert_eq!(scenario.issue_labels(3), ["bug", IN_PROGRESS]);
    release(&scenario);
    architect.finish();
}

#[test]
fn a_sweep_that_fails_prints_a_warning_and_the_pass_carries_on() {
    let scenario = ready_ticket();
    closed_issue_in_progress(&scenario, 3, &["bug"]);
    closed_issue_in_progress(&scenario, 4, &[]);
    scenario.gh_fails("api --method DELETE");

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    for closed in [3, 4] {
        let warning = format!(
            "thirdshift: warning: could not take in-progress off #{closed}: gh api --method \
             DELETE repos/acme/widgets/issues/{closed}/labels/in-progress --silent failed: \
             HTTP 502"
        );
        assert!(
            result.stderr.contains(&warning),
            "stderr: {}",
            result.stderr
        );
    }
    assert_eq!(scenario.issue_labels(3), ["bug", IN_PROGRESS]);
    // Taking the Claim off at ready for review failed too, only a warning.
    assert_eq!(scenario.issue_labels(7), [IN_PROGRESS]);
}

#[test]
fn the_sweep_takes_the_label_off_as_the_closed_issue_spells_it() {
    let scenario = Scenario::new();
    scenario.issue_is(3, "CLOSED");
    scenario.issue_labelled(3, &["In-Progress", "bug"]);

    let result = scenario.run(&["pickup"]);

    assert_skipped(&scenario, &result, &format!("{SWEEPING_3}{NO_READY_ISSUE}"));
    assert_eq!(scenario.issue_labels(3), ["bug"]);
    let deleted = scenario.gh_calls_of("api", "--method");
    assert_eq!(deleted.len(), 1, "{deleted:?}");
    assert_eq!(
        deleted[0][3],
        "repos/acme/widgets/issues/3/labels/In-Progress"
    );
}

/// The arguments of each call to `claude` that was an agent session, which
/// streams JSON, and of each that was the test call that checks a Model.
fn sessions_and_test_calls(scenario: &Scenario) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
    scenario
        .claude_calls()
        .iter()
        .map(|call| {
            let args = call["argv"].as_array().unwrap().iter();
            args.map(|arg| arg.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        })
        .partition(|args| args.iter().any(|arg| arg == "--output-format"))
}

#[test]
fn the_model_reaches_the_dispatched_run_once_the_pass_has_checked_it() {
    let scenario = ready_ticket();

    let result = scenario.run(&["pickup", "--model", "opus"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    let (sessions, test_calls) = sessions_and_test_calls(&scenario);
    assert_eq!(test_calls, [["-p", "--model", "opus"]]);
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert!(
        sessions[0]
            .windows(2)
            .any(|window| window == ["--model", "opus"]),
        "{sessions:?}"
    );
}

/// Give a Ready issue the supplied current labels and their GitHub actors.
fn ready_issue_with_routes(scenario: &Scenario, number: u32, routes: &[(&str, &str)]) {
    let labels: Vec<_> = routes.iter().map(|(label, _)| *label).collect();
    ready_issue(scenario, number, &labels);
    let mut state = scenario.gh_state();
    let events: Vec<_> = std::iter::once((READY_FOR_AGENT, "acme"))
        .chain(routes.iter().copied())
        .map(|(label, actor)| {
            serde_json::json!({
                "created_at": "2020-01-01T00:00:00Z",
                "event": "labeled",
                "label": {"name": label},
                "actor": {"login": actor}
            })
        })
        .collect();
    if state["trust_events"].is_null() {
        state["trust_events"] = serde_json::json!({});
    }
    state["trust_events"][number.to_string()] = events.into();
    scenario.write_gh_state(&state);
}

const FAST_ISSUE_ROUTE: &str =
    "[harness.issue_routes.fast]\nharness = 'codex'\nmodel = 'gpt-6.1-sol'\neffort = 'high'\n";

#[test]
fn a_trusted_route_label_can_run_when_pickups_default_is_at_its_limit() {
    let scenario = ready_ticket();
    ready_issue_with_routes(&scenario, 7, &[("route:fast", "acme")]);
    scenario.plan_usage_is(serde_json::json!({"claude": {
        "observed_at": chrono::Utc::now().to_rfc3339(),
        "cooldown": {"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"}
    }}));
    scenario.user_config_is(FAST_ISSUE_ROUTE);

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    let calls = scenario.codex_calls();
    assert!(
        calls.iter().any(|call| {
            let args = call["argv"].as_array().unwrap();
            args.windows(2).any(|pair| pair == ["-m", "gpt-6.1-sol"])
                && args
                    .iter()
                    .any(|arg| arg == "model_reasoning_effort=\"high\"")
        }),
        "{calls:#?}"
    );
    assert!(sessions_and_test_calls(&scenario).0.is_empty());
}

#[test]
fn pickup_passes_over_bad_issue_routes_without_making_a_claim() {
    let scenario = ready_ticket();
    scenario.user_config_is(&format!(
        "[harness]\ndefault = 'codex'\n{FAST_ISSUE_ROUTE}\n\
         [harness.issue_routes.held]\nharness = 'claude'\nmodel = 'opus'\n\
         [harness.issue_routes.unknown-model]\nharness = 'codex'\nmodel = 'bogus-model'\n"
    ));
    ready_issue_with_routes(&scenario, 1, &[("route:held", "acme")]);
    ready_issue_with_routes(&scenario, 2, &[("route:missing", "acme")]);
    ready_issue_with_routes(
        &scenario,
        3,
        &[("route:fast", "acme"), ("route:other", "acme")],
    );
    ready_issue_with_routes(&scenario, 4, &[("route:unknown-model", "acme")]);
    scenario.plan_usage_is(serde_json::json!({"claude": {
        "observed_at": chrono::Utc::now().to_rfc3339(),
        "cooldown": {"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"}
    }}));

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    for diagnostic in [
        "#1 passed over: route:held:",
        "#2 passed over: route:missing has no entry",
        "#3 passed over: conflicting route labels",
        "#4 passed over: route:unknown-model cannot run:",
    ] {
        assert!(result.stderr.contains(diagnostic), "{}", result.stderr);
    }
    for (number, labels) in [
        (1, vec!["route:held"]),
        (2, vec!["route:missing"]),
        (3, vec!["route:fast", "route:other"]),
        (4, vec!["route:unknown-model"]),
    ] {
        assert_eq!(
            scenario.issue_labels(number),
            [&[READY_FOR_AGENT], labels.as_slice()].concat()
        );
    }
    assert_eq!(
        scenario.origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup"]),
        ""
    );
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.codex_calls().len(), 1);
}

#[test]
fn an_untrusted_issue_route_reapplication_leaves_pickup_on_its_default() {
    let scenario = ready_ticket();
    scenario.user_config_is(FAST_ISSUE_ROUTE);
    ready_issue_with_routes(
        &scenario,
        7,
        &[("route:fast", "visitor"), ("route:unknown", "visitor")],
    );
    let mut state = scenario.gh_state();
    let events = state["trust_events"]["7"].as_array_mut().unwrap();
    let mut prior = events[1].clone();
    prior["actor"]["login"] = "acme".into();
    events.insert(1, prior.clone());
    prior["event"] = "unlabeled".into();
    events.insert(2, prior);
    scenario.write_gh_state(&state);

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert!(scenario.codex_calls().is_empty());
    assert_eq!(sessions_and_test_calls(&scenario).0.len(), 1);
}

#[test]
fn command_choices_override_the_named_issue_route() {
    for (args, expected_model, expected_effort) in [
        (["--model", "gpt-6-luna"], "gpt-6-luna", "high"),
        (["--effort", "max"], "gpt-6.1-sol", "max"),
        (["--harness", "claude"], "sonnet", "medium"),
    ] {
        let scenario = ready_ticket();
        scenario.user_config_is(&format!(
            "{FAST_ISSUE_ROUTE}\n[harness.claude]\nmodel = 'sonnet'\neffort = 'medium'\n"
        ));
        ready_issue_with_routes(&scenario, 7, &[("Route:FAST", "acme")]);

        let result = scenario.run(&["pickup", args[0], args[1]]);

        assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
        if args[0] == "--harness" {
            assert!(scenario.codex_calls().is_empty());
            let (sessions, _) = sessions_and_test_calls(&scenario);
            assert_eq!(sessions.len(), 1);
            assert!(
                sessions[0]
                    .windows(2)
                    .any(|pair| pair == ["--model", expected_model])
            );
            assert!(
                sessions[0]
                    .windows(2)
                    .any(|pair| pair == ["--effort", expected_effort])
            );
        } else {
            assert!(sessions_and_test_calls(&scenario).0.is_empty());
            let calls = scenario.codex_calls();
            assert_eq!(calls.len(), 1);
            let argv = calls[0]["argv"].as_array().unwrap();
            assert!(argv.windows(2).any(|pair| pair == ["-m", expected_model]));
            assert!(
                argv.iter()
                    .any(|arg| arg == &format!("model_reasoning_effort=\"{expected_effort}\""))
            );
        }
    }
}

#[test]
fn pickup_takes_a_specs_issue_route_without_looking_up_its_tickets_routes() {
    let scenario = ready_spec("");
    scenario.user_config_is(FAST_ISSUE_ROUTE);
    ready_issue_with_routes(&scenario, 7, &[("route:fast", "acme")]);
    ready_issue_with_routes(&scenario, 8, &[("route:unknown", "acme")]);

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert!(sessions_and_test_calls(&scenario).0.is_empty());
    let calls = scenario.codex_calls();
    for issue in [7, 8, 9] {
        assert!(
            calls.iter().any(|call| {
                call["prompt"]
                    .as_str()
                    .is_some_and(|prompt| prompt.contains(&scenario.issue_url(issue)))
                    && call["argv"]
                        .as_array()
                        .unwrap()
                        .windows(2)
                        .any(|pair| pair == ["-m", "gpt-6.1-sol"])
            }),
            "no mapped Codex session for #{issue}: {}",
            result.stderr
        );
    }
}

#[test]
fn the_issue_route_stays_on_implement_resume_and_repair_with_a_separate_security_route() {
    let scenario = Scenario::new();
    ready_issue_with_routes(&scenario, 7, &[("route:careful", "acme")]);
    scenario.user_config_is(
        "[harness.issue_routes.careful]\nharness = 'claude'\nmodel = 'opus'\neffort = 'high'\n\
         [security]\nreview = true\nroutes = [{ harness = 'codex', model = 'bogus-model' }, { harness = 'codex', model = 'gpt-6-luna', effort = 'medium' }]\n",
    );
    let security_review = r#"
if [ -n "${FAKE_CODEX_ERROR:-}" ]; then
    report=$(printf '%s' "$FAKE_CLAUDE_PROMPT" | sed -n 's/^Private report file: `\(.*\)`\.$/\1/p')
    printf '%s\n' '[]' > "$report"
    printf '%s\n' 'Security review: {"unaddressed_count":0,"findings":[],"pre_existing_count":0}' > "$FAKE_CLAUDE_FINAL_MESSAGE"
    exit 0
fi
"#;
    scenario.agent_does(security_review);
    // Claude's Model probe is its first call, before Implement and Resume.
    scenario.agent_does_in_session(2, &support::leaves_running("cargo test"));
    scenario.agent_does_in_session(
        3,
        &format!(
            "{}\ngh fake checks \"$(git rev-parse HEAD)\" '[{{\"name\":\"test\",\"conclusion\":\"failure\"}}]'\n",
            agent_opens_pr(7, "main")
        ),
    );
    scenario.agent_does_in_session(
        4,
        r#"
echo fix > fix.txt
git add fix.txt
git commit -qm 'Fix CI'
gh fake checks "$(git rev-parse HEAD)" '[{"name":"test","conclusion":"success"}]'
"#,
    );
    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    let (sessions, _) = sessions_and_test_calls(&scenario);
    assert_eq!(sessions.len(), 3, "{sessions:?}\n{}", result.stderr);
    for argv in &sessions {
        assert!(argv.windows(2).any(|pair| pair == ["--model", "opus"]));
        assert!(argv.windows(2).any(|pair| pair == ["--effort", "high"]));
    }
    assert!(sessions[1].iter().any(|arg| arg == "--resume"));
    assert!(
        result.stderr.contains("repair-1: session"),
        "{}",
        result.stderr
    );
    let review = scenario.codex_calls();
    assert_eq!(review.len(), 1, "{review:#?}");
    assert!(
        review[0]["prompt"]
            .as_str()
            .unwrap()
            .contains("guidance mode")
    );
    let argv = review[0]["argv"].as_array().unwrap();
    assert!(argv.windows(2).any(|pair| pair == ["-m", "gpt-6-luna"]));
    assert!(
        argv.iter()
            .any(|arg| arg == "model_reasoning_effort=\"medium\"")
    );
}

#[test]
fn a_trusted_issue_route_overrides_a_security_findings_ordinary_route() {
    let scenario = ready_ticket();
    ready_issue_with_routes(&scenario, 7, &[("route:fast", "acme")]);
    scenario.issue_labelled(7, &[READY_FOR_AGENT, "security-finding", "route:fast"]);
    scenario.user_config_is(&format!(
        "{FAST_ISSUE_ROUTE}\n[security]\nroutes = ['claude']\n"
    ));
    scenario.plan_usage_is(serde_json::json!({"claude": {
        "observed_at": chrono::Utc::now().to_rfc3339(),
        "cooldown": {"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"}
    }}));
    let result = scenario.run(&["pickup"]);
    assert!(!scenario.codex_calls().is_empty(), "{}", result.stderr);
}

#[test]
fn pickup_can_retake_a_sweep_eligible_handback_when_the_default_route_is_held() {
    let scenario = ready_ticket();
    ready_issue_with_routes(&scenario, 7, &[("route:fast", "acme")]);
    scenario.issue_labelled(
        7,
        &[READY_FOR_AGENT, AGENT_FAILED, IN_PROGRESS, "route:fast"],
    );
    scenario.user_config_is(FAST_ISSUE_ROUTE);
    scenario.plan_usage_is(serde_json::json!({"claude": {
        "observed_at": chrono::Utc::now().to_rfc3339(),
        "cooldown": {"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"}
    }}));
    let result = scenario.run(&["pickup"]);
    assert!(!scenario.codex_calls().is_empty(), "{}", result.stderr);
}

#[test]
fn a_model_claude_refuses_fails_the_pass_once_it_has_taken_an_issue_before_any_work() {
    let scenario = ready_ticket();
    scenario.agent_does_in_session(1, "echo 'no such model: Opus 5.5'\nexit 1");

    let result = scenario.run(&["pickup", "model", "Opus 5.5"]);

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    assert!(
        result.stderr.contains(
            "thirdshift: claude refused a test call on the Model Opus 5.5: no such model: Opus 5.5\n"
        ),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
    assert_eq!(scenario.claude_calls().len(), 1);
    assert!(
        !scenario
            .path("home/.thirdshift/logs/acme/widgets/commands")
            .exists(),
        "a Command log was kept"
    );
}

#[test]
fn an_issue_written_by_an_untrusted_account_is_passed_over() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    let mut state = scenario.gh_state();
    // With an untrusted association the author is checked by membership,
    // so it must not be the fake repository's owner, acme.
    state["author_associations"] = serde_json::json!({"7": "NONE"});
    state["issue_authors"] = serde_json::json!({"7": "outsider"});
    scenario.write_gh_state(&state);

    let result = scenario.run(&["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        &no_ready_issue_after(&["#7 issue author is not a Trusted account"]),
    );
    assert!(scenario.claude_calls().is_empty());
}

/// A GitHub App's bot opens issues with no trusted association. Its own
/// issues are thirdshift's work: the account its credentials act as is a
/// Trusted account. The fake's credentials act as `runner`.
#[test]
fn an_issue_written_by_the_account_thirdshift_acts_as_is_trusted() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.agent_does_for(7, &agent_opens_pr(7, "main"));
    let mut state = scenario.gh_state();
    state["author_associations"] = serde_json::json!({"7": "NONE"});
    state["issue_authors"] = serde_json::json!({"7": "runner"});
    scenario.write_gh_state(&state);

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
}

#[test]
fn an_issue_with_no_ready_labelling_history_is_passed_over() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    let mut state = scenario.gh_state();
    state["trust_events"] = serde_json::json!({"7": []});
    scenario.write_gh_state(&state);

    let result = scenario.run(&["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        &no_ready_issue_after(&["#7 has never been labelled ready-for-agent"]),
    );
}

#[test]
fn ready_labels_are_read_from_label_events_and_their_actors_trusted_by_membership() {
    for (association, actor, owner_type, collaborators, members) in [
        ("COLLABORATOR", "reader", "User", vec!["reader"], vec![]),
        ("MEMBER", "member", "Organization", vec![], vec!["member"]),
    ] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        scenario.agent_does_for(7, &agent_opens_pr(7, "main"));
        let mut state = scenario.gh_state();
        state["author_associations"] = serde_json::json!({"7": association});
        state["owner_type"] = serde_json::json!(owner_type);
        state["collaborators"] = serde_json::json!(collaborators);
        state["org_members"] = serde_json::json!(members);
        state["trust_events"] = serde_json::json!({"7": [
            {"created_at": "2020-01-01T00:00:00Z", "event": "labeled", "label": {"name": "ready-for-agent"}, "actor": {"login": "outsider"}},
            {"created_at": "2020-01-01T00:00:00Z", "event": "unlabeled", "label": {"name": "ready-for-agent"}, "actor": {"login": "acme"}},
            {"created_at": "2020-01-01T00:00:00Z", "event": "labeled", "label": {"name": "READY-for-AGENT"}, "actor": {"login": actor}},
            {"created_at": "2020-01-01T00:00:00Z", "event": "labeled", "label": {"name": "bug"}, "actor": {"login": "outsider"}}
        ]});
        scenario.write_gh_state(&state);

        let result = scenario.run(&["pickup"]);

        assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
        assert!(!result.stderr.contains("warning:"), "{}", result.stderr);
    }
}

#[test]
fn an_edit_whose_account_github_no_longer_knows_is_untrusted() {
    for kind in ["body", "title"] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        let mut state = scenario.gh_state();
        state["edits"] = serde_json::json!({"7": [
            {"kind": kind, "by": null, "at": "2020-01-03T00:00:00Z"}
        ]});
        scenario.write_gh_state(&state);

        let result = scenario.run(&["pickup"]);

        assert_skipped(
            &scenario,
            &result,
            &no_ready_issue_after(&[&format!(
                "#7 {kind} edited after it was marked ready by an account that is not a Trusted account"
            )]),
        );
    }
}

#[test]
fn an_untrusted_edit_is_found_before_a_later_edit_with_no_time() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    let mut state = scenario.gh_state();
    state["edits"] = serde_json::json!({"7": [
        {"kind": "body", "by": "outsider", "at": "2020-01-03T00:00:00Z"},
        {"kind": "body", "by": "acme", "at": null}
    ]});
    scenario.write_gh_state(&state);

    let result = scenario.run(&["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        &no_ready_issue_after(&[
            "#7 body edited after it was marked ready by an account that is not a Trusted account",
        ]),
    );
}

#[test]
fn a_ready_labelling_whose_account_github_no_longer_knows_is_untrusted() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    let mut state = scenario.gh_state();
    state["trust_events"] = serde_json::json!({"7": [
        {"created_at": "2020-01-01T00:00:00Z", "event": "labeled", "label": {"name": "ready-for-agent"}, "actor": null}
    ]});
    scenario.write_gh_state(&state);

    let result = scenario.run(&["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        &no_ready_issue_after(&[
            "#7 most recent ready-for-agent label actor is not a Trusted account",
        ]),
    );
}

#[test]
fn an_untrusted_edit_past_the_first_page_of_edit_history_is_found() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    let mut state = scenario.gh_state();
    let mut edits: Vec<_> = (0..100)
        .map(|_| serde_json::json!({"kind": "body", "by": "acme", "at": "2020-01-02T00:00:00Z"}))
        .collect();
    edits.push(serde_json::json!(
        {"kind": "body", "by": "outsider", "at": "2020-01-03T00:00:00Z"}
    ));
    state["edits"] = serde_json::json!({ "7": edits });
    scenario.write_gh_state(&state);

    let result = scenario.run(&["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        &no_ready_issue_after(&[
            "#7 body edited after it was marked ready by an account that is not a Trusted account",
        ]),
    );
}

#[test]
fn a_failed_label_actor_membership_lookup_starts_no_work() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    let mut state = scenario.gh_state();
    state["trust_events"] = serde_json::json!({"7": [
        {"created_at": "2020-01-01T00:00:00Z", "event": "labeled", "label": {"name": "ready-for-agent"}, "actor": {"login": "reader"}}
    ]});
    state["failing"] = serde_json::json!(["api --include repos/acme/widgets/collaborators/reader"]);
    scenario.write_gh_state(&state);

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("could not check Trusted account membership"),
        "{}",
        result.stderr
    );
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
}

#[test]
fn a_handed_back_branch_is_continued_without_losing_interrupted_work() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.origin_has_branch("issue-7", "main", &["Interrupted work"]);
    scenario.issue_timeline(
        7,
        &[
            (TimelineEvent::Labelled(IN_PROGRESS), 90),
            (TimelineEvent::Unlabelled(IN_PROGRESS), 61),
            (TimelineEvent::Labelled(READY_FOR_AGENT), 60),
        ],
    );
    scenario.agent_does_for(7, &agent_opens_pr(7, "main"));

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert_eq!(scenario.claude_calls()[0]["branch"], "issue-7");
    assert!(scenario.first_prompt().contains("You are continuing work"));
    assert_eq!(
        scenario.origin_log("issue-7"),
        Some(vec![
            "Work on 7".to_string(),
            "Interrupted work".to_string(),
            "Initial commit".to_string(),
        ])
    );
}

#[test]
fn a_same_second_hand_back_across_history_pages_continues_the_branch() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.origin_has_branch("issue-7", "main", &["Interrupted work"]);
    let mut events = vec![(TimelineEvent::Labelled(IN_PROGRESS), 90)];
    events.extend((0..98).map(|_| (TimelineEvent::Labelled("bug"), 65)));
    // The ready label ends one page; the Claim removal starts the next.
    events.extend([
        (TimelineEvent::Labelled(READY_FOR_AGENT), 60),
        (TimelineEvent::Unlabelled(IN_PROGRESS), 60),
    ]);
    scenario.issue_timeline(7, &events);
    scenario.agent_does_for(7, &agent_opens_pr(7, "main"));

    let result = scenario.run(&["pickup"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert_eq!(scenario.claude_calls()[0]["branch"], "issue-7");
    assert!(scenario.first_prompt().contains("You are continuing work"));
}

#[test]
fn a_handed_back_open_pr_is_continued_using_its_base() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.origin_has_branch("develop", "main", &["Develop work"]);
    scenario.launch_checks_out("develop");
    scenario.origin_has_branch("issue-7", "main", &["Interrupted work"]);
    let pr = scenario.github_has_pr("issue-7", "main", "OPEN");
    // These operations can all occur in the same second. Timeline order
    // still establishes the Claim ending before the hand-back.
    scenario.issue_timeline(
        7,
        &[
            (TimelineEvent::Labelled("In-Progress"), 60),
            (TimelineEvent::Unlabelled("IN-PROGRESS"), 60),
            (TimelineEvent::Labelled("Ready-For-Agent"), 60),
        ],
    );
    scenario.agent_does_for(
        7,
        "echo more > more.txt\ngit add more.txt\ngit commit -q -m Continued",
    );

    let result = scenario.run(&["pickup", "base", "develop"]);

    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
    assert_eq!(result.stdout, format!("{pr}\n"));
    assert_eq!(scenario.gh_state()["prs"].as_array().unwrap().len(), 1);
    assert!(scenario.first_prompt().contains("You are continuing work"));
    assert!(scenario.first_prompt().contains("The base branch is main."));
    assert_eq!(
        scenario.origin_log("issue-7"),
        Some(vec![
            "Continued".to_string(),
            "Interrupted work".to_string(),
            "Initial commit".to_string(),
        ])
    );
}

fn pickup_with_a_handed_back_self_merge_check_hold() -> Scenario {
    let scenario = Scenario::new();
    let check = scenario.path("hold-check");
    support::write_executable(&check, "#!/bin/sh\necho Day shift decides\nexit 1\n");
    scenario.user_config_is(&format!(
        "[merge]\nalways = true\nself_merge_check = {{ \"acme/widgets\" = {:?} }}\n",
        check.to_str().unwrap()
    ));
    ready_issue(&scenario, 7, &[]);
    scenario.agent_does_for(7, &agent_opens_pr(7, "main"));
    let held = scenario.run(&["pickup"]);
    let pr = pr_from(&scenario, "issue-7");
    assert_ended_with_pr(
        &held,
        &pr,
        "ready for review waiting for Self-merge check held: Day shift decides",
    );

    // Even an issue back in the Ready search should leave this open PR waiting.
    scenario.issue_labelled(7, &[READY_FOR_AGENT]);
    scenario.issue_timeline(
        7,
        &[
            (TimelineEvent::Labelled(IN_PROGRESS), 90),
            (TimelineEvent::Unlabelled(IN_PROGRESS), 70),
            (TimelineEvent::Labelled(READY_FOR_AGENT), 60),
        ],
    );
    scenario
}

#[test]
fn pickup_leaves_older_held_pr_open_when_a_newer_issue_branch_exists() {
    let scenario = pickup_with_a_handed_back_self_merge_check_hold();
    let branch = "issue-7-branch-2";
    scenario.origin_has_branch(branch, "main", &["Start another continuation"]);
    let head = scenario.origin_git(&["rev-parse", branch]);
    let calls = scenario.claude_calls().len();
    scenario.agent_does_for(
        7,
        "touch retried.txt\ngit add retried.txt\ngit commit -qm 'Retry issue'",
    );

    let result = scenario.run(&["pickup", "no-merge"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.claude_calls().len(), calls, "{}", result.stderr);
    assert_eq!(scenario.origin_git(&["rev-parse", branch]), head);
    assert_eq!(pr_from(&scenario, "issue-7")["state"], "OPEN");
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
}

#[test]
fn pickup_leaves_an_open_pull_request_held_by_the_self_merge_check() {
    let scenario = pickup_with_a_handed_back_self_merge_check_hold();
    let pr = pr_from(&scenario, "issue-7");
    let architect = scenario.run(&["architect"]);
    let security = scenario.run(&["secure"]);
    let activity = activity_log(&scenario);
    assert!(
        !activity.contains("Architect run skipped: Ready issue #7")
            && !activity.contains("Security run skipped: Ready issue #7"),
        "{activity}\nArchitect: {}\nSecurity: {}",
        architect.stderr,
        security.stderr
    );
    let agent_calls = scenario.claude_calls().len();
    ready_issue(&scenario, 8, &[]);
    scenario.agent_does_for(8, &agent_opens_pr(8, "main"));

    let next = scenario.run(&["pickup", "no-merge"]);

    assert_eq!(next.code, Some(0), "{}", next.stderr);
    assert!(
        next.stderr.contains(&format!(
            "waits for the Day shift on PR {}: Self-merge check held: Day shift decides",
            pr["url"].as_str().unwrap()
        )),
        "{}",
        next.stderr
    );
    assert_ended_with_pr(&next, &pr_from(&scenario, "issue-8"), "ready for review");
    assert_eq!(scenario.claude_calls().len(), agent_calls + 1);
    assert_eq!(scenario.issue_labels(7), [READY_FOR_AGENT]);
}

#[test]
fn pickup_reports_the_hold_as_the_reason_no_issue_was_taken() {
    let scenario = pickup_with_a_handed_back_self_merge_check_hold();
    let waiting = scenario.run(&["pickup", "no-merge"]);
    assert_eq!(waiting.code, Some(0), "{}", waiting.stderr);
    assert!(waiting.stdout.is_empty(), "{}", waiting.stdout);
    assert!(
        waiting
            .stderr
            .contains("Self-merge check held: Day shift decides"),
        "{}",
        waiting.stderr
    );
    assert!(
        !waiting
            .stderr
            .contains("is reserved by another run or is no longer Ready"),
        "{}",
        waiting.stderr
    );
    assert!(
        !waiting
            .stderr
            .contains("check refs/heads/thirdshift/pickup/7"),
        "{}",
        waiting.stderr
    );
    let activity = activity_log(&scenario);
    assert!(!activity.contains("it can reserve"), "{activity}");
}

#[test]
fn independent_activity_does_not_block_pickup() {
    let scenario = pickup_with_a_handed_back_self_merge_check_hold();
    ready_issue(&scenario, 8, &[]);
    scenario.agent_does_for(8, &agent_opens_pr(8, "main"));
    std::fs::create_dir_all(scenario.path("home/.thirdshift/logs/other/repo/activity.log"))
        .unwrap();

    let result = scenario.run(&["pickup", "no-merge"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-8"), "ready for review");
}

#[test]
fn closed_spec_standing_reads_branch_history_once() {
    let scenario = spec_with_every_ticket_closed();
    scenario.origin_has_branch("issue-7", "main", &["Landed Tickets"]);
    scenario.github_has_pr("issue-7", "main", "OPEN");
    hand_back_spec(&scenario);

    let result = scenario.run(&["architect"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(activity_log(&scenario).contains("Architect run skipped: Ready issue #7"));
    let calls = scenario.gh_calls_of("pr", "list");
    let reads = calls
        .iter()
        .filter(|call| {
            call.windows(2)
                .any(|pair| pair == ["--search", "head:issue-7"])
        })
        .count();
    assert_eq!(reads, 1, "{calls:?}");
}

#[test]
fn a_recent_hand_back_on_a_later_history_page_waits_for_settling() {
    let scenario = Scenario::new();
    ready_issue(&scenario, 7, &[]);
    scenario.origin_has_branch("issue-7", "main", &["Interrupted work"]);
    let mut events = vec![(TimelineEvent::Labelled(IN_PROGRESS), 90)];
    events.extend((0..101).map(|_| (TimelineEvent::Labelled("bug"), 65)));
    events.extend([
        (TimelineEvent::Unlabelled(IN_PROGRESS), 2),
        (TimelineEvent::Labelled(READY_FOR_AGENT), 1),
    ]);
    scenario.issue_timeline(7, &events);

    let result = scenario.run(&["pickup"]);

    assert_skipped(
        &scenario,
        &result,
        &no_ready_issue_after(&[LABELLED_TOO_RECENTLY]),
    );
}

#[test]
fn label_history_is_read_past_one_page_before_accepting_or_rejecting_a_hand_back() {
    for handed_back in [true, false] {
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        scenario.origin_has_branch("issue-7", "main", &["Interrupted work"]);
        let mut events = vec![
            (TimelineEvent::Labelled(IN_PROGRESS), 90),
            (TimelineEvent::Unlabelled(IN_PROGRESS), 80),
            (TimelineEvent::Labelled(READY_FOR_AGENT), 70),
        ];
        events.extend((0..205).map(|_| (TimelineEvent::Labelled("bug"), 65)));
        events.extend([
            (TimelineEvent::Labelled(IN_PROGRESS), 62),
            (TimelineEvent::Unlabelled(IN_PROGRESS), 61),
        ]);
        if handed_back {
            events.push((TimelineEvent::Labelled(READY_FOR_AGENT), 60));
            scenario.agent_does_for(7, &agent_opens_pr(7, "main"));
        }
        scenario.issue_timeline(7, &events);

        let result = scenario.run(&["pickup"]);

        if handed_back {
            assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
        } else {
            assert_skipped(
                &scenario,
                &result,
                &no_ready_issue_after(&[
                    "#7 started: issue-7 is on origin; no ready-for-agent hand-back after the last Claim ended",
                ]),
            );
        }
    }
}

#[test]
fn started_work_requires_a_hand_back_after_the_last_claim_ended() {
    use TimelineEvent::{Labelled as On, Unlabelled as Off};
    let claim = On(IN_PROGRESS);
    let end = Off(IN_PROGRESS);
    let ready = On(READY_FOR_AGENT);
    let histories = [
        vec![],
        vec![ready],
        vec![end, ready],
        vec![claim, ready],
        vec![claim, ready, end],
        vec![claim, end],
        vec![claim, end, ready, claim, end],
        vec![claim, end, ready, claim, ready, end],
        vec![claim, end, ready, Off(READY_FOR_AGENT)],
    ];
    for history in histories {
        let never_claimed = !history.iter().any(|event| matches!(event, On(IN_PROGRESS)));
        let scenario = Scenario::new();
        ready_issue(&scenario, 7, &[]);
        scenario.origin_has_branch("issue-7", "main", &["Human or interrupted work"]);
        // These histories require a ready label strictly before the Claim
        // ends; a same-second swap is now a valid hand-back.
        let events: Vec<_> = history
            .into_iter()
            .enumerate()
            .map(|(index, event)| (event, 90 - index as i64))
            .collect();
        scenario.issue_timeline(7, &events);

        let result = scenario.run(&["pickup"]);

        assert_skipped(
            &scenario,
            &result,
            &no_ready_issue_after(&[if never_claimed {
                "#7 started: issue-7 is on origin and thirdshift never claimed it; run thirdshift https://github.com/acme/widgets/issues/7 to continue it"
            } else {
                "#7 started: issue-7 is on origin; no ready-for-agent hand-back after the last Claim ended"
            }]),
        );
    }
}

#[test]
fn an_unusable_security_harness_falls_back_before_the_pickup_dispatches_its_run() {
    let scenario = ready_ticket();
    scenario.user_config_is(
        r#"
[harness]
default = "codex"

[harness.claude]
model = "claude-opus-5-5"

[security]
harness = "claude"
review = true
"#,
    );
    scenario.agent_does_in_session(1, "echo 'no such model'\nexit 1");
    scenario.agent_does_for_in_session(7, 2, r#"
report=$(printf '%s' "$FAKE_CLAUDE_PROMPT" | sed -n 's/^Private report file: `\(.*\)`\.$/\1/p')
test -n "$report"
printf '[]\n' > "$report"
printf '%s\n' 'Security review: {"unaddressed_count":0,"findings":[],"pre_existing_count":0}' > "$FAKE_CLAUDE_FINAL_MESSAGE"
"#);

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert!(
        result.stderr.contains(
            "warning: Security review on claude can't be used (claude refused a test call on the Model claude-opus-5-5: no such model); reviewing on codex, the default Harness\n"
        ),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.issue_labels(7), NO_LABELS);
    assert_eq!(scenario.codex_calls().len(), 2);
    assert_eq!(scenario.claude_calls().len(), 1);
    assert!(
        pr_from(&scenario, "issue-7")["body"]
            .as_str()
            .unwrap()
            .contains("No unaddressed introduced findings.")
    );
}

#[test]
fn a_spec_issue_route_preserves_the_security_routes_utilization_ceiling_for_its_tickets() {
    let scenario = ready_spec("");
    ready_issue_with_routes(&scenario, 7, &[("route:fast", "acme")]);
    scenario.user_config_is(&format!(
        "{FAST_ISSUE_ROUTE}\n[security]\nreview = true\n\
         routes = [{{ harness = 'codex', model = 'gpt-6-luna', max_utilization = 50 }}, 'claude']\n"
    ));
    let now = chrono::Utc::now().to_rfc3339();
    scenario.plan_usage_is(serde_json::json!({"codex": {
        "observed_at": now, "read_at": now,
        "windows": [{"name": "five_hour", "used_percent": 90.0, "resets_at": "2096-10-02T07:06:40Z"}]
    }}));
    let review = r#"
if printf '%s' "$FAKE_CLAUDE_PROMPT" | grep -q 'guidance mode'; then
    report=$(printf '%s' "$FAKE_CLAUDE_PROMPT" | sed -n 's/^Private report file: `\(.*\)`\.$/\1/p')
    printf '%s\n' '[]' > "$report"
    printf '%s\n' 'Security review: {"unaddressed_count":0,"findings":[],"pre_existing_count":0}' > "$FAKE_CLAUDE_FINAL_MESSAGE"
    exit 0
fi
"#;
    scenario.agent_does(review);
    for ticket in [8, 9] {
        scenario.agent_does_for(
            ticket,
            &format!("{review}\n{}", agent_opens_pr(ticket, "issue-7")),
        );
    }

    let result = scenario.run(&["pickup"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let calls = scenario.codex_calls();
    assert!(
        !calls.iter().any(|call| call["prompt"]
            .as_str()
            .unwrap_or("")
            .contains("guidance mode")),
        "{}",
        result.stderr
    );
    let reviews = scenario
        .claude_calls()
        .iter()
        .filter(|call| {
            call["prompt"]
                .as_str()
                .unwrap_or("")
                .contains("guidance mode")
        })
        .count();
    assert_eq!(reviews, 3, "{}", result.stderr);
}

#[test]
fn pickup_sweeps_and_runs_a_handed_back_issue_on_its_own_route() {
    let scenario = ready_ticket();
    ready_issue_with_routes(&scenario, 7, &[("route:fast", "acme")]);
    scenario.issue_labelled(
        7,
        &[READY_FOR_AGENT, IN_PROGRESS, AGENT_FAILED, "route:fast"],
    );
    scenario.user_config_is(FAST_ISSUE_ROUTE);
    scenario.plan_usage_is(serde_json::json!({"claude": {
        "observed_at": chrono::Utc::now().to_rfc3339(),
        "cooldown": {"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"}
    }}));

    let result = scenario.run(&["pickup"]);
    assert!(
        result
            .stderr
            .contains("taking in-progress and agent-failed off #7"),
        "{}",
        result.stderr
    );
    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
}

#[test]
fn configuring_a_named_route_does_not_change_unlabelled_security_finding_admission() {
    for named in ["", FAST_ISSUE_ROUTE] {
        let scenario = ready_ticket();
        ready_issue(&scenario, 7, &["security-finding"]);
        scenario.user_config_is(&format!("{named}\n[security]\nroutes = ['codex']\n"));
        scenario.plan_usage_is(serde_json::json!({"claude": {
            "observed_at": chrono::Utc::now().to_rfc3339(),
            "cooldown": {"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"}
        }}));
        let result = scenario.run(&["pickup"]);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert!(scenario.codex_calls().is_empty(), "{}", result.stderr);
        assert_eq!(
            scenario.issue_labels(7),
            [READY_FOR_AGENT, "security-finding"]
        );
    }
}

#[test]
fn an_unstartable_later_security_route_does_not_hide_a_working_route() {
    let scenario = ready_ticket();
    ready_issue_with_routes(&scenario, 7, &[("route:fast", "acme")]);
    scenario.user_config_is(&format!(
        "{FAST_ISSUE_ROUTE}\n[security]\nreview = true\n\
         routes = ['agy', {{ harness = 'claude', model = 'bogus-claude-model' }}, {{ harness = 'codex', model = 'gpt-6-luna' }}]\n"
    ));
    scenario.plan_usage_is(serde_json::json!({"agy": {
        "observed_at": chrono::Utc::now().to_rfc3339(),
        "cooldown": {"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"}
    }}));
    scenario.agent_does_for(7, &format!(r#"
if printf '%s' "$FAKE_CLAUDE_PROMPT" | grep -q 'guidance mode'; then
    if [ -z "${{FAKE_CODEX_ERROR:-}}" ]; then
        printf '%s\n' 'no such model: bogus-claude-model' > "$FAKE_CLAUDE_FINAL_MESSAGE"
        exit 1
    fi
    report=$(printf '%s' "$FAKE_CLAUDE_PROMPT" | sed -n 's/^Private report file: `\(.*\)`\.$/\1/p')
    printf '%s\n' '[]' > "$report"
    printf '%s\n' 'Security review: {{"unaddressed_count":0,"findings":[],"pre_existing_count":0}}' > "$FAKE_CLAUDE_FINAL_MESSAGE"
    exit 0
fi
{}
"#, agent_opens_pr(7, "main")));
    let result = scenario.run(&["pickup"]);
    assert!(
        scenario.codex_calls().iter().any(|call| call["prompt"]
            .as_str()
            .unwrap_or("")
            .contains("guidance mode")),
        "{}",
        result.stderr
    );
    assert_ended_with_pr(&result, &pr_from(&scenario, "issue-7"), "ready for review");
}
