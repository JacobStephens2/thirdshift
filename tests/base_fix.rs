//! The Base fix: with `base-fix`, a Run whose only red checks are Inherited
//! failures writes an issue for them, starts a Merge run into its Base branch
//! on that issue, waits for it, then merges the Base branch in and watches CI
//! again. One Base fix per Run; if it fails, or the checks are still
//! Inherited failures once it has merged, the Run fails naming its issue.
//! A Run that finds an open Base fix issue for the same Base branch and
//! checks waits on that one instead, as its one Base fix.

mod support;

use support::Scenario;
use support::resend::{ResendStandIn, assert_saved_notification};

/// The agent adds feature.txt and opens the PR for #7, with `test` red on its
/// head and on `main`'s tip.
const RUN_OPENS_PR_WITH_INHERITED_FAILURE: &str = r#"
echo "feature" > feature.txt
git add feature.txt
git commit -q -m "Add feature"
gh pr create --base main --head issue-7 --title "Add feature" --body "Closes #7"
gh fake checks "$(git rev-parse HEAD)" '[{"name": "test", "conclusion": "failure", "url": "https://ci.example/test"}]'
gh fake checks "$(git rev-parse origin/main)" '[{"name": "test", "conclusion": "failure", "url": "https://ci.example/main/test"}]'
"#;

/// The agent, on the Base fix issue #8, commits a fix and opens its PR into
/// `main`.
const BASE_FIX_OPENS_PR: &str = r#"
echo "fixed" > ci-fix.txt
git add ci-fix.txt
git commit -q -m "Fix CI on main"
gh pr create --base main --head issue-8 --title "Fix CI on main" --body "Closes #8"
"#;

const GREEN_ON_HEAD: &str = "gh fake checks \"$(git rev-parse HEAD)\" '[{\"name\": \"test\", \"conclusion\": \"success\"}]'\n";

const RED_ON_HEAD: &str = "gh fake checks \"$(git rev-parse HEAD)\" '[{\"name\": \"test\", \"conclusion\": \"failure\"}]'\n";

/// Resend's reply to an email it accepted.
const ACCEPTED: &str = r#"{"id":"49a3999c-0ce1-4ea6-ab68-afcd6dc2e794"}"#;

const BASE_FIX_URL: &str = "https://github.com/acme/widgets/issues/8";

#[test]
fn status_shows_a_base_fix_under_the_run_that_started_it() {
    let scenario = Scenario::new();
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, &format!(
        "touch '{}'\nwhile ! test -f '{}'; do sleep 0.02; done\n{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}",
        scenario.path("started").display(), scenario.path("release").display()
    ));
    let held = scenario.run_until(&[&scenario.issue_url(7), "base-fix"], &[], "started");
    let json = scenario.run(&["status", "--json"]);
    let text = scenario.run(&["status"]);
    std::fs::write(scenario.path("release"), "").unwrap();
    let ended = held.finish();
    assert_eq!(ended.code, Some(0), "{}", ended.stderr);
    let status: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(
        status["commands"].as_array().unwrap().len(),
        1,
        "{status:#}"
    );
    let run = &status["commands"][0];
    assert_eq!(run["issue"]["number"], 7);
    let fix = &run["children"][0];
    assert_eq!(fix["issue"]["number"], 8);
    assert_eq!(fix["kind"], "Base fix");
    assert_eq!(fix["state"], "live");
    assert_eq!(fix["stage"]["name"], "implement");
    assert!(
        text.stdout.contains("  Base fix acme/widgets#8"),
        "{}",
        text.stdout
    );
}

/// The prompt of each session, in order.
fn prompts(scenario: &Scenario) -> Vec<String> {
    scenario
        .claude_calls()
        .iter()
        .map(|call| call["prompt"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn with_base_fix_an_inherited_failure_gets_an_issue_a_merged_fix_and_the_run_finishes_green() {
    let scenario = Scenario::new();
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, &format!(
        "printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"claude_code_version\":\"10.0.0\"}}'\n{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}"
    ));
    let red_base = scenario.origin_git(&["rev-parse", "main"]);

    let result = scenario.run(&[&scenario.issue_url(7), "base-fix"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "https://github.com/acme/widgets/pull/1\n");
    let gh = scenario.gh_state();
    for pr in gh["prs"].as_array().unwrap() {
        assert!(
            pr["body"]
                .as_str()
                .unwrap()
                .contains("Built with claude 10.0.0 · "),
            "{pr}"
        );
    }
    let (_, notification) = support::resend::saved_notification(&scenario, "issue");
    assert!(
        notification.contains("Built with claude 10.0.0 · "),
        "{notification}"
    );
    assert_eq!(gh["titles"]["8"], "CI red on main: test");
    assert_eq!(
        gh["bodies"]["8"],
        format!(
            "CI is red on `main` at {}: these checks fail there, so every pull request into `main` inherits them.\n\
             \n\
             - test: https://ci.example/main/test\n\
             \n\
             Found by the thirdshift Ticket run on #7, whose pull request is https://github.com/acme/widgets/pull/1.\n\
             \n\
             Fix the checks on `main`. Do not skip, disable, or weaken tests or checks to make them pass.\n",
            &red_base[..7]
        )
    );
    assert_eq!(
        gh["labels"]["8"],
        serde_json::json!(["base-fix", "ready-for-agent"])
    );
    for line in [
        format!("thirdshift: starting Base fix #8 into main: {BASE_FIX_URL}\n"),
        "thirdshift: waiting on Base fix #8\n".to_string(),
        "thirdshift: Base fix #8 merged; merging main in again\n".to_string(),
    ] {
        assert!(result.stderr.contains(&line), "stderr: {}", result.stderr);
    }
    // The Base fix was a Merge run into main, whose Self-merge closed its issue.
    assert_eq!(gh["prs"][1]["base"], "main");
    assert_eq!(gh["prs"][1]["state"], "MERGED");
    assert_eq!(gh["issues"]["8"], "CLOSED");
    // The Run merged the fixed main in, and left its PR ready for review.
    assert_eq!(
        scenario.origin_file("issue-7", "ci-fix.txt").as_deref(),
        Some("fixed\n")
    );
    assert_eq!(gh["prs"][0]["state"], "OPEN");
    assert_eq!(gh["prs"][0]["isDraft"], false);
    let prompts = prompts(&scenario);
    assert_eq!(prompts.len(), 2, "one implement session each: {prompts:?}");
    assert!(prompts[1].contains(BASE_FIX_URL), "prompt: {}", prompts[1]);
    scenario.assert_cleaned_up("issue-7");
    scenario.assert_cleaned_up("issue-8");
    let shown = scenario.run(&["show", "widgets#7", "--json"]);
    assert_eq!(shown.code, Some(0), "{}", shown.stderr);
    let shown: serde_json::Value = serde_json::from_str(&shown.stdout).unwrap();
    let run = &shown["command"];
    assert_eq!(run["run_metrics"]["outcome"], "ready for review");
    assert_eq!(run["run_metrics"]["repairs"], 0);
    assert_eq!(run["run_metrics"]["ci_rounds"], 2);
    let fix = &run["children"][0];
    assert_eq!(fix["kind"], "Base fix");
    assert_eq!(fix["run_metrics"]["outcome"], "merged");
    assert_eq!(fix["run_metrics"]["repairs"], 0);
    assert_eq!(fix["run_metrics"]["ci_rounds"], 1);
    assert!(fix["run_metrics"]["total_minutes"].is_number());
}

#[test]
fn a_run_whose_thirdshift_was_removed_after_it_started_still_starts_its_base_fix() {
    let scenario = Scenario::new();
    scenario.agent_does(&format!(
        "{RUN_OPENS_PR_WITH_INHERITED_FAILURE}{}",
        scenario.waits_to_be_replaced()
    ));
    scenario.agent_does_for(8, &format!("{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}"));

    let result = scenario
        .run_copy_replaced_midway(&[&scenario.issue_url(7), "base-fix"], |installed| {
            std::fs::remove_file(installed).unwrap()
        });

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let gh = scenario.gh_state();
    assert_eq!(gh["prs"][1]["base"], "main");
    assert_eq!(gh["prs"][1]["state"], "MERGED");
    assert_eq!(
        scenario.origin_file("issue-7", "ci-fix.txt").as_deref(),
        Some("fixed\n")
    );
}

#[test]
fn the_base_fix_repairs_the_check_as_its_own_and_only_the_run_sends_a_notification() {
    let scenario = Scenario::new();
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    // On the Base fix's head, test is as red as on main, which it branched
    // off: no Inherited failure to the Base fix, whose Repair turns it green.
    scenario.agent_does_for_in_session(8, 1, &format!("{BASE_FIX_OPENS_PR}{RED_ON_HEAD}"));
    scenario.agent_does_for_in_session(
        8,
        2,
        &format!(
            "echo more > more.txt\ngit add more.txt\ngit commit -q -m 'Fix more'\n{GREEN_ON_HEAD}"
        ),
    );
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = scenario.run_with_env(
        &[
            &scenario.issue_url(7),
            "--base-fix",
            "--email",
            "me@example.com",
        ],
        &[
            ("THIRDSHIFT_RESEND_URL", resend.url()),
            ("RESEND_API_KEY", "re_test_123"),
        ],
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let prompts = prompts(&scenario);
    assert_eq!(prompts.len(), 3, "prompts: {prompts:?}");
    assert!(
        prompts[2].starts_with("CI failed on pull request https://github.com/acme/widgets/pull/2")
            && prompts[2].contains("- test")
            && !prompts[2].contains("Also failing on"),
        "prompt: {}",
        prompts[2]
    );
    assert!(
        !result.stderr.contains("#8: Inherited failures"),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.gh_state()["prs"][1]["state"], "MERGED");
    assert_eq!(scenario.gh_calls_of("issue", "create").len(), 1);
    // One Run notification: the Run's, which reports the Base fix.
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        requests[0].body["subject"],
        "[thirdshift] acme/widgets#7 Issue 7: ready for review"
    );
    let text = requests[0].body["text"].as_str().unwrap();
    assert!(
        text.contains(&format!("Base fix:     {BASE_FIX_URL} merged\n")),
        "text: {text}"
    );
    assert_saved_notification(&scenario, "issue", &requests[0]);
}

#[test]
fn with_base_fix_in_the_user_config_the_base_fix_still_starts_none_of_its_own() {
    let scenario = Scenario::new();
    scenario.user_config_is("[base]\nfix = true\n");
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    // On the Base fix's head, test is as red as on main, which it branched
    // off: its own to fix, in a Repair.
    scenario.agent_does_for_in_session(8, 1, &format!("{BASE_FIX_OPENS_PR}{RED_ON_HEAD}"));
    scenario.agent_does_for_in_session(
        8,
        2,
        &format!(
            "echo more > more.txt\ngit add more.txt\ngit commit -q -m 'Fix more'\n{GREEN_ON_HEAD}"
        ),
    );

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let prompts = prompts(&scenario);
    assert_eq!(prompts.len(), 3, "prompts: {prompts:?}");
    assert!(
        prompts[2].starts_with("CI failed on pull request https://github.com/acme/widgets/pull/2"),
        "prompt: {}",
        prompts[2]
    );
    assert_eq!(scenario.gh_state()["prs"][1]["state"], "MERGED");
    assert_eq!(scenario.gh_calls_of("issue", "create").len(), 1);
}

#[test]
fn a_merge_run_self_merges_once_its_base_fix_has_merged() {
    let scenario = Scenario::new();
    scenario.checks_pass_after_merging_base(&["issue-7"], "main");
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, &format!("{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}"));

    let result = scenario.run(&["merge", "base-fix", &scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let gh = scenario.gh_state();
    assert_eq!(gh["prs"][0]["state"], "MERGED");
    assert_eq!(gh["prs"][1]["state"], "MERGED");
    assert_eq!(gh["issues"]["7"], "CLOSED");
    for file in ["feature.txt", "ci-fix.txt"] {
        assert!(scenario.origin_file("main", file).is_some(), "{file}");
    }
}

#[test]
fn a_base_fix_obeys_the_self_merge_check() {
    for (check_exit, fix_state) in [(1, "OPEN"), (0, "MERGED")] {
        let scenario = Scenario::new();
        scenario.origin_has_commit(
            "main",
            "check",
            &format!("#!/bin/sh\necho base fix hold\nexit {check_exit}\n"),
            "Add check",
        );
        scenario.user_config_is("[merge]\nself_merge_check = { \"acme/widgets\" = \"check\" }\n");
        scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
        scenario.agent_does_for(8, &format!("{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}"));

        let result = scenario.run(&[&scenario.issue_url(7), "base-fix"]);

        let fix = &scenario.gh_state()["prs"][1];
        assert_eq!(fix["head"], "issue-8");
        assert_eq!(fix["state"], fix_state, "{}", result.stderr);
        assert_eq!(fix["isDraft"], false, "{}", result.stderr);
        assert!(
            result
                .stderr
                .contains(&format!("Self-merge check \"check\" exited {check_exit}")),
            "{}",
            result.stderr
        );
        if check_exit == 1 {
            let status = scenario.run(&["status", "--group", "ready-for-review"]);
            assert_eq!(status.code, Some(0), "{}", status.stderr);
            let fix_url = fix["url"].as_str().unwrap();
            assert!(
                status.stdout.lines().any(|line| {
                    line.contains("Base fix acme/widgets#8") && line.contains(fix_url)
                }),
                "{}",
                status.stdout
            );
            assert!(
                status
                    .stdout
                    .lines()
                    .any(|line| { line.trim() == "Self-merge check held: base fix hold" }),
                "{}",
                status.stdout
            );
            assert!(result.stderr.contains("base fix hold"), "{}", result.stderr);
            assert!(scenario.gh_calls_of("pr", "merge").is_empty());
        } else {
            assert_eq!(result.code, Some(0), "{}", result.stderr);
            assert!(scenario.origin_file("main", "ci-fix.txt").is_some());
        }
    }
}

#[test]
fn a_held_base_fix_has_its_own_ready_for_review_row() {
    let scenario = Scenario::new();
    scenario.origin_has_commit(
        "main",
        "check",
        "#!/bin/sh\necho base fix hold\nexit 1\n",
        "Add check",
    );
    scenario.user_config_is("[merge]\nself_merge_check = { \"acme/widgets\" = \"check\" }\n");
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, &format!("{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}"));
    let held = scenario.run(&[&scenario.issue_url(7), "base-fix"]);
    assert!(held.stderr.contains("base fix hold"), "{}", held.stderr);
    let state = scenario.gh_state();
    let fix = &state["prs"][1];
    assert_eq!(fix["state"], "OPEN");
    assert_eq!(fix["isDraft"], false);
    let output = scenario.run(&["status", "--local", "--json", "--group", "ready-for-review"]);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    let status: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    assert!(
        status["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["pull_request"] == fix["url"]
                && row["cause"]
                    .as_str()
                    .is_some_and(|cause| cause.contains("base fix hold"))),
        "{status:#}"
    );
}

#[test]
fn the_base_fix_merges_into_the_runs_base_branch_whatever_the_launch_directory_has_checked_out() {
    let scenario = Scenario::new();
    // A Continuation whose open PR targets develop, started from main.
    scenario.origin_has_branch("develop", "main", &[]);
    scenario.origin_has_branch("issue-7", "develop", &["Add feature"]);
    scenario.github_has_pr("issue-7", "develop", "OPEN");
    scenario.agent_does(
        r#"
gh fake checks "$(git rev-parse HEAD)" '[{"name": "test", "conclusion": "failure"}]'
gh fake checks "$(git rev-parse origin/develop)" '[{"name": "test", "conclusion": "failure"}]'
"#,
    );
    scenario.agent_does_for(
        8,
        &format!(
            "{}{GREEN_ON_HEAD}",
            BASE_FIX_OPENS_PR.replace("--base main", "--base develop")
        ),
    );

    let result = scenario.run(&[&scenario.issue_url(7), "base-fix"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let gh = scenario.gh_state();
    assert_eq!(gh["titles"]["8"], "CI red on develop: test");
    assert_eq!(gh["prs"][1]["base"], "develop");
    assert_eq!(gh["prs"][1]["state"], "MERGED");
    assert!(scenario.origin_file("develop", "ci-fix.txt").is_some());
    assert!(scenario.origin_file("main", "ci-fix.txt").is_none());
    assert!(scenario.origin_file("issue-7", "ci-fix.txt").is_some());
}

#[test]
fn a_failing_base_fix_fails_the_run_naming_its_issue() {
    let scenario = Scenario::new();
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, "exit 3\n");
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = scenario.run_with_env(
        &[
            &scenario.issue_url(7),
            "base-fix",
            "email",
            "me@example.com",
        ],
        &[
            ("THIRDSHIFT_RESEND_URL", resend.url()),
            ("RESEND_API_KEY", "re_test_123"),
        ],
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "https://github.com/acme/widgets/pull/1\n");
    let cause = format!("Base fix {BASE_FIX_URL} failed: ");
    assert!(
        result
            .stderr
            .lines()
            .any(|line| line.starts_with(&format!("thirdshift: {cause}"))),
        "stderr: {}",
        result.stderr
    );
    let gh = scenario.gh_state();
    assert_eq!(gh["issues"]["8"], "OPEN");
    assert_eq!(gh["prs"][0]["isDraft"], true);
    assert!(
        scenario.origin_log("issue-7").unwrap()[0]
            .starts_with(&format!("thirdshift: failed ticket run ({cause}")),
        "log: {:?}",
        scenario.origin_log("issue-7")
    );
    scenario.assert_cleaned_up("issue-7");
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let text = requests[0].body["text"].as_str().unwrap();
    assert!(
        text.contains(&cause)
            && text.contains(&format!("Base fix:     {BASE_FIX_URL} not merged\n")),
        "text: {text}"
    );
    assert_no_advice(&result.stderr, &ADVICE);
    assert_no_advice(text, &ADVICE);
}

#[test]
fn a_base_fix_that_failed_and_left_its_issue_open_is_started_again_by_the_next_run_to_find_it() {
    // Two Runs, as the second finding the first's Base fix is the behavior.
    let scenario = Scenario::new();
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for_in_session(8, 1, "exit 3\n");
    let first = scenario.run(&[&scenario.issue_url(7), "base-fix"]);
    assert_eq!(first.code, Some(1), "stderr: {}", first.stderr);
    assert_eq!(scenario.gh_state()["issues"]["8"], "OPEN");

    // The Continuation's head, the Failed run commit, is as red as main.
    scenario.agent_does_for_in_session(7, 2, RED_ON_HEAD);
    scenario.agent_does_for_in_session(8, 2, &format!("{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}"));
    let second = scenario.run(&[&scenario.issue_url(7), "base-fix"]);

    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    assert!(
        second.stderr.contains(&format!(
            "thirdshift: Base fix #8 is open but no longer running; starting it again into main: {BASE_FIX_URL}\n"
        )),
        "stderr: {}",
        second.stderr
    );
    assert_eq!(scenario.gh_calls_of("issue", "create").len(), 1);
    let gh = scenario.gh_state();
    assert_eq!(gh["issues"]["8"], "CLOSED");
    assert_eq!(gh["issues"].as_object().unwrap().len(), 2, "#7 and #8");
    assert_eq!(gh["prs"][0]["isDraft"], false);
    assert!(scenario.origin_file("issue-7", "ci-fix.txt").is_some());
}

#[test]
fn a_base_fix_changes_no_label_on_its_issue_while_the_run_claims_its_own() {
    let scenario = Scenario::new();
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, &format!("{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}"));

    let result = scenario.run(&[&scenario.issue_url(7), "base-fix"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(scenario.issue_labels(8), ["base-fix", "ready-for-agent"]);
    // The run ended ready for review, so its Claim came off.
    assert!(scenario.issue_labels(7).is_empty());
    assert!(!result.stderr.contains("labelling #8"), "{}", result.stderr);
}

/// The cause of a Run that failed on `test`, an Inherited failure from
/// `main` at `base_commit`, with no Base fix taken.
fn inherited_failure(base_commit: &str) -> String {
    format!(
        "CI red on test, which also fails on main at {}; fix main first",
        &base_commit[..7]
    )
}

/// Assert that `text`, a Run's stderr or its Run notification's body, has
/// none of `labels`, each as it starts a line of advice.
fn assert_no_advice(text: &str, labels: &[&str]) {
    for label in labels {
        assert!(!text.contains(label), "{label} in: {text}");
    }
}

/// Every label a line of advice starts with.
const ADVICE: [&str; 3] = ["Base check:", "Retry with:", "Or set:"];

/// What links `test` where it fails on `main`, after `Base check:`.
const BASE_CHECK: &str = "test: https://ci.example/main/test";

/// What follows `Or set:`, after the retry command.
const OR_SET: &str = "base.fix = true in ~/.thirdshift/config.toml, \
                      to allow a Base fix for every Ticket run on this machine";

#[test]
fn a_run_not_asked_about_a_base_fix_links_the_base_branchs_failing_checks_and_offers_one() {
    let scenario = Scenario::new();
    scenario.agent_does_in_session(1, "true\n"); // Requested Model check.
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    let cause = inherited_failure(&scenario.origin_git(&["rev-parse", "main"]));
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let url = scenario.issue_url(7);

    let result = scenario.run_with_env(
        &[
            "merge",
            &url,
            "--email",
            "me@example.com",
            "model",
            "Model Label With Spaces",
        ],
        &[
            ("THIRDSHIFT_RESEND_URL", resend.url()),
            ("RESEND_API_KEY", "re_test_123"),
        ],
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    let retry = result
        .stderr
        .lines()
        .find_map(|line| line.strip_prefix("thirdshift: Retry with: "))
        .expect("Base fix guidance");
    assert!(
        result.stderr.contains(&format!(
            "thirdshift: {cause}\n\
             thirdshift: Base check: {BASE_CHECK}\n\
             thirdshift: Retry with: {retry}\n\
             thirdshift: Or set: {OR_SET}\n\
             thirdshift: session trace: "
        )),
        "stderr: {}",
        result.stderr
    );
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let text = requests[0].body["text"].as_str().unwrap();
    assert!(
        text.contains(&format!(
            "Cause:        {cause}\n\
             Base check:   {BASE_CHECK}\n\
             Retry with:   {retry}\n\
             Or set:       {OR_SET}\n\
             Session trace:  "
        )),
        "text: {text}"
    );
    let words = support::guidance::words(retry);
    assert_eq!(words.iter().filter(|word| word.as_str() == url).count(), 1);
    assert_eq!(words.len(), 7);
    for flag in ["merge", "base-fix"] {
        assert_eq!(
            words
                .iter()
                .filter(|word| word.trim_start_matches('-') == flag)
                .count(),
            1
        );
    }
    for pair in [
        ["email", "me@example.com"],
        ["model", "Model Label With Spaces"],
    ] {
        assert!(
            words
                .windows(2)
                .any(|actual| actual[0].trim_start_matches('-') == pair[0] && actual[1] == pair[1]),
            "{words:?}"
        );
    }
    // The cause alone is the Failed-run commit's message.
    assert_eq!(
        scenario.origin_log("issue-7").unwrap()[0],
        format!("thirdshift: failed ticket run ({cause})")
    );
    assert!(scenario.gh_calls_of("issue", "create").is_empty());
}

#[test]
fn a_label_the_repository_lacks_is_added_and_one_it_has_is_left_alone() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug", "Ready-For-Agent", "in-progress"]);
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, &format!("{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}"));

    let result = scenario.run(&[&scenario.issue_url(7), "base-fix"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let created = scenario.gh_calls_of("label", "create");
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(created[0][2], "base-fix");
    assert_eq!(
        scenario.repo_labels(),
        ["bug", "Ready-For-Agent", "in-progress", "base-fix"]
    );
}

#[test]
fn help_names_base_fix_and_not_the_base_fixs_hidden_argument() {
    let scenario = Scenario::new();

    let result = scenario.run(&["help"]);

    assert_eq!(result.code, Some(0));
    assert!(result.stdout.contains("base-fix"), "{}", result.stdout);
    assert!(
        !result.stdout.contains("base-fix-into"),
        "{}",
        result.stdout
    );
}

#[test]
fn a_base_fix_runs_its_sessions_on_the_runs_model_and_effort() {
    let scenario = Scenario::new();
    // The first call to claude is the test call that checks the Model.
    scenario.agent_does_in_session(1, "true");
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, &format!("{BASE_FIX_OPENS_PR}{GREEN_ON_HEAD}"));

    let result = scenario.run(&[
        &scenario.issue_url(7),
        "base-fix",
        "model",
        "opus",
        "effort",
        "low",
    ]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let calls = scenario.claude_calls();
    assert_eq!(calls.len(), 3, "the test call, then #7's and #8's sessions");
    for call in &calls[1..] {
        let args: Vec<&str> = call["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(
            args.windows(4)
                .any(|window| window == ["--model", "opus", "--effort", "low"]),
            "{args:?}"
        );
    }
    assert!(prompts(&scenario)[2].contains(BASE_FIX_URL));
}

#[test]
fn issue_588_base_fix_local_retention_reaches_parent_notification() {
    let scenario = Scenario::new();
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, "echo partial > partial-base-fix.txt\nexit 3\n");
    scenario.repo_has_hook(
        &scenario.origin_dir(), "pre-receive",
        "#!/bin/sh\nwhile read old new ref; do\ncase \"$ref\" in refs/heads/issue-8) echo 'reject Base fix salvage' >&2; exit 1;; esac\ndone\nexit 0\n",
    );
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let result = scenario.run_with_env(
        &[
            &scenario.issue_url(7),
            "base-fix",
            "email",
            "me@example.com",
        ],
        &[
            ("THIRDSHIFT_RESEND_URL", resend.url()),
            ("RESEND_API_KEY", "re_test_123"),
        ],
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Base fix https://github.com/acme/widgets/issues/8 failed:"),
        "{}",
        result.stderr
    );
    let retained = scenario.path("work/widgets-issue-8");
    assert!(
        retained.join("partial-base-fix.txt").exists(),
        "{}",
        result.stderr
    );
    assert_eq!(
        scenario.origin_file("issue-8", "partial-base-fix.txt"),
        None
    );
    assert!(
        result.stderr.contains("only locally on issue-8"),
        "{}",
        result.stderr
    );
    let requests = resend.requests();
    assert_eq!(requests.len(), 1);
    let notification = requests[0].body["text"].as_str().unwrap();
    assert!(notification.contains("only locally"), "{notification}");
    assert!(
        notification.contains(retained.to_str().unwrap()),
        "{notification}"
    );
    assert!(
        notification.contains("Before retrying: inspect and publish the retained work"),
        "{notification}"
    );
}

#[test]
fn run_notification_reports_a_base_fixes_locally_retained_work() {
    let scenario = Scenario::new();
    scenario.agent_does(r#"
echo feature > feature.txt
git add feature.txt
git commit -q -m 'Add feature'
gh pr create --base main --head issue-7 --title 'Add feature' --body 'Closes #7'
gh fake checks "$(git rev-parse HEAD)" '[{"name":"test","conclusion":"failure","url":"https://ci.example/test"}]'
gh fake checks "$(git rev-parse origin/main)" '[{"name":"test","conclusion":"failure","url":"https://ci.example/main/test"}]'
"#);
    scenario.agent_does_for(8, "echo 'half done' > wip.txt\nexit 1\n");
    scenario.repo_has_hook(
        &scenario.origin_dir(),
        "pre-receive",
        "#!/bin/sh\nwhile read old new name; do\n  case \"$name\" in refs/heads/issue-8) echo 'Base fix push rejected'; exit 1;; esac\ndone\n",
    );
    let resend = ResendStandIn::replying(200, r#"{"id":"1"}"#);
    let result = scenario.run_with_env(
        &[
            "email",
            "me@example.com",
            &scenario.issue_url(7),
            "base-fix",
        ],
        &[
            ("THIRDSHIFT_RESEND_URL", resend.url()),
            ("RESEND_API_KEY", "re_test_123"),
        ],
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    let retained = scenario.path("work/widgets-issue-8");
    assert_eq!(
        std::fs::read_to_string(retained.join("wip.txt")).unwrap(),
        "half done\n"
    );
    assert_eq!(scenario.origin_file("issue-8", "wip.txt"), None);
    let requests = resend.requests();
    assert_eq!(requests.len(), 1);
    let text = requests[0].body["text"].as_str().unwrap();
    assert!(
        text.contains(retained.to_str().unwrap()),
        "Run notification omits the locally retained Base fix worktree:\n{text}"
    );
}

#[test]
fn a_base_fix_that_stops_at_its_plan_usage_limit_pauses_the_run() {
    let scenario = Scenario::new();
    scenario.agent_does(RUN_OPENS_PR_WITH_INHERITED_FAILURE);
    scenario.agent_does_for(8, &format!("echo '{}'\nexit 1\n", serde_json::json!({"type": "rate_limit_event",
        "rate_limit_info": {"status": "rejected", "rateLimitType": "five_hour", "resetsAt": 4_000_000_000i64, "utilization": 1.0}})));
    let result = scenario.run(&[&scenario.issue_url(7), "base-fix"]);
    assert_eq!(result.code, Some(75), "{}", result.stderr);
    assert!(
        !scenario
            .issue_labels(7)
            .contains(&"agent-failed".to_string())
    );
}
