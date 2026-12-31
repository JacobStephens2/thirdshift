//! Base branch maintenance through the public Fix Pass.
mod support;

use serde_json::json;
use support::Scenario;

const CI_RESERVATION: &str = "refs/heads/thirdshift/pickup/ci-red";
const BASE_PUSH_RUNS: &str = "repos/acme/widgets/actions/runs?branch=main&event=push&per_page=1";
const PASS: &[&str] = &["fix", "base", "main", "no-merge", "no-base-fix", "no-email"];

fn conflicting_pr(scenario: &Scenario) -> String {
    scenario.origin_has_branch("conflict", "main", &["Feature"]);
    scenario.origin_has_commit("conflict", "shared.txt", "feature", "Feature content");
    scenario.origin_has_commit("main", "shared.txt", "base", "Base content");
    let url = scenario.github_has_pr("conflict", "main", "OPEN");
    let mut state = scenario.gh_state();
    state["prs"][0]["mergeable"] = "CONFLICTING".into();
    scenario.write_gh_state(&state);
    scenario.agent_does(
        r#"
test -n "$(git ls-remote origin refs/thirdshift/reservations/1)"
case "$(gh api --paginate 'repos/acme/widgets/issues/1/labels?per_page=100')" in
  *in-progress*) ;;
  *) exit 1 ;;
esac
echo resolved > shared.txt
git add shared.txt
git commit -qm 'Resolve base conflict'
gh fake pr conflict mergeable '"MERGEABLE"'
gh fake checks "$(git rev-parse HEAD)" '[{"name":"test","conclusion":"success"}]'
"#,
    );
    url
}

fn assert_repaired(scenario: &Scenario, result: &support::RunResult, url: &str) {
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.claude_calls().len(), 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains(&format!("PR {url} is ready for review")),
        "{}",
        result.stderr
    );
    assert_eq!(
        scenario.origin_file("conflict", "shared.txt").as_deref(),
        Some("resolved\n")
    );
    let state = scenario.gh_state();
    assert_eq!(state["prs"][0]["isDraft"], false, "{state}");
    assert!(
        state["prs"][0]["labels"].as_array().unwrap().is_empty(),
        "{state}"
    );
    assert!(
        scenario
            .launch_git(&["ls-remote", "origin", "refs/thirdshift/reservations/*"])
            .is_empty()
    );
}

fn assert_maintenance_skipped(scenario: &Scenario, result: &support::RunResult, reason: &str) {
    let message = format!("Base branch CI step skipped: {reason}");
    // The shared scheduler log names the repository on the same line.
    assert!(
        result
            .stderr
            .lines()
            .any(|line| line.ends_with(&format!("acme/widgets: {message}"))),
        "{}",
        result.stderr
    );
    let activity =
        std::fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert!(activity.contains(&message), "{activity}");
    assert!(
        !activity.contains(&format!("Fix run skipped: {reason}")),
        "{activity}"
    );
    assert!(
        !result
            .stderr
            .contains(&format!("Fix run skipped: {reason}")),
        "{}",
        result.stderr
    );
}

fn assert_ci_reservation_released(scenario: &Scenario) {
    assert!(
        scenario
            .launch_git(&["ls-remote", "origin", CI_RESERVATION])
            .is_empty()
    );
}

#[test]
fn held_ci_reservation_still_repairs_a_conflicting_pr() {
    let scenario = Scenario::new();
    let url = conflicting_pr(&scenario);
    failed_base(&scenario, 1);
    let owner = scenario.origin_git(&["rev-parse", "main"]);
    scenario.origin_git(&["update-ref", CI_RESERVATION, owner.trim()]);
    let result = scenario.run(PASS);
    assert_repaired(&scenario, &result, &url);
    assert_maintenance_skipped(&scenario, &result, "Base branch CI is reserved on origin");
    assert_eq!(scenario.origin_git(&["rev-parse", CI_RESERVATION]), owner);
    assert_eq!(scenario.gh_calls_of("api", BASE_PUSH_RUNS).len(), 1);
    assert!(scenario.gh_calls_of("run", "rerun").is_empty());
    assert_eq!(scenario.gh_state()["prs"].as_array().unwrap().len(), 1);
}

#[test]
fn held_ci_reservation_skips_unreadable_base_step_and_repairs_pr() {
    let scenario = Scenario::new();
    let url = conflicting_pr(&scenario);
    failed_base(&scenario, 1);
    let owner = scenario.origin_git(&["rev-parse", "main"]);
    scenario.origin_git(&["update-ref", CI_RESERVATION, owner.trim()]);
    scenario.gh_fails(&format!("api {BASE_PUSH_RUNS}"));
    let reservation_updates = scenario.record_ci_reservation_updates();

    let result = scenario.run(PASS);

    assert_repaired(&scenario, &result, &url);
    assert_maintenance_skipped(&scenario, &result, "Base branch CI is reserved on origin");
    assert_eq!(scenario.origin_git(&["rev-parse", CI_RESERVATION]), owner);
    assert!(!reservation_updates.exists());
}

#[test]
fn held_ci_reservation_records_maintenance_skip_even_without_an_eligible_pr() {
    let scenario = Scenario::new();
    failed_base(&scenario, 1);
    let owner = scenario.origin_git(&["rev-parse", "main"]);
    scenario.origin_git(&["update-ref", CI_RESERVATION, owner.trim()]);
    for _ in 0..2 {
        let result = scenario.run(PASS);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert!(
            result.stderr.contains("no eligible pull request"),
            "{}",
            result.stderr
        );
        assert_maintenance_skipped(&scenario, &result, "Base branch CI is reserved on origin");
    }
    let activity =
        std::fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert_eq!(activity.lines().count(), 2, "{activity}");
    assert!(scenario.claude_calls().is_empty());
    assert_eq!(scenario.origin_git(&["rev-parse", CI_RESERVATION]), owner);
}

#[test]
fn green_base_ci_leaves_the_reservation_unwritten() {
    let scenario = Scenario::new();
    let tip = failed_base(&scenario, 1);
    let mut state = scenario.gh_state();
    state["runs"][0]["conclusion"] = "success".into();
    state["checks"][&tip] = json!([{"name":"test","conclusion":"success"}]);
    scenario.write_gh_state(&state);
    let reservation_updates = scenario.record_ci_reservation_updates();

    let result = scenario.run(PASS);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        !reservation_updates.exists(),
        "Fix updated the CI-red reservation for green Base CI"
    );
}

#[test]
fn pending_base_ci_still_repairs_a_conflicting_pr() {
    for (pending_workflow, failed_workflow) in [(false, false), (true, false), (false, true)] {
        let scenario = Scenario::new();
        let url = conflicting_pr(&scenario);
        let reservation_updates = scenario.record_ci_reservation_updates();
        if failed_workflow {
            failed_base(&scenario, 1);
        }
        let tip = scenario.origin_git(&["rev-parse", "main"]);
        let mut state = scenario.gh_state();
        if pending_workflow {
            state["runs"] = json!([{
                "id":900,"head_branch":"main","event":"push","head_sha":tip.trim(),
                "html_url":"https://github.com/acme/widgets/actions/runs/900",
                "status":"in_progress","run_attempt":2,"conclusion":null,
                "updated_at":"2020-01-01T00:00:00Z"
            }]);
        } else {
            let pending = json!({"name":"external","conclusion":"success","pending_polls":1000});
            if failed_workflow {
                state["checks"][tip.trim()]
                    .as_array_mut()
                    .unwrap()
                    .push(pending);
            } else {
                state["checks"][tip.trim()] = json!([pending]);
            }
        }
        scenario.write_gh_state(&state);
        let result = scenario.run(PASS);
        assert_repaired(&scenario, &result, &url);
        assert_maintenance_skipped(&scenario, &result, "CI on main is pending or re-running");
        assert!(
            !reservation_updates.exists(),
            "Fix updated the CI-red reservation for pending Base CI"
        );
        assert!(scenario.gh_calls_of("run", "rerun").is_empty());
        assert_eq!(scenario.gh_state()["prs"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn base_ci_rerun_already_requested_by_another_pass_is_not_repeated() {
    for command in [PASS, &["pickup"]] {
        let scenario = Scenario::new();
        failed_base(&scenario, 1);
        let mut state = scenario.gh_state();
        state["runs"][0]["status"] = "queued".into();
        state["runs"][0]["run_attempt"] = 2.into();
        state["runs"][0]["conclusion"] = serde_json::Value::Null;
        change_ci_on_reservation(&scenario, &state);

        let result = scenario.run(command);

        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert!(
            scenario.gh_calls_of("run", "rerun").is_empty(),
            "{command:?}"
        );
        assert_eq!(scenario.gh_calls_of("api", BASE_PUSH_RUNS).len(), 2);
        assert!(scenario.gh_calls_of("issue", "create").is_empty());
        assert!(scenario.claude_calls().is_empty());
        assert_ci_reservation_released(&scenario);
        if command == PASS {
            assert_maintenance_skipped(&scenario, &result, "CI on main is pending or re-running");
        }
    }
}

#[test]
fn fix_reruns_the_workflow_seen_under_the_reservation() {
    reruns_fresh_workflow(PASS);
}

#[test]
fn pickup_reruns_the_workflow_seen_under_the_reservation() {
    reruns_fresh_workflow(&["pickup"]);
}

fn reruns_fresh_workflow(command: &[&str]) {
    let scenario = Scenario::new();
    let tip = failed_base(&scenario, 1);
    let mut state = scenario.gh_state();
    different_failed_workflow(&mut state, &tip);
    change_ci_on_reservation(&scenario, &state);

    let result = scenario.run(command);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let requests = scenario.gh_calls_of("run", "rerun");
    assert_eq!(requests.len(), 1, "{command:?}: {requests:?}");
    assert_eq!(requests[0][2], "950", "{command:?}");
    assert!(requests[0].iter().any(|arg| arg == "--failed"));
    assert!(scenario.gh_calls_of("issue", "create").is_empty());
    assert!(scenario.gh_calls_of("pr", "create").is_empty());
    assert_ci_reservation_released(&scenario);
}

// Another host acts after the first CI read but before the Pass owns the ref.
fn change_ci_on_reservation(scenario: &Scenario, state: &serde_json::Value) {
    std::fs::write(
        scenario.path("ci-after-first-read.json"),
        serde_json::to_vec(state).unwrap(),
    )
    .unwrap();
    scenario.repo_has_hook(
        &scenario.origin_dir(),
        "post-receive",
        r#"#!/bin/sh
set -eu
while read old new ref; do
    if [ "$ref" = refs/heads/thirdshift/pickup/ci-red ] &&
       [ "$old" = 0000000000000000000000000000000000000000 ] &&
       grep -Fq 'actions/runs?branch=main&event=push&per_page=1' "$FAKE_GH_RECORD"; then
        mv ../ci-after-first-read.json "$FAKE_GH_STATE"
    fi
done
"#,
    );
}

#[test]
fn overlapping_fix_passes_do_not_rerun_ci_after_a_repair_is_published() {
    overlapping_passes_after_refused_rerun(PASS, PASS, "pr");
}

#[test]
fn overlapping_pickups_do_not_rerun_ci_after_a_ticket_is_published() {
    overlapping_passes_after_refused_rerun(&["pickup"], &["pickup"], "issue");
}

#[test]
fn overlapping_fix_does_not_rerun_after_pickup_publishes_the_same_failure() {
    overlapping_passes_after_refused_rerun(PASS, &["pickup"], "issue");
}

#[test]
fn overlapping_pickup_does_not_rerun_after_fix_publishes_the_same_failure() {
    overlapping_passes_after_refused_rerun(&["pickup"], PASS, "pr");
}

fn overlapping_passes_after_refused_rerun(
    waiting_pass: &[&str],
    first_pass: &[&str],
    publication: &str,
) {
    let scenario = Scenario::new();
    failed_base(&scenario, 1);
    scenario.user_config_is("[pass]\ncommand_limit = 2\n");
    scenario.gh_fails("run rerun");
    scenario.agent_does(FIX);
    scenario.repo_has_hook(
        &scenario.origin_dir(),
        "pre-receive",
        r#"#!/bin/sh
set -eu
while read old new ref; do
    if [ "$ref" = refs/heads/thirdshift/pickup/ci-red ] &&
       [ "$old" = 0000000000000000000000000000000000000000 ] &&
       mkdir ../pass-waiting-for-reservation 2>/dev/null; then
        for _ in $(seq 1 400); do
            [ -f ../resume-pass ] && exit 0
            sleep .05
        done
        exit 1
    fi
done
"#,
    );
    let waiting = scenario.run_until(waiting_pass, &[], "pass-waiting-for-reservation");

    let first = scenario.run(first_pass);
    let mut state = scenario.gh_state();
    state["failing"] = json!([]);
    scenario.write_gh_state(&state);
    std::fs::write(scenario.path("resume-pass"), "").unwrap();
    let result = waiting.finish();

    assert_eq!(first.code, Some(0), "{}", first.stderr);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario.gh_calls_of(publication, "create").len(),
        1,
        "{}",
        first.stderr
    );
    assert_eq!(
        scenario.gh_state()["runs"][0]["run_attempt"],
        1,
        "{}",
        result.stderr
    );
    assert_eq!(scenario.gh_calls_of("run", "rerun").len(), 1);
    assert_eq!(
        scenario.gh_calls_of("pr", "create").len() + scenario.gh_calls_of("issue", "create").len(),
        1
    );
}

#[test]
fn pickup_reruns_a_different_first_failed_workflow_on_the_reported_commit() {
    reruns_different_workflow_after_prior_fallback(&["pickup"], "issue");
}

#[test]
fn fix_reruns_a_different_first_failed_workflow_on_the_repaired_commit() {
    reruns_different_workflow_after_prior_fallback(PASS, "pr");
}

fn reruns_different_workflow_after_prior_fallback(pass: &[&str], publication: &str) {
    let scenario = Scenario::new();
    let tip = failed_base(&scenario, 1);
    scenario.gh_fails("run rerun");
    scenario.agent_does(FIX);
    let first = scenario.run(pass);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    assert_eq!(
        scenario.gh_calls_of(publication, "create").len(),
        1,
        "{}",
        first.stderr
    );

    let mut state = scenario.gh_state();
    state["failing"] = json!([]);
    different_failed_workflow(&mut state, &tip);
    scenario.write_gh_state(&state);

    let second = scenario.run(pass);

    assert_eq!(second.code, Some(0), "{}", second.stderr);
    assert_eq!(
        scenario.gh_calls_of(publication, "create").len(),
        1,
        "{}",
        second.stderr
    );
    assert_eq!(
        scenario.gh_state()["runs"][0]["run_attempt"],
        2,
        "{}",
        second.stderr
    );
    assert!(
        scenario
            .gh_calls_of("run", "rerun")
            .iter()
            .any(|call| call[2] == "950")
    );
}

fn different_failed_workflow(state: &mut serde_json::Value, tip: &str) {
    state["runs"][0]["id"] = json!(950);
    state["runs"][0]["html_url"] = json!("https://github.com/acme/widgets/actions/runs/950");
    state["runs"][0]["jobs"] = json!([{"id":951,"name":"lint","conclusion":"failure"}]);
    state["checks"][tip] = json!([{
        "id":951, "name":"lint", "conclusion":"failure",
        "url":"https://github.com/acme/widgets/actions/runs/950/job/951"
    }]);
}

fn failed_base(scenario: &Scenario, attempt: u64) -> String {
    let head = scenario
        .origin_git(&["rev-parse", "main"])
        .trim()
        .to_string();
    let mut state = scenario.gh_state();
    state["checks"][&head] = json!([{
        "id":901, "name":"test", "conclusion":"failure", "url":"https://github.com/acme/widgets/actions/runs/900/job/901"
    }]);
    state["runs"] = json!([{
        "id":900, "head_branch":"main", "event":"push", "head_sha":head,
        "html_url":"https://github.com/acme/widgets/actions/runs/900",
        "status":"completed", "conclusion":"failure", "updated_at":"2020-01-01T00:00:00Z",
        "run_attempt":attempt, "jobs":[{"id":901,"name":"test","conclusion":"failure"}]
    }]);
    scenario.write_gh_state(&state);
    head
}

#[test]
fn a_fix_pass_that_frees_orphaned_ci_red_reruns_base_ci_in_the_same_pass() {
    let scenario = Scenario::new();
    failed_base(&scenario, 1);
    let host = std::process::Command::new("hostname").output().unwrap();
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    let tree = scenario.launch_git(&["mktree"]);
    let message = format!(
        "orphan\n\nHost: {}\nProcess: {pid}\nStarted: {}",
        String::from_utf8(host.stdout).unwrap().trim(),
        chrono::Utc::now()
    );
    let sha = scenario.launch_git(&["commit-tree", tree.trim(), "-m", &message]);
    scenario.launch_git(&[
        "push",
        "-q",
        "origin",
        &format!("{}:{CI_RESERVATION}", sha.trim()),
    ]);

    let result = scenario.run(PASS);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("released orphaned reservation"),
        "{}",
        result.stderr
    );
    assert_eq!(
        scenario.gh_calls_of("run", "rerun").len(),
        1,
        "{}",
        result.stderr
    );
    assert_ci_reservation_released(&scenario);
}

#[test]
fn first_failed_base_attempt_is_rerun_and_the_pass_repairs_a_conflicting_pr() {
    let scenario = Scenario::new();
    let url = conflicting_pr(&scenario);
    failed_base(&scenario, 1);
    let result = scenario.run(PASS);
    assert_repaired(&scenario, &result, &url);
    assert_eq!(
        scenario.gh_calls_of("run", "rerun").len(),
        1,
        "{}",
        result.stderr
    );
    assert!(result.stderr.contains("re-running"), "{}", result.stderr);
    assert_maintenance_skipped(&scenario, &result, "CI on main is pending or re-running");
    assert_ci_reservation_released(&scenario);
    assert_eq!(scenario.gh_state()["prs"].as_array().unwrap().len(), 1);
    let again = scenario.run(PASS);
    assert_eq!(again.code, Some(0), "{}", again.stderr);
    assert_eq!(scenario.gh_calls_of("run", "rerun").len(), 1);
    assert_eq!(scenario.claude_calls().len(), 1);
    assert_maintenance_skipped(&scenario, &again, "CI on main is pending or re-running");
}

const FIX: &str = r#"
echo fixed > ci-fix.txt
git add ci-fix.txt
git commit -qm 'Fix base CI'
"#;

#[test]
fn unchanged_base_ci_fix_publishes_nothing_and_is_not_repeated() {
    let scenario = Scenario::new();
    let head = failed_base(&scenario, 2);
    scenario
        .agent_does("mkdir -p .validation-logs\nprintf 'test output' > .validation-logs/check.log");
    let result = scenario.run(PASS);
    assert!(
        scenario.gh_calls_of("pr", "create").is_empty(),
        "A CI-fix session that committed nothing tried to open a PR: {}",
        result.stderr
    );
    let branch = format!("fix-main-{}", &head[..7]);
    assert!(
        scenario
            .launch_git(&["ls-remote", "origin", &format!("refs/heads/{branch}")])
            .is_empty(),
        "An unchanged repair branch was pushed"
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let reason = format!("CI-fix found nothing to change on main at {head}");
    assert!(result.stderr.contains(&reason), "{}", result.stderr);
    let activity =
        std::fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert!(activity.contains(&reason), "{activity}");
    assert_eq!(scenario.claude_calls().len(), 1);
    assert!(scenario.gh_calls_of("run", "rerun").is_empty());
    assert_ci_reservation_released(&scenario);
    scenario.assert_cleaned_up(&branch);

    let again = scenario.run(PASS);
    assert_eq!(again.code, Some(0), "{}", again.stderr);
    assert_eq!(scenario.claude_calls().len(), 1, "{}", again.stderr);
    assert!(scenario.gh_calls_of("pr", "create").is_empty());
    assert!(scenario.gh_calls_of("run", "rerun").is_empty());
    assert_ci_reservation_released(&scenario);
}

#[test]
fn unchanged_base_attempt_does_not_rerun_after_refusal() {
    let scenario = Scenario::new();
    let head = failed_base(&scenario, 1);
    scenario.gh_fails("run rerun");
    scenario.agent_does("true");
    let first = scenario.run(PASS);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    assert!(
        first
            .stderr
            .contains(&format!("CI-fix found nothing to change on main at {head}")),
        "{}",
        first.stderr
    );
    assert_eq!(scenario.claude_calls().len(), 1);
    assert_eq!(scenario.gh_calls_of("run", "rerun").len(), 1);
    assert!(scenario.gh_calls_of("pr", "create").is_empty());

    let mut state = scenario.gh_state();
    state["failing"] = json!([]);
    scenario.write_gh_state(&state);
    let second = scenario.run(PASS);
    assert_eq!(second.code, Some(0), "{}", second.stderr);
    assert_eq!(scenario.claude_calls().len(), 1);
    assert_eq!(
        scenario.gh_calls_of("run", "rerun").len(),
        1,
        "A later Pass re-ran checks after the unchanged repair: {}",
        second.stderr
    );
}

#[test]
fn unchanged_base_attempt_is_scoped_to_the_base_and_full_commit() {
    let scenario = Scenario::new();
    let head = failed_base(&scenario, 2);
    scenario.origin_has_branch("release", "main", &[]);
    scenario.agent_does("true");
    let first = scenario.run(PASS);
    assert_eq!(first.code, Some(0), "{}", first.stderr);

    let mut state = scenario.gh_state();
    state["runs"][0]["head_branch"] = "release".into();
    scenario.write_gh_state(&state);
    let release = scenario.run(&["fix", "base", "release", "no-merge", "no-email"]);
    assert_eq!(release.code, Some(0), "{}", release.stderr);
    assert_eq!(scenario.claude_calls().len(), 2, "{}", release.stderr);
    assert!(
        release.stderr.contains(&format!(
            "CI-fix found nothing to change on release at {head}"
        )),
        "{}",
        release.stderr
    );

    scenario.origin_has_commit("main", "next.txt", "next", "New Base branch commit");
    let next = failed_base(&scenario, 2);
    assert_ne!(next, head);
    scenario.agent_does(FIX);
    let changed = scenario.run(PASS);
    assert_eq!(changed.code, Some(0), "{}", changed.stderr);
    assert_eq!(scenario.claude_calls().len(), 3, "{}", changed.stderr);
    assert_eq!(
        scenario.gh_state()["prs"][0]["head"],
        format!("fix-main-{}", &next[..7])
    );
    assert_eq!(scenario.gh_state()["prs"][0]["isDraft"], false);
    assert_ci_reservation_released(&scenario);
}

#[test]
fn base_ci_notification_keeps_the_authored_pr_title() {
    let scenario = Scenario::new();
    failed_base(&scenario, 2);
    scenario.agent_does(FIX);
    let resend = support::resend::ResendStandIn::replying(200, r#"{"id":"accepted"}"#);
    let result = scenario.run_with_env(
        &["fix", "no-merge", "email", "me@example.com"],
        &[
            ("THIRDSHIFT_RESEND_URL", resend.url()),
            ("RESEND_API_KEY", "re_test_titles"),
        ],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let request = &requests[0];
    assert_eq!(
        request.body["subject"],
        "[thirdshift] acme/widgets Fix run #1 Fix CI on main: test: ready for review"
    );
    let text = request.body["text"].as_str().unwrap();
    assert!(text.contains("Pull request: https://github.com/acme/widgets/pull/1\nTitle:        Fix CI on main: test\n"), "{text}");
    support::resend::assert_saved_notification(&scenario, "fix", request);
}

#[test]
fn merge_base_fix_self_merges_only_the_new_base_repair() {
    for config in ["", "[merge]\nalways = true\n"] {
        for no_merge in [false, true] {
            let scenario = Scenario::new();
            scenario.user_config_is(config);
            failed_base(&scenario, 2);
            scenario.agent_does(FIX);
            let word = if no_merge {
                "--merge-base-fix"
            } else {
                "merge-base-fix"
            };
            let mut args = vec!["fix", "base", "main", word, "no-email"];
            if no_merge {
                args.push("no-merge");
            }
            let result = scenario.run(&args);
            assert_eq!(result.code, Some(0), "{}", result.stderr);
            let state = scenario.gh_state();
            assert_eq!(state["prs"][0]["state"], "MERGED", "{}", result.stderr);
            assert_eq!(scenario.claude_calls().len(), 1, "{}", result.stderr);
            assert_eq!(scenario.gh_calls_of("pr", "merge").len(), 1);
        }
    }
}

#[test]
fn a_base_ci_repair_obeys_the_self_merge_check() {
    for (check_exit, state) in [(1, "OPEN"), (0, "MERGED")] {
        let scenario = Scenario::new();
        scenario.origin_has_commit(
            "main",
            "check",
            &format!("#!/bin/sh\necho base hold\nexit {check_exit}\n"),
            "Add check",
        );
        scenario.user_config_is("[merge]\nself_merge_check = { \"acme/widgets\" = \"check\" }\n");
        failed_base(&scenario, 2);
        scenario.agent_does(FIX);

        let result = scenario.run(&["fix", "base", "main", "merge-base-fix", "no-email"]);

        assert_eq!(result.code, Some(0), "{}", result.stderr);
        let pr = &scenario.gh_state()["prs"][0];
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
        if check_exit == 1 {
            assert!(result.stderr.contains("base hold"), "{}", result.stderr);
        }
    }
}

fn recorded_review(scenario: &Scenario, branch: &str) {
    let head = scenario.origin_git(&["rev-parse", branch]);
    let mut state = scenario.gh_state();
    state["prs"][0]["comments"] = json!([{
        "body": format!("<!-- thirdshift-review {} -->", json!({"reviewed_head":head.trim()})),
        "author_association":"COLLABORATOR", "user":{"login":"runner"}
    }]);
    scenario.write_gh_state(&state);
}

fn reviewed_red_pr(scenario: &Scenario, branch: &str) -> String {
    scenario.origin_has_branch(branch, "main", &["Feature"]);
    let url = scenario.github_has_pr(branch, "main", "OPEN");
    recorded_review(scenario, branch);
    let head = scenario.origin_git(&["rev-parse", branch]);
    let mut state = scenario.gh_state();
    state["checks"][head.trim()] = json!([{"name":"repair-check","conclusion":"failure"}]);
    scenario.write_gh_state(&state);
    scenario.agent_does(FIX);
    url
}

#[test]
fn merge_base_fix_keeps_selected_reviewed_prs_on_their_ordinary_merge_policy() {
    for (config, goal, merged) in [
        ("", None, false),
        ("", Some("no-merge"), false),
        ("[merge]\nalways = true\n", Some("no-merge"), false),
        ("", Some("merge"), true),
        ("[merge]\nalways = true\n", None, true),
    ] {
        let scenario = Scenario::new();
        scenario.user_config_is(config);
        let url = reviewed_red_pr(&scenario, "feature");
        let mut args = vec!["fix", "merge-base-fix", "no-base-fix", "no-email"];
        args.extend(goal);
        let result = scenario.run(&args);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        let state = scenario.gh_state();
        assert_eq!(
            state["prs"][0]["state"],
            if merged { "MERGED" } else { "OPEN" },
            "{}",
            result.stderr
        );
        assert_eq!(state["prs"][0]["isDraft"], false);
        assert_eq!(scenario.claude_calls().len(), 1, "{}", result.stderr);
        let outcome = if merged { "merged" } else { "ready for review" };
        assert!(
            result.stderr.contains(&format!("PR {url} is {outcome}")),
            "{}",
            result.stderr
        );
        assert!(
            !result.stderr.contains("Self-merge held"),
            "{}",
            result.stderr
        );
    }
}

#[test]
fn merge_base_fix_does_not_grant_an_existing_repair_pr_permission_to_merge() {
    let scenario = Scenario::new();
    let head = failed_base(&scenario, 2);
    let branch = format!("fix-main-{}", &head[..7]);
    let url = reviewed_red_pr(&scenario, &branch);
    let result = scenario.run(&["fix", "merge-base-fix", "no-base-fix", "no-email"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let state = scenario.gh_state();
    assert_eq!(state["prs"][0]["state"], "OPEN", "{}", result.stderr);
    assert_eq!(state["prs"][0]["isDraft"], false);
    assert!(scenario.gh_calls_of("pr", "create").is_empty());
    assert!(scenario.gh_calls_of("pr", "merge").is_empty());
    assert_eq!(scenario.claude_calls().len(), 1);
    assert_maintenance_skipped(
        &scenario,
        &result,
        &format!("a repair branch or pull request from {branch} already exists"),
    );

    let retry = scenario.run(&["fix", &url, "no-merge", "no-email"]);
    assert_eq!(retry.code, Some(0), "{}", retry.stderr);
    assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    let held = scenario.run(&["fix", &url, "merge", "no-email"]);
    assert_eq!(held.code, Some(1), "{}", held.stderr);
    assert!(
        held.stderr.contains("no recorded agent review"),
        "{}",
        held.stderr
    );
    assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    recorded_review(&scenario, &branch);
    let merge = scenario.run(&["fix", &url, "merge", "no-email"]);
    assert_eq!(merge.code, Some(0), "{}", merge.stderr);
    assert_eq!(
        scenario.gh_state()["prs"][0]["state"],
        "MERGED",
        "{}",
        merge.stderr
    );
}

#[test]
fn a_passing_job_and_an_unrelated_failure_leave_the_failed_push_in_the_repair() {
    let scenario = Scenario::new();
    let tip = failed_base(&scenario, 2);
    let mut state = scenario.gh_state();
    state["checks"][&tip][0]["conclusion"] = "success".into();
    state["checks"][&tip].as_array_mut().unwrap().push(json!({
        "id":951, "name":"lint", "conclusion":"failure",
        "url":"https://github.com/acme/widgets/actions/runs/950/job/951"
    }));
    scenario.write_gh_state(&state);
    scenario.agent_does(FIX);

    let result = scenario.run(&["fix", "no-merge", "no-email"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario.gh_state()["prs"][0]["title"],
        "Fix CI on main: lint, push workflow"
    );
    let calls = scenario.claude_calls();
    let prompt = calls[0]["prompt"].as_str().unwrap();
    assert_eq!(
        prompt
            .matches("https://github.com/acme/widgets/actions/runs/900")
            .count(),
        1,
        "{prompt}"
    );
    assert!(
        prompt.contains("https://github.com/acme/widgets/actions/runs/950/job/951"),
        "{prompt}"
    );
}

#[test]
fn persistent_base_failure_opens_a_ready_pr_at_the_origin_tip() {
    let scenario = Scenario::new();
    let head = failed_base(&scenario, 2);
    scenario.agent_does(FIX);
    let result = scenario.run(&["fix", "no-merge", "no-email"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let state = scenario.gh_state();
    let prs = state["prs"].as_array().unwrap();
    assert_eq!(prs.len(), 1, "{}", result.stderr);
    let branch = format!("fix-main-{}", &head[..7]);
    assert_eq!(prs[0]["head"], branch);
    assert_eq!(prs[0]["base"], "main");
    assert_eq!(prs[0]["title"], "Fix CI on main: test");
    assert_eq!(prs[0]["state"], "OPEN");
    assert_eq!(prs[0]["isDraft"], false);
    assert_eq!(
        scenario
            .origin_git(&["rev-parse", &format!("{branch}~1")])
            .trim(),
        head
    );
    let calls = scenario.claude_calls();
    assert_eq!(calls.len(), 1);
    let prompt = calls[0]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("https://github.com/acme/widgets/actions/runs/900/job/901"),
        "{prompt}"
    );
    assert!(prompt.contains("every red check"), "{prompt}");
    let (_, notification) = support::resend::saved_notification(&scenario, "fix");
    assert!(notification.contains("Fix run"), "{notification}");
    let again = scenario.run(&["fix", "no-email"]);
    assert_eq!(again.code, Some(0), "{}", again.stderr);
    assert_eq!(scenario.claude_calls().len(), 1);
    assert_eq!(scenario.gh_state()["prs"].as_array().unwrap().len(), 1);
}

#[test]
fn delivery_repairs_checks_also_red_on_base_and_self_merges_with_issue_cleanup() {
    let scenario = Scenario::new();
    failed_base(&scenario, 2);
    let mut state = scenario.gh_state();
    state["titles"]["7"] = "CI red on main".into();
    state["issues"]["8"] = "OPEN".into();
    state["titles"]["8"] = "CI red on main: test".into();
    state["labels"]["8"] = json!(["base-fix"]);
    state["issues"]["9"] = "OPEN".into();
    state["titles"]["9"] = "CI red on mainline".into();
    scenario.write_gh_state(&state);
    scenario.user_config_is("[merge]\nalways = true\n");
    scenario.agent_does_in_session(1, &format!("{FIX}\ngh fake checks \"$(git rev-parse HEAD)\" '[{{\"name\":\"test\",\"conclusion\":\"failure\",\"url\":\"https://ci.example/test\"}}]'"));
    scenario.agent_does_in_session(2, "echo repaired >> ci-fix.txt\ngit add ci-fix.txt\ngit commit -qm 'Repair inherited-named check'");
    let result = scenario.run(&["fix", "no-email"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let state = scenario.gh_state();
    assert_eq!(state["prs"][0]["state"], "MERGED", "{}", result.stderr);
    assert_eq!(scenario.claude_calls().len(), 2, "{}", result.stderr);
    assert_eq!(state["issues"]["7"], "CLOSED", "{}", result.stderr);
    assert_eq!(state["issues"]["8"], "CLOSED", "{}", result.stderr);
    assert_eq!(state["issues"]["9"], "OPEN");
    assert!(
        scenario.claude_calls()[1]["prompt"]
            .as_str()
            .unwrap()
            .contains("every red check")
    );
}

#[test]
fn existing_repair_prs_in_all_states_allow_other_pr_repairs() {
    for (status, draft, labels) in [
        ("OPEN", false, json!([])),
        ("OPEN", true, json!([])),
        ("OPEN", false, json!(["in-progress"])),
        ("CLOSED", false, json!([])),
        ("MERGED", false, json!([])),
    ] {
        let scenario = Scenario::new();
        let url = conflicting_pr(&scenario);
        let head = failed_base(&scenario, 2);
        let branch = format!("fix-main-{}", &head[..7]);
        scenario.origin_has_branch(&branch, "main", &["Attempted CI fix"]);
        scenario.github_has_pr(&branch, "main", status);
        let mut state = scenario.gh_state();
        state["prs"][1]["isDraft"] = draft.into();
        state["prs"][1]["labels"] = labels;
        scenario.write_gh_state(&state);
        let result = scenario.run(PASS);
        assert_repaired(&scenario, &result, &url);
        assert_maintenance_skipped(
            &scenario,
            &result,
            &format!("a repair branch or pull request from {branch} already exists"),
        );
        assert_ci_reservation_released(&scenario);
        assert!(scenario.gh_calls_of("run", "rerun").is_empty());
        assert_eq!(scenario.gh_state()["prs"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn existing_repair_branch_without_a_pr_still_allows_a_conflicting_pr() {
    let scenario = Scenario::new();
    let url = conflicting_pr(&scenario);
    let head = failed_base(&scenario, 2);
    let branch = format!("fix-main-{}", &head[..7]);
    scenario.origin_has_branch(&branch, "main", &["Attempted CI fix"]);
    let owner = scenario.origin_git(&["rev-parse", &branch]);
    let result = scenario.run(PASS);
    assert_repaired(&scenario, &result, &url);
    assert_maintenance_skipped(
        &scenario,
        &result,
        &format!("a repair branch or pull request from {branch} already exists"),
    );
    assert_ci_reservation_released(&scenario);
    assert_eq!(scenario.origin_git(&["rev-parse", &branch]), owner);
    assert_eq!(scenario.gh_state()["prs"].as_array().unwrap().len(), 1);
    assert!(scenario.gh_calls_of("run", "rerun").is_empty());
}

#[test]
fn author_scoped_pass_leaves_base_ci_alone() {
    let scenario = Scenario::new();
    let url = conflicting_pr(&scenario);
    failed_base(&scenario, 1);
    let mut state = scenario.gh_state();
    state["prs"][0]["author"] = "acme".into();
    scenario.write_gh_state(&state);
    let owner = scenario.origin_git(&["rev-parse", "main"]);
    scenario.origin_git(&["update-ref", CI_RESERVATION, owner.trim()]);
    let mut args = PASS.to_vec();
    args.extend(["--author", "acme", "merge-base-fix"]);
    let result = scenario.run(&args);
    assert_repaired(&scenario, &result, &url);
    assert!(scenario.gh_calls_of("run", "rerun").is_empty());
    assert!(
        scenario
            .gh_calls_of(
                "api",
                "repos/acme/widgets/actions/runs?branch=main&event=push&per_page=1"
            )
            .is_empty()
    );
    assert!(
        !result.stderr.contains("Base branch CI step skipped"),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.origin_git(&["rev-parse", CI_RESERVATION]), owner);
}

#[test]
fn persistent_red_ci_repairs_base_before_a_conflicting_pr() {
    let scenario = Scenario::new();
    conflicting_pr(&scenario);
    let tip = failed_base(&scenario, 2);
    scenario.agent_does(FIX);
    let result = scenario.run(PASS);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.claude_calls().len(), 1, "{}", result.stderr);
    let state = scenario.gh_state();
    assert_eq!(state["prs"].as_array().unwrap().len(), 2, "{state}");
    assert_eq!(state["prs"][1]["head"], format!("fix-main-{}", &tip[..7]));
    assert_eq!(state["prs"][1]["isDraft"], false, "{state}");
    assert_eq!(
        scenario.origin_file("conflict", "shared.txt").as_deref(),
        Some("feature")
    );
    assert_ci_reservation_released(&scenario);
}

#[test]
fn base_ci_read_errors_still_fail_before_pr_selection() {
    let scenario = Scenario::new();
    conflicting_pr(&scenario);
    let reservation_updates = scenario.record_ci_reservation_updates();
    let mut state = scenario.gh_state();
    state["failing"] =
        json!(["api repos/acme/widgets/actions/runs?branch=main&event=push&per_page=1"]);
    state["failing_stderr"] = "Base CI evidence unavailable".into();
    scenario.write_gh_state(&state);
    let result = scenario.run(PASS);
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result.stderr.contains("Base CI evidence unavailable"),
        "{}",
        result.stderr
    );
    assert!(
        !result.stderr.contains("Base branch CI step skipped"),
        "{}",
        result.stderr
    );
    assert!(scenario.gh_calls_of("pr", "list").is_empty());
    assert!(scenario.claude_calls().is_empty());
    assert!(
        !reservation_updates.exists(),
        "Fix updated the CI-red reservation for unreadable Base CI"
    );
}

#[test]
fn non_rerunnable_tip_checks_ignore_an_old_failed_push_attempt() {
    let scenario = Scenario::new();
    failed_base(&scenario, 1);
    let mut state = scenario.gh_state();
    state["runs"][0]["head_sha"] = "old-commit".into();
    let tip = scenario.origin_git(&["rev-parse", "main"]);
    state["checks"][tip.trim()] =
        json!([{"name":"external", "conclusion":"failure", "url":"https://ci.example/failed"}]);
    scenario.write_gh_state(&state);
    scenario.agent_does(FIX);
    let result = scenario.run(&["fix", "no-email"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(scenario.gh_calls_of("run", "rerun").is_empty());
    assert_eq!(
        scenario.gh_state()["prs"][0]["title"],
        "Fix CI on main: external"
    );
}

#[test]
fn flags_override_merge_and_email_config_for_base_repairs() {
    use support::resend::ResendStandIn;
    for (flags, config, merged, emails) in [
        (
            vec!["no-merge", "email", "operator@example.com"],
            "[merge]\nalways=true\n",
            false,
            1,
        ),
        (
            vec!["merge", "email-unless-merged", "operator@example.com"],
            "",
            true,
            0,
        ),
        (
            vec!["no-merge", "no-email"],
            "[merge]\nalways=true\n[email]\nalways=true\nto='operator@example.com'\n",
            false,
            0,
        ),
        (
            vec!["no-merge"],
            "[email]\nunless_merged=true\nto='operator@example.com'\n",
            false,
            1,
        ),
    ] {
        let scenario = Scenario::new();
        failed_base(&scenario, 2);
        scenario.agent_does(FIX);
        scenario.user_config_is(config);
        let resend = ResendStandIn::replying(200, r#"{"id":"sent"}"#);
        let mut args = vec!["fix"];
        args.extend(flags);
        let result = scenario.run_with_env(
            &args,
            &[
                ("THIRDSHIFT_RESEND_URL", resend.url()),
                ("RESEND_API_KEY", "re_test_123"),
            ],
        );
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert_eq!(
            scenario.gh_state()["prs"][0]["state"],
            if merged { "MERGED" } else { "OPEN" }
        );
        let requests = resend.requests();
        assert_eq!(requests.len(), emails, "{}", result.stderr);
        if let Some(request) = requests.first() {
            assert!(
                request.body["text"]
                    .as_str()
                    .unwrap()
                    .contains("https://github.com/acme/widgets/pull/1")
            );
        }
    }
}

#[test]
fn named_base_with_no_rerunnable_jobs_repairs_its_origin_tip() {
    let scenario = Scenario::new();
    scenario.origin_has_branch("release", "main", &["Release tip"]);
    failed_base(&scenario, 1);
    let tip = scenario.origin_git(&["rev-parse", "release"]);
    let mut state = scenario.gh_state();
    state["checks"] = json!({});
    state["runs"][0]["head_branch"] = "release".into();
    state["runs"][0]["head_sha"] = tip.trim().into();
    state["runs"][0]["jobs"] = json!([]);
    scenario.write_gh_state(&state);
    scenario.agent_waits_for_release(FIX);
    let held = scenario.run_until(&["fix", "base", "release", "no-email"], &[], "started");
    let status = scenario.run(&["status", "--local", "--json"]);
    let status: serde_json::Value = serde_json::from_str(&status.stdout).unwrap();
    let working = status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["kind"] == "Fix run")
        .unwrap();
    assert_eq!(working["base_branch"], "release");
    assert!(working["pull_request"].is_null());
    std::fs::write(scenario.path("release"), "go").unwrap();
    let result = held.finish();
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let state = scenario.gh_state();
    assert_eq!(state["prs"][0]["base"], "release");
    assert_eq!(state["prs"][0]["title"], "Fix CI on release: push workflow");
    assert_eq!(
        state["prs"][0]["head"],
        format!("fix-release-{}", &tip[..7])
    );
    assert!(scenario.gh_calls_of("run", "rerun").is_empty());
    let status = scenario.run(&["status", "--local", "--json"]);
    let status: serde_json::Value = serde_json::from_str(&status.stdout).unwrap();
    let repaired = status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["kind"] == "Fix run")
        .unwrap();
    assert_eq!(repaired["base_branch"], "release");
    assert_eq!(repaired["pull_request"], state["prs"][0]["url"]);
}

/// A commit status or external check can be posted by a principal who cannot
/// close issues. Merging a pull request into the default branch closes issues
/// named by `fixes #15` or `resolves acme/widgets#8` in the description
/// (any case, optional colon). The repair description must not carry that
/// reference through from the check name or URL.
#[test]
fn external_check_text_cannot_close_issues_from_the_repair_pr_body() {
    let scenario = Scenario::new();
    failed_base(&scenario, 1);
    let mut state = scenario.gh_state();
    state["runs"][0]["head_sha"] = "old-commit".into();
    let tip = scenario.origin_git(&["rev-parse", "main"]);
    state["checks"][tip.trim()] = json!([
        {
            "name": "Fixes: #15\nresolves acme/widgets#8",
            "conclusion": "failure",
            "url": "https://ci.example/failed"
        },
        {
            "name": "gate",
            "conclusion": "failure",
            "url": "https://ci.example/run closes #4"
        }
    ]);
    scenario.write_gh_state(&state);
    scenario.agent_does(FIX);
    let result = scenario.run(&["fix", "no-merge", "no-email"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let body = scenario.gh_state()["prs"][0]["body"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !description_closes_an_issue(&body),
        "repair PR body still has a GitHub closing reference:\n{body}"
    );
    assert!(body.contains("Fixes: \\#15"), "{body}");
    assert!(body.contains("resolves acme/widgets\\#8"), "{body}");
    assert!(body.contains("closes \\#4"), "{body}");
    assert!(body.contains("https://ci.example/failed"), "{body}");
    assert!(!body.contains("Fixes: #15"), "{body}");
    assert!(!body.contains("resolves acme/widgets#8"), "{body}");
    assert!(!body.contains("closes #4"), "{body}");
}

/// The same check text lands in the pull request title. `gh pr merge --merge`
/// sends no subject or body, and every documented merge-commit message format
/// includes the title. A keyword in that commit closes issues when the commit
/// reaches the default branch, so the title has to break the reference too.
#[test]
fn external_check_text_cannot_close_issues_from_the_repair_pr_title() {
    let scenario = Scenario::new();
    failed_base(&scenario, 1);
    let mut state = scenario.gh_state();
    state["runs"][0]["head_sha"] = "old-commit".into();
    let tip = scenario.origin_git(&["rev-parse", "main"]);
    state["checks"][tip.trim()] = json!([
        {
            "name": "Fixes: #15\nresolves acme/widgets#8",
            "conclusion": "failure",
            "url": "https://ci.example/failed"
        },
        {
            "name": "gate",
            "conclusion": "failure",
            "url": "https://ci.example/run closes #4"
        }
    ]);
    scenario.write_gh_state(&state);
    scenario.agent_does(FIX);
    let result = scenario.run(&["fix", "no-merge", "no-email"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let title = scenario.gh_state()["prs"][0]["title"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !description_closes_an_issue(&title),
        "repair PR title still has a GitHub closing reference:\n{title}"
    );
    assert!(title.contains("Fixes: \\#15"), "{title}");
    assert!(title.contains("resolves acme/widgets\\#8"), "{title}");
    assert!(!title.contains('\n'), "{title}");
}

/// GitHub's closing-keyword syntax in a pull request description: a keyword
/// (`close`, `fix`, `resolve`, and their inflections), optional colon, then
/// `#n` or `owner/repo#n`. Case-insensitive. Whitespace, including a newline
/// broken out of a list item, separates the keyword from the reference.
fn description_closes_an_issue(text: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "resolves", "resolved", "resolve", "closes", "closed", "close", "fixes", "fixed", "fix",
    ];
    let mut i = 0;
    while i < text.len() {
        if closing_hash(text, i, KEYWORDS).is_some() {
            return true;
        }
        i += text[i..].chars().next().unwrap().len_utf8();
    }
    false
}

fn closing_hash(text: &str, i: usize, keywords: &[&str]) -> Option<usize> {
    if i > 0
        && text[..i]
            .chars()
            .next_back()
            .unwrap()
            .is_ascii_alphanumeric()
    {
        return None;
    }
    let tail = &text[i..];
    let keyword = keywords.iter().find(|keyword| {
        let Some(slice) = tail.get(..keyword.len()) else {
            return false;
        };
        slice.eq_ignore_ascii_case(keyword)
            && tail[keyword.len()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric())
    })?;
    let mut rest = &tail[keyword.len()..];
    let spaced = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{00a0}');
    let saw_space = spaced.len() != rest.len();
    rest = spaced;
    let mut saw_colon = false;
    if let Some(after) = rest.strip_prefix(':') {
        saw_colon = true;
        rest = after.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{00a0}');
    }
    if !saw_colon && !saw_space {
        return None;
    }
    let hash =
        if rest.starts_with('#') && rest[1..].chars().next().is_some_and(|c| c.is_ascii_digit()) {
            0
        } else {
            let owner = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-'))?;
            if owner == 0 || !rest[owner..].starts_with('/') {
                return None;
            }
            let repo_src = &rest[owner + 1..];
            let repo = repo_src
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-'))
                .unwrap_or(repo_src.len());
            if repo == 0 || !repo_src[repo..].starts_with('#') {
                return None;
            }
            if !repo_src[repo + 1..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
            {
                return None;
            }
            owner + 1 + repo
        };
    Some(text.len() - tail.len() + (tail.len() - rest.len()) + hash)
}
