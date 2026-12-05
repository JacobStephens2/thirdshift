mod support;

use support::{Scenario, write_executable};

const OPEN_PR: &str = r#"
echo feature > feature.txt
git add feature.txt
git commit -qm 'Add feature'
gh pr create --base main --head issue-7 --title 'Add feature' --body "${OPENING_PR_BODY:-Closes #7}"
"#;

const RELEASE_POLICY: &str = r#"#!/bin/sh
set -eu
start_lane=$(printf '%s\n' "$PR_BODY_AT_START" | sed -n '/^Release Lane: /p')
current_lane=$(printf '%s\n' "$PR_BODY" | sed -n '/^Release Lane: /p')
if [ -n "$start_lane" ] && [ "$start_lane" != "$current_lane" ]; then
    echo 'Release Lane changed during this Command'
    exit 1
fi
"#;

fn configure(scenario: &Scenario, command: &str) {
    scenario.user_config_is(&format!(
        "[merge]\nalways = true\nself_merge_check = {{ \"Acme/Widgets\" = {command:?} }}\n"
    ));
}

fn host_check(scenario: &Scenario, script: &str) {
    let path = scenario.path("self merge check");
    write_executable(&path, script);
    configure(scenario, &format!("'{}' 'one argument'", path.display()));
}

#[test]
fn a_self_merge_check_hold_leaves_the_pull_request_ready() {
    let scenario = Scenario::new();
    host_check(
        &scenario,
        "#!/bin/sh\nprintf '\\n  Day shift decides  \\nignored\\n'\nexit 7\n",
    );
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.agent_does(OPEN_PR);

    let resend = support::resend::ResendStandIn::replying(200, r#"{"id":"accepted"}"#);
    let result = scenario.run_with_env(
        &[
            &scenario.issue_url(7),
            "email-unless-merged",
            "day-shift@example.test",
        ],
        &[
            ("THIRDSHIFT_RESEND_URL", resend.url()),
            ("RESEND_API_KEY", "re_test_hold"),
        ],
    );

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(result.stdout.contains("/pull/1"), "{}", result.stderr);
    let state = scenario.gh_state();
    assert_eq!(state["prs"][0]["state"], "OPEN");
    assert_eq!(state["prs"][0]["isDraft"], false);
    assert!(scenario.issue_labels(7).is_empty());
    assert_eq!(scenario.claude_calls().len(), 1);
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
    assert!(scenario.origin_log("issue-7").is_some());

    let (log, notification) = support::resend::saved_notification(&scenario, "issue");
    let record_path = log.with_extension("command.json");
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(record_path).unwrap()).unwrap();
    assert_eq!(record["review_hold"], "self_merge_check");
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0].body["text"]
            .as_str()
            .unwrap()
            .contains("Day shift decides")
    );
    let inbox = scenario.run(&["status"]);
    assert!(
        inbox.stdout.contains("Ready for review"),
        "{}",
        inbox.stdout
    );
    for text in [
        result.stderr,
        std::fs::read_to_string(log).unwrap(),
        notification,
        inbox.stdout,
    ] {
        assert!(text.contains("Day shift decides"), "{text}");
        assert!(!text.contains("ignored"), "{text}");
    }
}

#[test]
fn a_passing_host_check_receives_the_opening_body_and_current_body() {
    let scenario = Scenario::new();
    host_check(
        &scenario,
        r#"#!/bin/sh
set -eu
test "$#" = 1 && test "$1" = 'one argument' || exit 2
test "$PR_NUMBER" = 1 && test "$REPOSITORY" = acme/widgets && test "$BASE_BRANCH" = main || exit 3
test "$PR_BODY_AT_START" = 'Closes #7' || exit 4
case "$PR_BODY" in *'Closes #7'*'Built with'*) exit 0 ;; *) exit 5 ;; esac
"#,
    );
    scenario.agent_does(OPEN_PR);

    let result = scenario.run(&[&scenario.issue_url(7), "--self-merge-check"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario.gh_state()["prs"][0]["state"],
        "MERGED",
        "{}",
        result.stderr
    );
    assert!(result.stderr.contains("exited 0"), "{}", result.stderr);
}

#[test]
fn a_base_branch_policy_checks_release_lanes_after_a_repair() {
    let review = "Release Lane: stakeholder-review";
    let ship = "Release Lane: auto-ship";
    for (opening_lane, repaired_lane, held) in [
        (review, ship, true),
        (review, review, false),
        ("", ship, false),
    ] {
        let scenario = Scenario::new();
        configure(&scenario, "check");
        scenario.origin_has_commit("main", "check", RELEASE_POLICY, "Add policy");
        scenario.agent_does(&format!(
            r#"OPENING_PR_BODY='Closes #7

{opening_lane}'
{OPEN_PR}
gh fake checks "$(git rev-parse HEAD)" '[{{"name":"test","conclusion":"failure"}}]'
"#
        ));
        scenario.agent_does_in_session(
            2,
            &format!(
                r#"
git commit --allow-empty -qm Repair
gh pr edit 1 --body 'Closes #7

{repaired_lane}'
gh fake checks "$(git rev-parse HEAD)" '[{{"name":"test","conclusion":"success"}}]'
"#
            ),
        );

        let result = scenario.run(&[&scenario.issue_url(7)]);

        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert_eq!(scenario.claude_calls().len(), 2, "{}", result.stderr);
        assert_eq!(
            result
                .stderr
                .contains("Release Lane changed during this Command"),
            held,
            "{opening_lane:?} to {repaired_lane:?}: {}",
            result.stderr
        );
        assert_eq!(
            scenario.gh_state()["prs"][0]["state"],
            if held { "OPEN" } else { "MERGED" },
            "{}",
            result.stderr
        );
        assert_eq!(
            scenario.gh_calls_of("pr", "merge").len(),
            usize::from(!held)
        );
    }
}

#[test]
fn a_continuation_keeps_the_body_from_branch_selection() {
    let scenario = Scenario::new();
    configure(&scenario, "check");
    scenario.origin_has_commit("main", "check", RELEASE_POLICY, "Add policy");
    scenario.origin_has_branch("issue-7", "main", &["Earlier work"]);
    scenario.github_has_pr("issue-7", "main", "OPEN");
    scenario.issue_labelled(7, &["ready-for-agent"]);
    let mut state = scenario.gh_state();
    state["prs"][0]["body"] = "Release Lane: stakeholder-review".into();
    // The Claim reads labels after the Continuation has selected the open PR.
    state["on_issue_view"]["7"] = serde_json::json!({
        "fields": "labels",
        "script": "gh fake pr issue-7 body '\"Release Lane: auto-ship\"'"
    });
    scenario.write_gh_state(&state);
    scenario.agent_does("");

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Release Lane changed during this Command"),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
}

#[test]
fn a_pr_body_edit_in_the_opening_session_keeps_the_opening_body() {
    let scenario = Scenario::new();
    configure(&scenario, "check");
    scenario.origin_has_commit("main", "check", RELEASE_POLICY, "Add policy");
    scenario.agent_does(&format!(
        r#"OPENING_PR_BODY='Closes #7

Release Lane: stakeholder-review'
{OPEN_PR}
gh pr edit 1 --body 'Closes #7

Release Lane: auto-ship'
"#,
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Release Lane changed during this Command"),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
}

#[test]
fn a_continuation_keeps_its_first_body_after_an_intervening_pr() {
    let scenario = Scenario::new();
    configure(&scenario, "check");
    scenario.origin_has_commit("main", "check", RELEASE_POLICY, "Add policy");
    scenario.origin_has_branch("issue-7", "main", &["Earlier work"]);
    scenario.github_has_pr("issue-7", "main", "OPEN");
    scenario.issue_labelled(7, &["ready-for-agent"]);
    let mut state = scenario.gh_state();
    state["prs"][0]["body"] = "Release Lane: stakeholder-review".into();
    state["on_issue_view"]["7"] = serde_json::json!({
        "fields": "labels",
        "script": "gh pr close 1\ngh pr create --base main --head issue-7 --title 'Temporary replacement' --body 'No lane'"
    });
    scenario.write_gh_state(&state);
    scenario.agent_does(
        r#"
set -e
gh pr close 2
gh fake pr issue-7 head '"old-replacement"'
gh fake pr issue-7 state '"OPEN"'
gh pr edit 1 --body 'Release Lane: auto-ship'
"#,
    );
    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Release Lane changed during this Command"),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
}

#[test]
fn a_pickup_continuation_keeps_the_body_from_its_first_read() {
    use support::TimelineEvent;

    let scenario = Scenario::new();
    configure(&scenario, "check");
    scenario.origin_has_commit("main", "check", RELEASE_POLICY, "Add policy");
    scenario.origin_has_branch("issue-7", "main", &["Earlier work"]);
    scenario.github_has_pr("issue-7", "main", "OPEN");
    scenario.issue_is(7, "OPEN");
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.issue_timeline(
        7,
        &[
            (TimelineEvent::Labelled("in-progress"), 62),
            (TimelineEvent::Unlabelled("in-progress"), 61),
            (TimelineEvent::Labelled("ready-for-agent"), 60),
        ],
    );
    let mut state = scenario.gh_state();
    state["prs"][0]["body"] = "Release Lane: stakeholder-review".into();
    scenario.write_gh_state(&state);
    scenario.agent_does("");

    let wrapper = scenario.path("bin/gh");
    let original = scenario.path("bin/original/gh");
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    std::fs::rename(&wrapper, original).unwrap();
    write_executable(
        &wrapper,
        r#"#!/bin/sh
set -eu
delegate="$(dirname "$0")/original/gh"
marker="${FAKE_GH_STATE%/*}/body-edited"
case " $* " in
    ' pr list '*" --search head:issue-7 "*)
        if [ ! -e "$marker" ]; then
            "$delegate" "$@"
            "$delegate" pr edit 1 --body 'Release Lane: auto-ship' >&2
            touch "$marker"
            exit 0
        fi
        ;;
esac
exec "$delegate" "$@"
"#,
    );

    let result = scenario.run(&["pickup"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(scenario.path("body-edited").exists(), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Release Lane changed during this Command"),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
}

#[test]
fn a_pickup_keeps_a_specs_first_body_when_an_earlier_reservation_loses() {
    use support::TimelineEvent;

    let scenario = Scenario::new();
    configure(&scenario, "check");
    scenario.origin_has_commit("main", "check", RELEASE_POLICY, "Add policy");
    scenario.origin_has_branch("issue-20", "main", &["Earlier work"]);
    scenario.origin_has_branch("thirdshift/pickup/8", "main", &[]);
    scenario.github_has_pr("issue-20", "main", "OPEN");
    scenario.spec_has_tickets(20, &[(7, &[])]);
    for number in [7, 8, 20] {
        scenario.issue_is(number, "OPEN");
        scenario.issue_labelled(number, &["ready-for-agent"]);
    }
    scenario.issue_timeline(
        20,
        &[
            (TimelineEvent::Labelled("in-progress"), 62),
            (TimelineEvent::Unlabelled("in-progress"), 61),
            (TimelineEvent::Labelled("ready-for-agent"), 60),
        ],
    );
    let mut state = scenario.gh_state();
    state["prs"][0]["body"] = "Release Lane: stakeholder-review".into();
    scenario.write_gh_state(&state);
    scenario.agent_does_for(
        7,
        r#"
set -e
echo ticket > ticket.txt
git add ticket.txt
git commit -qm 'Finish Ticket'
gh pr create --base issue-20 --head issue-7 --title 'Finish Ticket' --body 'Closes #7'
"#,
    );
    scenario.agent_does_for(20, "true");
    let wrapper = scenario.path("bin/gh");
    let original = scenario.path("bin/original/gh");
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    std::fs::rename(&wrapper, original).unwrap();
    write_executable(
        &wrapper,
        r#"#!/bin/sh
set -eu
delegate="$(dirname "$0")/original/gh"
marker="${FAKE_GH_STATE%/*}/body-edited"
case " $* " in
    ' pr list '*" --search head:issue-20 "*)
        if [ ! -e "$marker" ]; then
            "$delegate" "$@"
            "$delegate" pr edit 1 --body 'Release Lane: auto-ship' >&2
            touch "$marker"
            exit 0
        fi
        ;;
esac
exec "$delegate" "$@"
"#,
    );

    let result = scenario.run(&["pickup", "lowest-first"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(scenario.path("body-edited").exists(), "{}", result.stderr);
    assert!(
        result.stderr.contains("#8 is reserved by another run"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("taking Ready issue #20"),
        "{}",
        result.stderr
    );
    assert!(
        result
            .stderr
            .contains("Release Lane changed during this Command"),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    assert_eq!(scenario.gh_state()["prs"][1]["state"], "MERGED");
}

#[test]
fn a_continuation_uses_first_observation_for_another_actions_pr() {
    let scenario = Scenario::new();
    configure(&scenario, "check");
    scenario.origin_has_commit("main", "check", RELEASE_POLICY, "Add policy");
    scenario.origin_has_branch("issue-7", "main", &["Earlier work"]);
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.agent_does("");
    let wrapper = scenario.path("bin/gh");
    let original = scenario.path("bin/original/gh");
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    std::fs::rename(&wrapper, original).unwrap();
    write_executable(
        &wrapper,
        r#"#!/bin/sh
set -eu
delegate="$(dirname "$0")/original/gh"
marker="${FAKE_GH_STATE%/*}/other-pr-created"
if [ "${1-} ${2-} ${3-}" = 'pr view issue-7' ] && [ ! -e "$marker" ]; then
    status=0
    "$delegate" "$@" || status=$?
    test "$status" -ne 0
    "$delegate" pr create --base main --head issue-7 --title 'Other work' --body 'Release Lane: stakeholder-review' >/dev/null
    "$delegate" pr edit 1 --body 'Release Lane: auto-ship' >&2
    touch "$marker"
    exit "$status"
fi
exec "$delegate" "$@"
"#,
    );
    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        scenario.path("other-pr-created").exists(),
        "{}",
        result.stderr
    );
    assert_eq!(
        scenario.gh_state()["prs"][0]["state"],
        "MERGED",
        "{}",
        result.stderr
    );
}

#[test]
fn a_check_from_origin_base_receives_arguments_and_ignores_the_issue_branch_copy() {
    let scenario = Scenario::new();
    configure(&scenario, "./check 'release policy' review");
    scenario.origin_has_commit(
        "main",
        "check",
        r#"#!/bin/sh
test "$#" = 2 && test "$1" = 'release policy' && test "$2" = review || exit 2
echo Base policy
exit 1
"#,
        "Add policy",
    );
    scenario.agent_does(&format!(
        "printf '#!/bin/sh\\nexit 0\\n' > check\ngit add check\n{OPEN_PR}"
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(result.stderr.contains("Base policy"), "{}", result.stderr);
    let state = scenario.gh_state();
    assert_eq!(state["prs"][0]["state"], "OPEN");
    assert_eq!(state["prs"][0]["isDraft"], false);
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
}

#[test]
fn a_relative_policy_symlink_runs_the_script_committed_on_base() {
    let scenario = Scenario::new();
    configure(&scenario, "policy/check");
    scenario.origin_has_commit(
        "main",
        "policy/real-check",
        "#!/bin/sh\nexit 0\n",
        "Add policy",
    );
    scenario.launch_git(&["fetch", "origin", "main"]);
    scenario.launch_git(&["merge", "--ff-only", "origin/main"]);
    std::os::unix::fs::symlink("real-check", scenario.launch_dir().join("policy/check")).unwrap();
    scenario.launch_git(&["add", "policy/check"]);
    scenario.launch_git(&["commit", "-qm", "Add policy link"]);
    scenario.launch_git(&["push", "origin", "main"]);
    scenario.agent_does(OPEN_PR);

    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario.gh_state()["prs"][0]["state"],
        "MERGED",
        "{}",
        result.stderr,
    );
}

#[test]
fn a_repository_check_link_outside_the_commit_holds_with_its_path() {
    let scenario = Scenario::new();
    configure(&scenario, "check-link");
    write_executable(&scenario.path("work/host-check"), "#!/bin/sh\nexit 0\n");
    std::os::unix::fs::symlink("../host-check", scenario.launch_dir().join("check-link")).unwrap();
    scenario.launch_git(&["add", "check-link"]);
    scenario.launch_git(&["commit", "-qm", "Add policy link"]);
    scenario.launch_git(&["push", "origin", "main"]);
    scenario.agent_does(OPEN_PR);

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains(
            "Self-merge check held: Could not read repository script \"check-link\" from origin/main"
        ),
        "{}",
        result.stderr
    );
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
}

#[test]
fn a_missing_repository_check_names_the_path_in_the_hold() {
    let scenario = Scenario::new();
    configure(&scenario, "policy/check");
    scenario.agent_does(&format!(
        r#"
mkdir policy
printf '#!/bin/sh\nexit 0\n' > policy/check
git add policy/check
{OPEN_PR}
"#
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let inbox = scenario.run(&["status"]);
    assert!(
        inbox.stdout.contains(
            "Self-merge check held: Could not read repository script \"policy/check\" from origin/main"
        ),
        "{}\n{}",
        inbox.stdout,
        result.stderr
    );
    let state = scenario.gh_state();
    assert_eq!(state["prs"][0]["state"], "OPEN");
    assert_eq!(state["prs"][0]["isDraft"], false);
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
}

#[test]
fn a_base_branch_check_runs_with_literal_pathspecs_enabled() {
    let scenario = Scenario::new();
    configure(&scenario, "policy/check");
    scenario.origin_has_commit("main", "policy/check", "#!/bin/sh\nexit 0\n", "Add policy");
    scenario.agent_does(OPEN_PR);

    let result =
        scenario.run_with_env(&[&scenario.issue_url(7)], &[("GIT_LITERAL_PATHSPECS", "1")]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario.gh_state()["prs"][0]["state"],
        "MERGED",
        "{}",
        result.stderr
    );
}

#[test]
fn a_repository_check_path_occupied_by_a_directory_names_the_path_in_the_hold() {
    let scenario = Scenario::new();
    configure(&scenario, "policy/check");
    scenario.origin_has_commit(
        "main",
        "policy/check/README.md",
        "Policy directory\n",
        "Add policy directory",
    );
    scenario.agent_does(OPEN_PR);

    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);

    let inbox = scenario.run(&["status"]);
    assert!(
        inbox.stdout.lines().any(|line| {
            line.contains("Self-merge check held: ") && line.contains("policy/check")
        }),
        "{}\n{}",
        inbox.stdout,
        result.stderr
    );
}

#[test]
fn an_unstartable_check_holds_and_a_silent_exit_has_a_reason() {
    for (command, reason) in [
        (
            "/no/such/self-merge-check",
            "Self-merge check could not start",
        ),
        ("silent", "Self-merge check exited 9"),
        ("bad-interpreter", "Self-merge check could not start"),
    ] {
        let scenario = Scenario::new();
        match command {
            "silent" => host_check(&scenario, "#!/bin/sh\nexit 9\n"),
            "bad-interpreter" => host_check(&scenario, "#!/no/such/interpreter\n"),
            _ => configure(&scenario, command),
        }
        scenario.agent_does(OPEN_PR);

        let result = scenario.run(&[&scenario.issue_url(7)]);

        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert!(result.stderr.contains(reason), "{}", result.stderr);
        assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    }
}

#[test]
fn a_timed_out_check_leaves_the_pull_request_ready() {
    let scenario = Scenario::new();
    host_check(&scenario, "#!/bin/sh\nsleep 120\n");
    scenario.agent_does(OPEN_PR);

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("Self-merge check timed out"),
        "{}",
        result.stderr
    );
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
    assert_eq!(scenario.gh_state()["prs"][0]["isDraft"], false);
    assert!(scenario.issue_labels(7).is_empty());
}

#[test]
fn a_timed_out_check_keeps_its_printed_reason() {
    let scenario = Scenario::new();
    host_check(&scenario, "#!/bin/sh\necho Day shift decides\nsleep 120\n");
    scenario.agent_does(OPEN_PR);
    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Self-merge check held: Day shift decides"),
        "{}",
        result.stderr
    );
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
}

#[test]
fn a_passing_check_cannot_authorize_a_changed_body() {
    let scenario = Scenario::new();
    host_check(
        &scenario,
        r#"#!/bin/sh
set -eu
gh pr edit "$PR_NUMBER" --repo "$REPOSITORY" --body 'Edited during check'
"#,
    );
    scenario.agent_does(OPEN_PR);

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("PR body changed during the Self-merge check"),
        "{}",
        result.stderr
    );
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
    assert_eq!(scenario.gh_state()["prs"][0]["body"], "Edited during check");
}

#[test]
fn a_command_can_turn_the_check_off_and_needs_an_entry_to_turn_it_on() {
    let scenario = Scenario::new();
    scenario.agent_does(OPEN_PR);

    let result = scenario.run(&["merge", "self-merge-check", &scenario.issue_url(7)]);
    assert_eq!(result.code, Some(2), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("requires merge.self_merge_check for acme/widgets"),
        "{}",
        result.stderr
    );
    assert!(scenario.claude_calls().is_empty());

    host_check(&scenario, "#!/bin/sh\necho unexpected check\nexit 1\n");
    let result = scenario.run(&["--no-self-merge-check", &scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario.gh_state()["prs"][0]["state"],
        "MERGED",
        "{}",
        result.stderr
    );
    assert!(
        !result.stderr.contains("unexpected check"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_check_hold_from_pickup_does_not_take_a_failure_slot() {
    let scenario = Scenario::new();
    host_check(&scenario, "#!/bin/sh\necho Day shift decides\nexit 1\n");
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.agent_does(OPEN_PR);

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    assert!(scenario.issue_labels(7).is_empty());
    let again = scenario.run(&["pickup"]);
    assert_eq!(again.code, Some(0), "{}", again.stderr);
    assert_eq!(scenario.claude_calls().len(), 1, "{}", again.stderr);
    assert!(!again.stderr.contains("Failure limit"), "{}", again.stderr);
}
