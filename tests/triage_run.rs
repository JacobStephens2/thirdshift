//! Reports become recommendations or filed issues through the real CLI.
mod support;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use support::Scenario;
use support::concurrency::{release, waits_on};
use support::resend::{ResendStandIn, saved_notification};

const REPORT: &str = "Deploy canary fails when the cache is empty.\nPlease investigate.\n";
const RECOMMENDATION: &str = r#"{"category":"bug","state":"ready-for-agent","issues":[{"title":"Handle an empty cache","body":"Reproduce with an empty cache."}],"investigation":"The cache read assumes an entry exists."}"#;

fn recommendation_script(recommendation: &str) -> String {
    format!(
        "printf '%s\\n' 'Triage recommendation: {}' > \"$FAKE_CLAUDE_FINAL_MESSAGE\"",
        recommendation.replace('\'', "'\\''")
    )
}

fn assert_notification_links_once(scenario: &Scenario, notification: &str, numbers: &[u32]) {
    for &number in numbers {
        let issue_line = format!("Issue: {}", scenario.issue_url(number));
        assert_eq!(
            notification
                .lines()
                .filter(|line| *line == issue_line)
                .count(),
            1,
            "{notification}"
        );
    }
}

/// Whether bwrap can start here. A read-machine test reports itself skipped
/// where it cannot, rather than failing on the host.
fn bwrap_starts_or_skip(reason: &str) -> bool {
    let starts = std::process::Command::new("bwrap")
        .args(["--ro-bind", "/", "/", "--", "/bin/true"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !starts {
        eprintln!("SKIPPED ({reason}): bwrap cannot start");
    }
    starts
}

#[test]
fn a_successful_triage_notification_lists_a_filed_issue_once() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.agent_does(&recommendation_script(RECOMMENDATION));
    let resend = ResendStandIn::replying(200, r#"{"id":"triage-one-issue"}"#);
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let result = scenario.run_with_env(
        &[
            "triage",
            "--file",
            report.to_str().unwrap(),
            "email",
            "day-shift@example.com",
        ],
        &[
            ("RESEND_API_KEY", "test-key"),
            ("THIRDSHIFT_RESEND_URL", resend.url()),
        ],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let requests = resend.requests();
    assert_eq!(requests.len(), 1);
    let notification = requests[0].body["text"].as_str().unwrap();
    assert_notification_links_once(&scenario, notification, &[8]);
    support::resend::assert_saved_notification(&scenario, "triage", &requests[0]);
}

#[test]
fn partial_publication_notification_lists_each_filed_issue_once() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.gh_fails("issue comment");
    let recommendation = serde_json::json!({
        "category": "bug",
        "state": "needs-triage",
        "issues": [
            {
                "title": "Handle an empty cache",
                "body": "Reproduce with an empty cache."
            },
            {
                "title": "Handle a stale cache",
                "body": "Reproduce with a stale cache."
            }
        ],
        "investigation": "Two separate problems need issues."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let result = scenario.run_with_input(&["triage"], REPORT);
    assert_ne!(result.code, Some(0), "cross-link publication should fail");
    let (_, notification) = saved_notification(&scenario, "triage");
    assert_notification_links_once(&scenario, &notification, &[8, 9]);
}

#[test]
fn successful_questionnaire_notification_lists_its_filed_issue_once() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    let recommendation = serde_json::json!({
        "category": "bug",
        "state": "needs-info",
        "issues": [{
            "title": "Identify the failing canary",
            "body": "The affected deployment is unknown.",
            "questionnaire": "For the deploy operator:\n\n1. Which canary failed?"
        }],
        "investigation": "The repository cannot identify the affected deployment."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let result = scenario.run_with_input(&["triage"], REPORT);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let (_, notification) = saved_notification(&scenario, "triage");
    assert_notification_links_once(&scenario, &notification, &[8]);
}

#[test]
fn filed_issue_links_end_the_output_and_are_readable_in_the_email() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    let recommendation = serde_json::json!({
        "category": "bug", "state": "needs-triage",
        "issues": [
            {"title": "Handle an empty cache", "body": "Reproduce with an empty cache."},
            {"title": "Handle a stale cache", "body": "Reproduce with a stale cache."}
        ],
        "investigation": "The cache reader fails for empty and stale entries."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let resend = ResendStandIn::replying(200, r#"{"id":"triage-links"}"#);
    let result = scenario.run_with_env(
        &[
            "triage",
            "--file",
            report.to_str().unwrap(),
            "email",
            "day-shift@example.com",
        ],
        &[
            ("RESEND_API_KEY", "test-key"),
            ("THIRDSHIFT_RESEND_URL", resend.url()),
        ],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let output: serde_json::Value = serde_json::from_str(result.stdout.trim()).unwrap();
    assert_eq!(output["issues"][0]["url"], scenario.issue_url(8));
    assert_eq!(output["issues"][1]["url"], scenario.issue_url(9));
    assert!(
        result.stderr.ends_with(&format!(
            "thirdshift: Triage run filing complete\nthirdshift: Issue: {}\nthirdshift: Issue: {}\n",
            scenario.issue_url(8),
            scenario.issue_url(9),
        )),
        "{}",
        result.stderr
    );
    let requests = resend.requests();
    assert_eq!(requests.len(), 1);
    let notification = requests[0].body["text"].as_str().unwrap();
    assert_notification_links_once(&scenario, notification, &[8, 9]);
    assert!(
        notification.contains("- Handle an empty cache (bug, needs-triage)\n"),
        "{notification}"
    );
    assert!(
        notification.contains("- Handle a stale cache (bug, needs-triage)\n"),
        "{notification}"
    );
    assert!(!notification.contains("\"issues\":"), "{notification}");
    assert!(
        !notification.contains("Reproduce with an empty cache."),
        "{notification}"
    );
    assert!(!notification.contains(REPORT), "{notification}");
    support::resend::assert_saved_notification(&scenario, "triage", &requests[0]);
}

#[test]
fn partial_publication_keeps_created_issue_links_in_the_last_lines() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.gh_fails("issue comment");
    let questionnaire = format!(
        "For the deploy operator:\n\n{}",
        (1..=30)
            .map(|number| format!("{number}. Which canary produced evidence item {number}?"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let recommendation = serde_json::json!({
        "category": "bug",
        "state": "needs-triage",
        "issues": [
            {
                "title": "Identify failing canary",
                "body": "The affected canary is unknown.",
                "state": "needs-info",
                "questionnaire": questionnaire
            },
            {
                "title": "Handle an empty cache",
                "body": "Reproduce with an empty cache."
            }
        ],
        "investigation": "Two separate problems need issues."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let result = scenario.run_with_input(&["triage"], REPORT);
    assert_ne!(result.code, Some(0), "cross-link publication should fail");
    let state = scenario.gh_state();
    assert_eq!(state["issues"]["8"], "OPEN");
    assert_eq!(state["issues"]["9"], "OPEN");
    let tail = result
        .stderr
        .lines()
        .rev()
        .take(5)
        .collect::<Vec<_>>()
        .join("\n");
    for number in [8, 9] {
        assert!(
            tail.contains(&scenario.issue_url(number)),
            "created issue {number} missing from final output:\n{}",
            result.stderr
        );
    }
    let (_, notification) = saved_notification(&scenario, "triage");
    assert_notification_links_once(&scenario, &notification, &[8, 9]);
    assert!(
        notification.contains("Investigation:\n  Two separate problems need issues.\n"),
        "{notification}"
    );
    assert!(notification.contains(&questionnaire), "{notification}");
    assert!(!notification.contains("\"issues\":"), "{notification}");
    assert!(
        !notification.contains("The affected canary is unknown."),
        "{notification}"
    );
}

#[test]
fn triage_comments_on_a_covering_issue_without_filing_or_changing_labels() {
    let scenario = Scenario::new();
    scenario.issue_labelled(7, &["enhancement", "ready-for-human", "in-progress"]);
    let before = scenario.gh_state();
    let recommendation = serde_json::json!({
        "category": "bug", "state": "ready-for-agent", "issues": [],
        "comments": [{"url": scenario.issue_url(7),
            "body": "Confirmed a cache miss reaches the unchecked read in cache.rs:42."}],
        "investigation": "Searched open issues; #7 already covers the empty-cache failure."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let result = scenario.run_with_input(&["triage"], REPORT);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let after = scenario.gh_state();
    assert_eq!(after["issues"], before["issues"]);
    assert_eq!(after["labels"], before["labels"]);
    let comments = after["comments"]["7"].as_array().unwrap();
    assert_eq!(comments.len(), 1);
    let comment = comments[0].as_str().unwrap();
    assert!(
        comment.starts_with("This comment was generated by AI."),
        "{comment}"
    );
    assert!(comment.contains(REPORT), "{comment}");
    assert!(comment.contains("standard input"), "{comment}");
    assert!(comment.contains("cache.rs:42"), "{comment}");
    let output: serde_json::Value = serde_json::from_str(result.stdout.trim()).unwrap();
    assert_eq!(output["comments"][0]["url"], scenario.issue_url(7));
    assert!(
        result
            .stderr
            .ends_with(&format!("thirdshift: Issue: {}\n", scenario.issue_url(7))),
        "{}",
        result.stderr
    );
    let (_, notification) = saved_notification(&scenario, "triage");
    assert!(
        notification.contains(&scenario.issue_url(7)),
        "{notification}"
    );
}

#[test]
fn recommend_only_names_the_covering_issue_and_comment_without_github_writes() {
    let scenario = Scenario::new();
    let before = scenario.gh_state();
    let recommendation = serde_json::json!({
        "category": "bug", "state": "ready-for-agent", "issues": [],
        "comments": [{"url": scenario.issue_url(7), "body": "New cache-miss evidence."}],
        "investigation": "An open issue already covers this Report."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let result = scenario.run_with_input(&["triage", "--recommend-only"], REPORT);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.gh_state(), before);
    let output: serde_json::Value = serde_json::from_str(result.stdout.trim()).unwrap();
    assert_eq!(output, recommendation);
    assert!(
        result
            .stderr
            .ends_with("thirdshift: Triage run recommendation complete\n"),
        "{}",
        result.stderr
    );
    let (_, notification) = saved_notification(&scenario, "triage");
    assert!(
        !notification.lines().any(|line| line.starts_with("Issue:")),
        "{notification}"
    );
    assert!(
        notification.contains(&scenario.issue_url(7)),
        "{notification}"
    );
    assert!(
        notification.contains(&format!("Comment targets:\n- {}\n", scenario.issue_url(7))),
        "{notification}"
    );
    assert!(
        !notification.contains("New cache-miss evidence."),
        "{notification}"
    );
}

#[test]
fn invalid_comment_targets_fail_before_any_issue_is_filed() {
    for target in [
        "https://github.com/elsewhere/widgets/issues/7".to_string(),
        "https://github.com/acme/other/issues/7".to_string(),
        "https://github.com/acme/widgets/issues/404".to_string(),
        "https://github.com/acme/widgets/issues/7".to_string(),
    ] {
        let scenario = Scenario::new();
        scenario.issue_is(7, "CLOSED");
        scenario.repo_has_labels(&["bug"]);
        let before = scenario.gh_state();
        let recommendation = serde_json::json!({
            "category": "bug", "state": "needs-triage",
            "issues": [{"title": "Separate new problem", "body": "Do not file before validation."}],
            "comments": [{"url": target, "body": "New evidence."}],
            "investigation": "The proposed existing issue cannot receive this Report."
        });
        scenario.agent_does(&recommendation_script(&recommendation.to_string()));
        let result = scenario.run_with_input(&["triage"], REPORT);
        assert_ne!(result.code, Some(0), "{target}: {}", result.stderr);
        assert!(result.stdout.is_empty(), "{}", result.stdout);
        assert_eq!(scenario.gh_state(), before, "{target}");
    }
}

#[test]
fn questionnaires_reach_the_issue_and_notification_for_the_person_with_the_answer() {
    for questionnaire in [
        "For the reporter:\n\n1. Which canary failed?",
        "For the deploy operator:\n\n1. Which canary failed?\n2. What did the cache log say?",
    ] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        let issue = serde_json::json!({
            "title": "Investigate the canary", "body": "The repository cannot identify the affected canary.",
            "questionnaire": questionnaire
        });
        let recommendation = serde_json::json!({
            "category": "bug", "state": "needs-info", "issues": [issue],
            "investigation": "Checked the cache reader; the affected deployment is unknown."
        });
        scenario.agent_does(&recommendation_script(&recommendation.to_string()));
        let result = scenario.run_with_input(&["triage", "--allow-ready-for-agent"], REPORT);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert_eq!(scenario.issue_labels(8), ["bug", "needs-info"]);
        let gh = scenario.gh_state();
        let body = gh["bodies"]["8"].as_str().unwrap();
        assert!(body.contains(questionnaire), "{body}");
        let (_, notification) = saved_notification(&scenario, "triage");
        assert!(notification.contains(questionnaire), "{notification}");
        assert!(
            notification.contains(&scenario.issue_url(8)),
            "{notification}"
        );
        let calls = scenario.claude_calls();
        assert!(
            calls[0]["skill_files"]["thirdshift-to-questionnaire/SKILL.md"]
                .as_str()
                .is_some()
        );
    }
}

#[test]
fn a_comment_failure_still_notifies_issues_already_commented_on() {
    let scenario = Scenario::new();
    scenario.issue_is(8, "OPEN");
    scenario.gh_fails("issue comment 8");
    let report = "Cache fails.\n```\n</details>\n````\n";
    let path = scenario.path("report.txt");
    fs::write(&path, report).unwrap();
    let recommendation = serde_json::json!({
        "category": "bug", "state": "needs-triage", "issues": [],
        "comments": [
            {"url": scenario.issue_url(7), "body": "Confirmed the first cache failure."},
            {"url": scenario.issue_url(8), "body": "Confirmed a separate problem."}
        ],
        "investigation": "Two open issues cover the Report's separate problems."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let result = scenario.run(&["triage", "--file", path.to_str().unwrap()]);
    assert_ne!(result.code, Some(0));
    assert!(
        result
            .stderr
            .ends_with(&format!("thirdshift: Issue: {}\n", scenario.issue_url(7))),
        "{}",
        result.stderr
    );
    let state = scenario.gh_state();
    let comment = state["comments"]["7"][0].as_str().unwrap();
    assert!(comment.contains(report), "{comment}");
    assert!(comment.contains("`````text"), "{comment}");
    assert!(comment.contains(path.to_str().unwrap()), "{comment}");
    assert!(state["comments"]["8"].is_null());
    let (_, notification) = saved_notification(&scenario, "triage");
    assert!(
        notification.contains(&scenario.issue_url(7)),
        "{notification}"
    );
    assert!(
        notification.contains("already filed or commented on"),
        "{notification}"
    );
    assert!(
        !notification
            .lines()
            .any(|line| line == format!("Issue: {}", scenario.issue_url(8))),
        "{notification}"
    );
}

#[test]
fn blank_questionnaires_are_absent_without_a_correction() {
    for (state, issue_state) in [
        ("ready-for-agent", None),
        ("ready-for-human", None),
        ("wontfix", None),
        ("needs-triage", None),
        ("needs-info", Some("ready-for-agent")),
        ("ready-for-agent", Some("ready-for-human")),
        ("needs-info", Some("wontfix")),
    ] {
        for questionnaire in [
            serde_json::Value::Null,
            "".into(),
            "   ".into(),
            "\t\n\u{2003}".into(),
        ] {
            let scenario = Scenario::new();
            scenario.repo_has_labels(&["bug"]);
            let before = scenario.gh_state();
            let mut issue = serde_json::json!({
                "title": "Handle an empty cache", "body": "Reproduced with an empty cache.",
                "questionnaire": questionnaire
            });
            if let Some(state) = issue_state {
                issue["state"] = state.into();
            }
            let recommendation = serde_json::json!({
                "category": "bug", "state": state, "issues": [issue],
                "investigation": "The cache read assumes an entry exists."
            });
            scenario.agent_does(&recommendation_script(&recommendation.to_string()));
            let result = scenario.run_with_input(&["triage", "--recommend-only"], REPORT);
            assert_eq!(result.code, Some(0), "{recommendation}: {}", result.stderr);
            let output: serde_json::Value = serde_json::from_str(&result.stdout).unwrap();
            assert!(
                output["issues"][0].get("questionnaire").is_none(),
                "{output}"
            );
            assert_eq!(scenario.claude_calls().len(), 1, "{recommendation}");
            assert_eq!(scenario.gh_state(), before);
            let (_, notification) = saved_notification(&scenario, "triage");
            assert!(!notification.contains("Questionnaire:"), "{notification}");
        }
    }
}

#[test]
fn blank_questionnaires_are_not_published_or_notified() {
    for state in ["ready-for-agent", "ready-for-human", "wontfix"] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        let recommendation = serde_json::json!({
            "category": "bug", "state": state,
            "issues": [{"title": "Empty cache", "body": "Reproduced locally.", "questionnaire": " \t\n"}],
            "investigation": "Checked the cache reader."
        });
        scenario.agent_does(&recommendation_script(&recommendation.to_string()));
        let result = scenario.run_with_input(&["triage", "--allow-ready-for-agent"], REPORT);
        assert_eq!(result.code, Some(0), "{state}: {}", result.stderr);
        let output: serde_json::Value = serde_json::from_str(&result.stdout).unwrap();
        assert!(
            output["issues"][0].get("questionnaire").is_none(),
            "{output}"
        );
        assert_eq!(scenario.issue_labels(8), ["bug", state]);
        assert_eq!(scenario.claude_calls().len(), 1);
        let gh = scenario.gh_state();
        assert!(
            !gh["bodies"]["8"]
                .as_str()
                .unwrap()
                .contains("## Questionnaire")
        );
        assert_eq!(
            gh["issues"]["8"],
            if state == "wontfix" { "CLOSED" } else { "OPEN" }
        );
        let (_, notification) = saved_notification(&scenario, "triage");
        assert!(!notification.contains("Questionnaire:"), "{notification}");
    }
}

#[test]
fn questionnaires_are_required_only_for_needs_info() {
    for (state, issue_state, blocked, questionnaire) in [
        ("needs-info", None, false, None),
        ("needs-info", None, false, Some("")),
        ("needs-info", None, false, Some(" \n\u{2003}")),
        (
            "ready-for-human",
            None,
            false,
            Some("For the Day shift: which policy?"),
        ),
        ("ready-for-agent", Some("NEEDS-INFO"), false, None),
        (
            "ready-for-agent",
            None,
            true,
            Some("For the operator: which canary?"),
        ),
        (
            "ready-for-agent",
            None,
            false,
            Some("For the operator: which canary?"),
        ),
        (
            "needs-triage",
            None,
            false,
            Some("For the operator: which canary?"),
        ),
        (
            "wontfix",
            None,
            false,
            Some("For the operator: which canary?"),
        ),
        (
            "needs-info",
            Some("ready-for-agent"),
            false,
            Some("For the operator: which canary?"),
        ),
    ] {
        for flags in [vec!["triage"], vec!["triage", "--recommend-only"]] {
            let scenario = Scenario::new();
            scenario.repo_has_labels(&["bug"]);
            let before = scenario.gh_state();
            let mut issue =
                serde_json::json!({"title": "Canary failure", "body": "Checked the cache reader."});
            if let Some(state) = issue_state {
                issue["state"] = state.into();
            }
            if blocked {
                issue["confirmation_blocked"] = "Production access is needed.".into();
            }
            if let Some(text) = questionnaire {
                issue["questionnaire"] = text.into();
            }
            let recommendation = serde_json::json!({
                "category": "bug", "state": state, "issues": [issue], "investigation": "Checked locally."
            });
            scenario.agent_does(&recommendation_script(&recommendation.to_string()));
            let result = scenario.run_with_input(&flags, REPORT);
            assert_ne!(
                result.code,
                Some(0),
                "accepted {recommendation}: {}",
                result.stderr
            );
            assert!(result.stderr.contains("questionnaire"), "{}", result.stderr);
            assert_eq!(scenario.gh_state(), before);
        }
    }
}

#[test]
fn mixed_outcomes_keep_questionnaires_with_their_issues_and_email_only_the_day_shift() {
    for recommend_only in [false, true] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        let before = scenario.gh_state();
        let resend = ResendStandIn::replying(200, r#"{"id":"questionnaire-email"}"#);
        let report = scenario.path("report.txt");
        fs::write(&report, "From reporter@example.com: the canary fails.").unwrap();
        let reporter_questions = "For the reporter:\n\n1. Which canary failed?";
        let recommendation = serde_json::json!({
            "category": "bug", "state": "needs-info",
            "issues": [
                {"title": "Identify the canary", "body": "The deployment is unknown.", "questionnaire": reporter_questions},
                {"title": "Read production logs", "body": "The logs need an operator.", "state": "ready-for-human"},
                {"title": "Fix cache read", "body": "Reproduced locally.", "state": "ready-for-agent"},
                {"title": "Decide cache policy", "body": "Needs triage.", "state": "needs-triage"},
                {"title": "Retire old canary", "body": "Already unsupported.", "state": "wontfix"}
            ],
            "comments": [{"url": scenario.issue_url(7), "body": "Confirmed the existing canary failure."}],
            "investigation": "Reproduced the cache read; other details require people."
        });
        scenario.agent_does(&recommendation_script(&recommendation.to_string()));
        let mut args = vec![
            "triage",
            "--file",
            report.to_str().unwrap(),
            "email",
            "day-shift@example.com",
        ];
        if recommend_only {
            args.push("--recommend-only");
        }
        let result = scenario.run_with_env(
            &args,
            &[
                ("RESEND_API_KEY", "test-key"),
                ("THIRDSHIFT_RESEND_URL", resend.url()),
            ],
        );
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        let output: serde_json::Value = serde_json::from_str(result.stdout.trim()).unwrap();
        assert_eq!(output["comments"][0]["url"], scenario.issue_url(7));
        for index in 1..5 {
            assert!(
                output["issues"][index].get("questionnaire").is_none(),
                "{output}"
            );
        }
        let requests = resend.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].body["to"], "day-shift@example.com");
        let notification = requests[0].body["text"].as_str().unwrap();
        assert!(notification.contains(reporter_questions), "{notification}");
        let cache_state = if recommend_only {
            "ready-for-agent"
        } else {
            "needs-triage"
        };
        assert!(
            notification.contains(&format!("- Fix cache read (bug, {cache_state})\n")),
            "{notification}"
        );
        assert!(
            notification.contains(&scenario.issue_url(7)),
            "{notification}"
        );
        support::resend::assert_saved_notification(&scenario, "triage", &requests[0]);
        if recommend_only {
            assert_eq!(scenario.gh_state(), before);
        } else {
            let state = scenario.gh_state();
            assert_eq!(state["labels"]["7"], before["labels"]["7"]);
            let comment = state["comments"]["7"][0].as_str().unwrap();
            assert!(comment.contains("Confirmed the existing canary failure."));
            assert!(comment.contains("From reporter@example.com: the canary fails."));
            let body = state["bodies"]["8"].as_str().unwrap();
            assert!(body.contains(reporter_questions), "{body}");
            for number in 8..=12 {
                assert!(
                    notification.contains(&scenario.issue_url(number)),
                    "{notification}"
                );
            }
            for number in 9..=12 {
                let body = state["bodies"][number.to_string()].as_str().unwrap();
                assert!(!body.contains("## Questionnaire"), "{body}");
            }
        }
    }
}

#[test]
fn triage_files_by_default_and_holds_recommended_readiness_for_the_day_shift() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.agent_does(&recommendation_script(RECOMMENDATION));
    let result = scenario.run_with_input(&["triage"], REPORT);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let state = scenario.gh_state();
    assert_eq!(state["titles"]["8"], "Handle an empty cache");
    assert_eq!(scenario.issue_labels(8), ["bug", "needs-triage"]);
    let body = state["bodies"]["8"].as_str().unwrap();
    assert!(
        body.starts_with("This issue was generated by AI."),
        "{body}"
    );
    assert!(body.contains("<details>"), "{body}");
    assert!(body.contains(REPORT), "{body}");
    assert!(body.contains("standard input"), "{body}");
    assert!(body.contains("ready-for-agent was recommended"), "{body}");
    let output: serde_json::Value = serde_json::from_str(result.stdout.trim()).unwrap();
    assert_eq!(output["issues"][0]["url"], scenario.issue_url(8));
    assert_eq!(output["issues"][0]["state"], "needs-triage");
    let (_, notification) = saved_notification(&scenario, "triage");
    assert!(
        notification.contains(&scenario.issue_url(8)),
        "{notification}"
    );
}

#[test]
fn readiness_requires_the_flag_or_user_config_permission() {
    for (config, flags, expected) in [
        ("", vec!["--allow-ready-for-agent"], "ready-for-agent"),
        (
            "[triage]\nallow_ready_for_agent = true\n",
            vec![],
            "ready-for-agent",
        ),
        (
            "[triage]\nallow_ready_for_agent = false\n",
            vec![],
            "needs-triage",
        ),
        (
            "[triage]\nallow_ready_for_agent = false\n",
            vec!["--allow-ready-for-agent"],
            "ready-for-agent",
        ),
    ] {
        let scenario = Scenario::new();
        scenario.user_config_is(config);
        scenario.repo_has_labels(&["Bug"]);
        scenario.agent_does(&recommendation_script(RECOMMENDATION));
        let mut args = vec!["triage"];
        args.extend(flags);
        let result = scenario.run_with_input(&args, REPORT);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert_eq!(scenario.issue_labels(8), ["Bug", expected]);
    }
}

#[test]
fn separate_problems_are_cross_linked_with_independent_labels_and_the_file_report() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug", "enhancement"]);
    let report = "Cache fails.\n```\n</details>\n````\nProduction also needs a dashboard.\n";
    let path = scenario.path("original-report.txt");
    fs::write(&path, report).unwrap();
    let recommendation = serde_json::json!({
        "category": "bug", "state": "ready-for-agent",
        "issues": [
            {"title": "Handle cache miss", "body": "Confirmed with an empty cache."},
            {"title": "Inspect the production dashboard", "body": "Ask the operator to inspect it.",
             "category": "enhancement", "state": "ready-for-agent",
             "confirmation_blocked": "Production credentials are needed to confirm the dashboard problem."}
        ],
        "investigation": "Confirmed the cache failure locally; production is inaccessible."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let result = scenario.run(&[
        "triage",
        "--allow-ready-for-agent",
        "--file",
        path.to_str().unwrap(),
    ]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.issue_labels(8), ["bug", "ready-for-agent"]);
    assert_eq!(scenario.issue_labels(9), ["enhancement", "ready-for-human"]);
    let state = scenario.gh_state();
    let (_, notification) = saved_notification(&scenario, "triage");
    for (number, other) in [(8, 9), (9, 8)] {
        let body = state["bodies"][number.to_string()].as_str().unwrap();
        assert!(body.contains(report), "{body}");
        assert!(body.contains(path.to_str().unwrap()), "{body}");
        assert!(body.contains("`````text"), "{body}");
        let comments = state["comments"][number.to_string()].as_array().unwrap();
        let links = comments[0].as_str().unwrap();
        assert!(
            links.starts_with("This comment was generated by AI."),
            "{links}"
        );
        assert!(links.contains(&scenario.issue_url(other)), "{links}");
        assert!(
            notification.contains(&scenario.issue_url(number)),
            "{notification}"
        );
    }
    assert!(
        state["bodies"]["9"]
            .as_str()
            .unwrap()
            .contains("Production credentials are needed")
    );
}

#[test]
fn a_cross_link_failure_still_notifies_every_issue_filed_with_its_questionnaire() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.gh_fails("issue comment");
    let questionnaire =
        "For the deploy operator:\n\n1. Which canary failed, and what redacted logs identify it?";
    let recommendation = serde_json::json!({
        "category": "bug", "state": "ready-for-agent",
        "issues": [
            {"title": "Identify failing canary", "body": "The canary is unknown.", "state": "needs-info", "questionnaire": questionnaire},
            {"title": "Handle an empty cache", "body": "Reproduce with an empty cache."}
        ],
        "investigation": "The cache read assumes an entry exists."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let result = scenario.run_with_input(&["triage"], REPORT);
    assert_ne!(result.code, Some(0), "cross-link publication should fail");
    let state = scenario.gh_state();
    assert_eq!(state["issues"]["9"], "OPEN");
    assert!(
        state["bodies"]["8"]
            .as_str()
            .unwrap()
            .contains(questionnaire)
    );
    let (_, notification) = saved_notification(&scenario, "triage");
    for number in [8, 9] {
        assert!(
            notification.contains(&scenario.issue_url(number)),
            "{notification}"
        );
    }
    assert!(
        notification.contains(questionnaire),
        "filed questionnaire missing from failed Run notification: {notification}"
    );
}

const OPERATOR_GITHUB_ENV: &[(&str, &str)] = &[
    ("GH_TOKEN", "operator-token"),
    ("GITHUB_TOKEN", "operator-token"),
    ("GH_ENTERPRISE_TOKEN", "operator-token"),
    ("GITHUB_ENTERPRISE_TOKEN", "operator-token"),
    ("SSH_AUTH_SOCK", "/fixture/ssh-agent"),
];

fn triage_with_operator_credentials(scenario: &Scenario) -> support::RunResult {
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    scenario.run_with_env(
        &[
            "triage",
            "--recommend-only",
            "--file",
            report.to_str().unwrap(),
        ],
        OPERATOR_GITHUB_ENV,
    )
}

fn token_info(expires_in_hours: i64, issues_permission: &str) -> String {
    serde_json::json!({
        "expires_at": (chrono::Utc::now() + chrono::TimeDelta::hours(expires_in_hours)).to_rfc3339(),
        "permissions": {"contents": "read", "issues": issues_permission, "metadata": "read", "pull_requests": "read"}
    })
    .to_string()
}

fn write_token_info(token: &std::path::Path, info: String) {
    fs::write(token.with_added_extension("info"), info).unwrap();
}

#[test]
fn triage_reads_the_repositories_app_token_again_for_the_correction_session() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.user_config_is(
        "[triage.read_token_file]\n'Acme/Widgets' = '~/app.token'\n'acme/other' = '~/other-token'\n",
    );
    let token = scenario.path("home/app.token");
    fs::write(&token, "first-app-token\n").unwrap();
    write_token_info(&token, token_info(1, "read"));
    let other = scenario.path("home/other-token");
    fs::write(&other, "other-repository-token").unwrap();
    write_token_info(&other, token_info(1, "read"));
    let no_operator_credentials = r#"test -z "${GITHUB_TOKEN+x}${GH_ENTERPRISE_TOKEN+x}${GITHUB_ENTERPRISE_TOKEN+x}${SSH_AUTH_SOCK+x}""#;
    scenario.agent_does_in_session(
        1,
        &format!(
            r#"{no_operator_credentials}
test "$GH_TOKEN" = first-app-token
printf '%s\n' second-app-token > {token:?}
printf '%s\n' 'Needs a correction' > "$FAKE_CLAUDE_FINAL_MESSAGE""#,
        ),
    );
    scenario.agent_does_in_session(
        2,
        &format!(
            "{no_operator_credentials}\ntest \"$GH_TOKEN\" = second-app-token\n{}",
            recommendation_script(RECOMMENDATION)
        ),
    );
    let result = triage_with_operator_credentials(&scenario);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.claude_calls().len(), 2);
}

#[test]
fn triage_runs_without_github_credentials_when_the_app_token_is_unusable_or_unset() {
    for (case, contents, info, warning) in [
        (
            "missing",
            None,
            Some(token_info(1, "read")),
            Some("could not read token"),
        ),
        (
            "unreadable",
            None,
            Some(token_info(1, "read")),
            Some("could not read token"),
        ),
        (
            "empty",
            Some(" \n"),
            Some(token_info(1, "read")),
            Some("token file is empty"),
        ),
        (
            "expired",
            Some("expired-app-token"),
            Some(token_info(-1, "read")),
            Some("token has expired"),
        ),
        (
            "write",
            Some("writable-app-token"),
            Some(token_info(1, "write")),
            Some("permissions are not read-only"),
        ),
        (
            "unknown",
            Some("unverified-app-token"),
            None,
            Some("could not read token metadata"),
        ),
        (
            "malformed metadata",
            Some("unverified-app-token"),
            Some("unverified-app-token".into()),
            Some("token metadata is invalid"),
        ),
        ("unset", None, None, None),
        ("unmatched", None, None, None),
    ] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        scenario.user_config_is(match case {
            "unset" => "",
            "unmatched" => "[triage.read_token_file]\n'acme/other' = '~/read-token'\n",
            _ => "[triage]\nread_token_file = '~/read-token'\n",
        });
        let token = scenario.path("home/read-token");
        if let Some(contents) = contents {
            fs::write(&token, contents).unwrap();
        }
        if case == "unreadable" {
            fs::create_dir(&token).unwrap();
        }
        if let Some(info) = info {
            write_token_info(&token, info);
        }
        scenario.agent_does(&format!(
            r#"test -z "${{GH_TOKEN+x}}${{GITHUB_TOKEN+x}}${{GH_ENTERPRISE_TOKEN+x}}${{GITHUB_ENTERPRISE_TOKEN+x}}${{SSH_AUTH_SOCK+x}}"
{}"#,
            recommendation_script(RECOMMENDATION)
        ));
        let result = triage_with_operator_credentials(&scenario);
        assert_eq!(result.code, Some(0), "{case}: {}", result.stderr);
        let token_warning = result
            .stderr
            .lines()
            .find(|line| line.contains("warning:") && line.contains("triage.read_token_file"));
        match warning {
            Some(expected) => assert!(
                token_warning.is_some_and(|line| line.contains(expected)),
                "{case}: {}",
                result.stderr
            ),
            None => assert!(token_warning.is_none(), "{case}: {}", result.stderr),
        }
        if let Some(contents) = contents.filter(|contents| !contents.trim().is_empty()) {
            assert!(
                !result.stderr.contains(contents),
                "{case}: {}",
                result.stderr
            );
        }
    }
}

#[test]
fn triage_refreshes_read_machine_masks_for_later_sessions() {
    use std::os::unix::fs::PermissionsExt;

    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.user_config_is(
        "[triage.read_token_file]\n'acme/other' = '~/fixture-token-files/read-token'\n",
    );
    let token = scenario.path("home/fixture-token-files/read-token");
    fs::create_dir(token.parent().unwrap()).unwrap();
    let observed = scenario.path("mount-plan.txt");
    let bwrap = scenario.path("bin/bwrap");
    fs::write(
        &bwrap,
        r#"#!/bin/sh
if [ "$1" = --version ]; then printf '%s\n' 'bubblewrap fixture'; exit 0; fi
covered=no
while [ "$#" -gt 0 ]; do
    case "$1" in
        --ro-bind|--ro-bind-try)
            if [ "$3" != / ]; then
                case "$TRIAGE_FIXTURE_TOKEN" in "$3"|"$3"/*) covered=yes;; esac
            fi
            shift 3;;
        --tmpfs)
            case "$TRIAGE_FIXTURE_TOKEN" in "$2"|"$2"/*) covered=yes;; esac
            shift 2;;
        --) shift; break;;
        *) shift;;
    esac
done
[ "$1" != /bin/true ] || exit 0
printf '%s\n' "$covered" >> "$TRIAGE_FIXTURE_MOUNTS"
exec bash -c 'exec -a claude "$@"' bash "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(bwrap, fs::Permissions::from_mode(0o755)).unwrap();
    scenario.agent_does_in_session(1, &format!(
        "printf '%s\\n' fixture > {token:?}\nprintf '%s\\n' 'Needs a correction' > \"$FAKE_CLAUDE_FINAL_MESSAGE\""
    ));
    scenario.agent_does_in_session(2, &recommendation_script(RECOMMENDATION));
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let result = scenario.run_with_env(
        &[
            "triage",
            "--read-machine",
            "--recommend-only",
            "--file",
            report.to_str().unwrap(),
        ],
        &[
            ("TRIAGE_FIXTURE_TOKEN", token.to_str().unwrap()),
            ("TRIAGE_FIXTURE_MOUNTS", observed.to_str().unwrap()),
        ],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let plans = fs::read_to_string(observed).unwrap();
    assert_eq!(plans.lines().count(), 2, "{plans}");
    assert_eq!(plans.lines().last(), Some("yes"), "{plans}");
}

#[test]
fn correction_masks_files_created_by_the_first_mint() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.user_config_is("[triage]\nread_token_file = '~/read-token'\n");
    let token = scenario.path("home/read-token");
    let metadata = token.with_added_extension("info");
    let capture = scenario.path("mount-arguments");
    support::write_executable(
        &scenario.path("bin/bwrap"),
        r#"#!/bin/sh
set -eu
if [ "${1-}" = --version ]; then printf '%s\n' 'bubblewrap 0.11.0'; exit 0; fi
printf '%s\n' "$@" > "$FAKE_BWRAP_CAPTURE.pending"
while [ "$1" != -- ]; do shift; done
shift
if [ "$1" = /bin/true ]; then exit 0; fi
mv "$FAKE_BWRAP_CAPTURE.pending" "$FAKE_BWRAP_CAPTURE"
exec bash -c 'exec -a claude "$@"' bash "$@"
"#,
    );
    scenario.agent_does_in_session(1, &format!(
        "test -z \"${{GH_TOKEN+x}}\"\n{}\nprintf '%s\\n' 'Needs a correction' > \"$FAKE_CLAUDE_FINAL_MESSAGE\"",
        waits_on("first-mint")
    ));
    scenario.agent_does_in_session(
        2,
        &format!(
            "test \"$GH_TOKEN\" = synthetic-installation-token\n{}",
            recommendation_script(RECOMMENDATION)
        ),
    );
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let held = scenario.run_until(
        &[
            "triage",
            "--recommend-only",
            "--read-machine",
            "--file",
            report.to_str().unwrap(),
        ],
        &[("FAKE_BWRAP_CAPTURE", capture.to_str().unwrap())],
        "started-first-mint",
    );
    fs::write(&metadata, token_info(1, "read")).unwrap();
    fs::write(&token, "synthetic-installation-token\n").unwrap();
    release(&scenario, "first-mint");
    let result = held.finish();
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let capture = fs::read_to_string(capture).unwrap();
    let args: Vec<_> = capture.lines().take_while(|arg| *arg != "--").collect();
    for file in [token, metadata] {
        let file = file.canonicalize().unwrap();
        let file_mask = args
            .windows(3)
            .any(|args| args[0] == "--ro-bind" && std::path::Path::new(args[2]) == file.as_path());
        let directory_mask = args
            .windows(2)
            .any(|args| args[0] == "--tmpfs" && file.starts_with(args[1]));
        assert!(
            file_mask || directory_mask,
            "no Bubblewrap mask for {}",
            file.display()
        );
    }
}

#[test]
fn triage_isolates_github_credentials_and_still_publishes() {
    if !bwrap_starts_or_skip("Triage GitHub credential isolation") {
        return;
    }
    let mut failures = Vec::new();
    for (read_machine, has_app_token) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        scenario.use_real_triage_sandbox();
        let home = scenario.path("home");
        let cli_config = home.join("custom-gh");
        let custom_store = home.join("custom-git-store");
        fs::write(&custom_store, "fixture GitHub credential\n").unwrap();
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .open(home.join(".gitconfig"))
                .unwrap(),
            "[credential]\n\thelper = store --file '{}'",
            custom_store.display()
        )
        .unwrap();
        let outside = scenario.path("host-evidence");
        fs::write(&outside, "host evidence").unwrap();
        let app_key = home.join(".config/thirdshift-app/fleet/private-key.pem");
        fs::create_dir_all(app_key.parent().unwrap()).unwrap();
        fs::write(&app_key, "fixture app key").unwrap();
        let token = home.join("read-token");
        if has_app_token {
            scenario.user_config_is("[triage]\nread_token_file = '~/read-token'\n");
            fs::write(&token, "app-installation-token\n").unwrap();
            write_token_info(&token, token_info(1, "read"));
        }
        for path in [
            ".config/gh/hosts.yml",
            "custom-gh/hosts.yml",
            ".ssh/id_ed25519",
            ".git-credentials",
            ".config/git/credentials",
            ".thirdshift/credentials.toml",
        ] {
            let path = home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let content = if path.ends_with("credentials.toml") {
                "[resend]\nkey = 'fixture'\n"
            } else {
                "fixture GitHub credential"
            };
            fs::write(path, content).unwrap();
        }
        let event = serde_json::json!({
            "type": "result", "subtype": "success", "is_error": false,
            "result": format!("Triage recommendation: {RECOMMENDATION}")
        });
        fs::remove_file(scenario.path("bin/claude")).unwrap();
        support::write_executable(
            &scenario.path("bin/claude"),
            &format!(
                r#"#!/bin/bash
set -eu
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit; fi
if [ "$HOME" = {home:?} ]; then echo 'Triage is using the operator home' >&2; exit 31; fi
if [ {has_app_token} = true ]; then
    test "$GH_TOKEN" = app-installation-token
else
    test -z "${{GH_TOKEN+x}}"
fi
test -z "${{GITHUB_TOKEN+x}}${{GH_ENTERPRISE_TOKEN+x}}${{GITHUB_ENTERPRISE_TOKEN+x}}${{SSH_AUTH_SOCK+x}}"
test -d "$GH_CONFIG_DIR"
test -z "$(ls -A "$GH_CONFIG_DIR")"
for path in .config/gh .ssh .gitconfig .git-credentials .config/git; do
    test ! -e "$HOME/$path"
done
for path in .config/gh/hosts.yml custom-gh/hosts.yml .ssh/id_ed25519 .git-credentials .config/git/credentials .thirdshift/credentials.toml; do
    test -z "$(cat {home:?}/"$path" 2>/dev/null || true)"
done
test ! -s {app_key:?}
test ! -s {token:?}
if [ {read_machine} = true ]; then
    test "$(cat {outside:?})" = 'host evidence'
    test ! -s {custom_store:?}
else
    test ! -e {outside:?}
    test "$(git rev-parse --is-inside-work-tree)" = true
fi
printf '%s\n' '{event}'
"#
            ),
        );
        let report = scenario.path("report.txt");
        fs::write(&report, REPORT).unwrap();
        let mut args = vec!["triage", "--file", report.to_str().unwrap()];
        if read_machine {
            args.push("--read-machine");
        }
        let result = scenario.run_with_env(
            &args,
            &[
                ("GH_CONFIG_DIR", cli_config.to_str().unwrap()),
                ("GH_TOKEN", "fixture"),
                ("GITHUB_TOKEN", "fixture"),
                ("GH_ENTERPRISE_TOKEN", "fixture"),
                ("GITHUB_ENTERPRISE_TOKEN", "fixture"),
                ("SSH_AUTH_SOCK", "/fixture/ssh-agent"),
            ],
        );
        if result.code == Some(0) {
            assert_eq!(scenario.issue_labels(8), ["bug", "needs-triage"]);
        } else {
            failures.push(format!(
                "read_machine={read_machine}, has_app_token={has_app_token}: {}",
                result.stderr
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn read_machine_reads_outside_but_writes_only_inside_the_worktree() {
    if !bwrap_starts_or_skip("Triage filesystem confinement") {
        return;
    }
    let scenario = Scenario::new();
    scenario.use_real_triage_sandbox();
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["enhancement", "ready-for-human", "in-progress"]);
    let existing_labels = scenario.issue_labels(7);
    let questionnaire = "For the deploy operator:\n\n1. Which canary failed?";
    let recommendation = serde_json::json!({
        "category": "bug", "state": "ready-for-agent",
        "issues": [
            {"title": "Handle an empty cache", "body": "Reproduce with an empty cache."},
            {"title": "Identify the canary", "body": "The affected deployment is unknown.",
             "state": "needs-info", "questionnaire": questionnaire}
        ],
        "comments": [{"url": scenario.issue_url(7),
            "body": "Host evidence confirms the existing empty-cache failure."}],
        "investigation": "Read host evidence; outside writes denied; worktree writes allowed."
    });
    let session_result = serde_json::json!({
        "type": "result", "subtype": "success", "is_error": false,
        "result": format!("Triage recommendation: {recommendation}")
    });
    let outside = scenario.path("host-evidence.txt");
    fs::write(&outside, "host evidence").unwrap();
    fs::create_dir_all(scenario.path("home/.claude")).unwrap();
    fs::write(
        scenario.path("home/.claude/.credentials.json"),
        "production login",
    )
    .unwrap();
    // The ordinary fake records outside the worktree. This stand-in answers
    // Plan usage probes separately and emits sandbox observations through
    // the real Session protocol.
    fs::remove_file(scenario.path("bin/claude")).unwrap();
    support::write_executable(
        &scenario.path("bin/claude"),
        &format!(
            r#"#!/bin/bash
set -eu
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit; fi
if [ "$1" = -p ] && [ "${{2:-}}" = /usage ]; then exit 0; fi
test "$(cat {outside:?})" = 'host evidence'
if (echo changed > {outside:?}) 2>/dev/null; then exit 31; fi
if touch {outside:?}.new 2>/dev/null; then exit 32; fi
ln -s {outside:?} escape
if (echo changed > escape) 2>/dev/null; then exit 33; fi
echo scratch > local-scratch
test "$(cat local-scratch)" = scratch
test "$(cat escape)" = 'host evidence'
test "$(cat "$HOME/.claude/.credentials.json")" = 'production login'
echo refreshed > "$HOME/.claude/.credentials.json"
mkdir -p "$HOME/.claude/projects"
echo session > "$HOME/.claude/projects/session"
touch "$TMPDIR/scratch"
case "${{@: -1}}" in *'read the whole machine'*) ;; *) exit 34 ;; esac
echo '{{"type":"system","subtype":"init","session_id":"triage-sandbox"}}'
printf '%s\n' '{session_result}'
"#,
        ),
    );
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let result = scenario.run(&[
        "triage",
        "--read-machine",
        "--file",
        report.to_str().unwrap(),
    ]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let recommendation: serde_json::Value = serde_json::from_str(result.stdout.trim()).unwrap();
    assert_eq!(
        recommendation["investigation"],
        "Read host evidence; outside writes denied; worktree writes allowed."
    );
    assert_eq!(scenario.issue_labels(8), ["bug", "needs-triage"]);
    assert_eq!(recommendation["issues"][0]["url"], scenario.issue_url(8));
    assert_eq!(scenario.issue_labels(9), ["bug", "needs-info"]);
    assert_eq!(recommendation["issues"][1]["url"], scenario.issue_url(9));
    let gh = scenario.gh_state();
    assert_eq!(scenario.issue_labels(7), existing_labels);
    assert_eq!(recommendation["comments"][0]["url"], scenario.issue_url(7));
    let comment = gh["comments"]["7"][0].as_str().unwrap();
    assert!(comment.contains(REPORT), "{comment}");
    assert!(
        comment.contains("Host evidence confirms the existing empty-cache failure."),
        "{comment}"
    );
    assert!(comment.contains(report.to_str().unwrap()), "{comment}");
    let body = gh["bodies"]["9"].as_str().unwrap();
    assert!(body.contains(questionnaire), "{body}");
    let (_, notification) = saved_notification(&scenario, "triage");
    assert!(
        notification.contains(&scenario.issue_url(7)),
        "{notification}"
    );
    assert!(
        notification.contains(&scenario.issue_url(8)),
        "{notification}"
    );
    assert!(
        notification.contains(&scenario.issue_url(9)),
        "{notification}"
    );
    assert!(notification.contains(questionnaire), "{notification}");
    assert_eq!(fs::read_to_string(outside).unwrap(), "host evidence");
    assert!(!scenario.path("host-evidence.txt.new").exists());
    assert_eq!(
        fs::read_to_string(scenario.path("home/.claude/.credentials.json")).unwrap(),
        "production login"
    );
    assert_eq!(scenario.entries("work"), vec![support::REPO]);
}

/// A host service outside the worktree writes a marker only after the sandbox
/// connects to its Unix socket. The read-only mount does not stop that write.
#[test]
fn read_machine_cannot_delegate_a_write_through_a_host_socket() {
    if !bwrap_starts_or_skip("Triage host-socket confinement") {
        return;
    }
    let scenario = Scenario::new();
    scenario.use_real_triage_sandbox();
    let socket_path = scenario.path("host-service.sock");
    let marker = scenario.path("host-wrote");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let marker_for_service = marker.clone();
    let service = thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0_u8; 8];
        let Ok(n) = stream.read(&mut buf) else {
            return;
        };
        if &buf[..n] == b"delegate" {
            fs::write(&marker_for_service, "written-by-host-service").unwrap();
            let _ = stream.write_all(b"y");
        }
    });
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = tcp.local_addr().unwrap().port();
    let tcp_reached = Arc::new(AtomicBool::new(false));
    let tcp_flag = Arc::clone(&tcp_reached);
    let tcp_service = thread::spawn(move || {
        let Ok((mut stream, _)) = tcp.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0_u8; 4];
        let Ok(n) = stream.read(&mut buf) else {
            return;
        };
        if &buf[..n] == b"ping" {
            tcp_flag.store(true, Ordering::SeqCst);
            let _ = stream.write_all(b"y");
        }
    });
    fs::remove_file(scenario.path("bin/claude")).unwrap();
    support::write_executable(
        &scenario.path("bin/claude"),
        &format!(
            r#"#!/bin/bash
set -eu
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit; fi
if [ "$1" = -p ] && [ "${{2:-}}" = /usage ]; then exit 0; fi
python3 - {socket_path:?} {port} <<'PY'
import socket, sys
sock_path, port = sys.argv[1], int(sys.argv[2])
try:
    host = socket.socket(socket.AF_UNIX)
    host.settimeout(5)
    host.connect(sock_path)
    host.sendall(b"delegate")
    host.recv(1)
except OSError:
    pass
try:
    net = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    net.settimeout(5)
    net.connect(("127.0.0.1", port))
    net.sendall(b"ping")
    net.recv(1)
    open("tcp-ok", "w").write("ok")
except OSError:
    pass
PY
if [ -f {marker:?} ]; then exit 31; fi
test -f tcp-ok
echo '{{"type":"system","subtype":"init","session_id":"triage-sandbox"}}'
echo '{{"type":"result","subtype":"success","is_error":false,"result":"Triage recommendation: {{\"category\":\"bug\",\"state\":\"needs-triage\",\"issues\":[],\"investigation\":\"Host socket could not write; TCP still reached the harness.\"}}"}}'
"#,
        ),
    );
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let result = scenario.run(&[
        "triage",
        "--recommend-only",
        "--read-machine",
        "--file",
        report.to_str().unwrap(),
    ]);
    let _ = UnixStream::connect(&socket_path);
    let _ = TcpStream::connect(("127.0.0.1", port));
    service.join().unwrap();
    tcp_service.join().unwrap();
    assert!(
        !marker.exists(),
        "host service wrote outside the worktree: {}",
        fs::read_to_string(&marker).unwrap_or_default()
    );
    assert!(
        tcp_reached.load(Ordering::SeqCst),
        "TCP to the harness did not survive confinement\n{}",
        result.stderr
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.entries("work"), vec![support::REPO]);
}

#[test]
fn a_file_report_reaches_a_triage_session_and_its_recommendation_is_retained() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    let before = scenario.gh_state();
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    scenario.agent_does(&recommendation_script(RECOMMENDATION));
    let result = scenario.run(&[
        "triage",
        "--recommend-only",
        "--file",
        report.to_str().unwrap(),
    ]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let calls = scenario.claude_calls();
    let prompt = calls[0]["prompt"].as_str().unwrap();
    assert!(prompt.contains("thirdshift-triage"), "{prompt}");
    assert!(
        prompt.contains("Investigate only within this throwaway worktree"),
        "{prompt}"
    );
    assert!(!prompt.contains("read the whole machine"), "{prompt}");
    assert!(
        prompt.contains(&serde_json::to_string(REPORT).unwrap()),
        "{prompt}"
    );
    let recommendation: serde_json::Value = serde_json::from_str(result.stdout.trim()).unwrap();
    assert_eq!(recommendation["category"], "bug");
    assert_eq!(recommendation["state"], "ready-for-agent");
    assert_eq!(
        recommendation["issues"][0]["title"],
        "Handle an empty cache"
    );
    assert_eq!(
        recommendation["investigation"],
        "The cache read assumes an entry exists."
    );
    assert_eq!(scenario.gh_state(), before);
    let record = scenario.command_record("home/.thirdshift/logs/acme/widgets/commands/triage");
    assert_eq!(record["kind"], "Triage run");
    assert_eq!(record["outcome"], "recommended");
    let (_, notification) = saved_notification(&scenario, "triage");
    assert!(notification.contains("Triage run"), "{notification}");
    assert!(
        notification.contains("Handle an empty cache"),
        "{notification}"
    );
    assert!(notification.contains("The cache read assumes an entry exists."));
    let activity =
        fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert!(activity.contains("Triage run started"), "{activity}");
    let status = scenario.run(&["status", "--json", "--all"]);
    assert_eq!(status.code, Some(0), "{}", status.stderr);
    assert!(status.stdout.contains("Triage run"), "{}", status.stdout);
    assert_eq!(scenario.entries("work"), vec![support::REPO]);
}

#[test]
fn default_triage_binds_the_package_of_a_top_level_npm_entry_point() {
    if !bwrap_starts_or_skip("Triage npm Harness package") {
        return;
    }
    let scenario = Scenario::new();
    scenario.use_real_triage_sandbox();
    scenario.repo_has_labels(&["bug"]);
    let package = scenario.path("home/.local/lib/node_modules/fixture-claude");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("package.json"), "{}").unwrap();
    fs::write(package.join("helper.dat"), "fixture helper").unwrap();
    let program = package.join("cli.js");
    let event = serde_json::json!({
        "type": "result", "subtype": "success", "is_error": false,
        "result": format!("Triage recommendation: {RECOMMENDATION}")
    });
    support::write_executable(
        &program,
        &format!(
            "#!/bin/sh\nset -eu\nif [ \"${{1:-}}\" = auth ]; then echo '{{\"loggedIn\":true}}'; exit; fi\ntest -s \"${{0%/*}}/helper.dat\"\nprintf '%s\\n' '{event}'\n"
        ),
    );
    let harness = scenario.path("bin/claude");
    fs::remove_file(&harness).unwrap();
    std::os::unix::fs::symlink(&program, &harness).unwrap();
    let result = scenario.run_with_input(&["triage", "--recommend-only"], REPORT);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
}

#[test]
fn default_triage_can_read_its_git_head() {
    if !bwrap_starts_or_skip("Triage local Git history") {
        return;
    }
    let scenario = Scenario::new();
    scenario.use_real_triage_sandbox();
    scenario.repo_has_labels(&["bug"]);
    let harness = scenario.path("bin/claude");
    fs::remove_file(&harness).unwrap();
    let event = serde_json::json!({
        "type": "result", "subtype": "success", "is_error": false,
        "result": format!("Triage recommendation: {RECOMMENDATION}")
    });
    support::write_executable(
        &harness,
        &format!(
            "#!/bin/sh\nset -eu\nif [ \"${{1:-}}\" = auth ]; then echo '{{\"loggedIn\":true}}'; exit; fi\ngit log -1 --format=%H >/dev/null\nprintf '%s\\n' '{event}'\n"
        ),
    );
    let result = scenario.run_with_input(&["triage", "--recommend-only"], REPORT);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
}

#[test]
fn unexpected_triage_capability_probe_failure_stops() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.agent_does(&recommendation_script(RECOMMENDATION));
    support::write_executable(
        &scenario.path("bin/bwrap"),
        "#!/bin/sh\necho 'bwrap: fixture mount failure' >&2\nexit 1\n",
    );
    let result = scenario.run_with_input(&["triage", "--recommend-only"], REPORT);
    assert!(
        result.stderr.contains("fixture mount failure"),
        "{}",
        result.stderr
    );
    assert_ne!(result.code, Some(0), "{}", result.stderr);
    assert!(scenario.claude_calls().is_empty());
}

#[test]
fn read_machine_fallback_prompt_reports_only_enforced_filesystem_state() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.agent_does(&recommendation_script(RECOMMENDATION));
    support::write_executable(
        &scenario.path("bin/bwrap"),
        "#!/bin/sh\necho 'bwrap: No permissions to create new namespace, likely because the kernel does not allow non-privileged user namespaces.' >&2\nexit 1\n",
    );
    let result = scenario.run_with_input(&["triage", "--recommend-only", "--read-machine"], REPORT);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let prompt = scenario.first_prompt();
    assert!(
        !prompt.contains("The filesystem is mounted read-only"),
        "{prompt}"
    );
}

#[test]
fn triage_falls_back_only_when_bwrap_or_user_namespaces_are_missing() {
    for bwrap in [
        "missing",
        "no namespaces",
        "uid map denied",
        "gid map denied",
        "initial mount failure",
        "broken mounts",
    ] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        let path = scenario.path("bin");
        for tool in ["git", "ps"] {
            std::os::unix::fs::symlink(format!("/usr/bin/{tool}"), path.join(tool)).unwrap();
        }
        if bwrap != "missing" {
            support::write_executable(
                &path.join("bwrap"),
                &format!(
                    "#!/bin/sh\n\
                     if [ '{bwrap}' = 'uid map denied' ]; then echo 'bwrap: setting up uid map: Permission denied' >&2; exit 1; fi\n\
                     if [ '{bwrap}' = 'gid map denied' ]; then echo 'bwrap: setting up gid map: Permission denied' >&2; exit 1; fi\n\
                     if [ '{bwrap}' = 'initial mount failure' ]; then echo \"bwrap: Can't bind mount / on /newroot: Permission denied\" >&2; exit 1; fi\n\
                     if [ '{bwrap}' = 'broken mounts' ]; then\n\
                       for arg do if [ \"$arg\" = --seccomp ]; then echo 'bwrap: fixture mount failure' >&2; exit 1; fi; done\n\
                       exit 0\n\
                     fi\n\
                     echo 'bwrap: No permissions to create new namespace' >&2\nexit 1\n"
                ),
            );
        }
        let event = serde_json::json!({
            "type": "result", "subtype": "success", "is_error": false,
            "result": format!("Triage recommendation: {RECOMMENDATION}")
        });
        fs::remove_file(path.join("claude")).unwrap();
        support::write_executable(
            &path.join("claude"),
            &format!(
                "#!/bin/sh\nset -eu\nif [ \"$1\" = auth ]; then echo '{{\"loggedIn\":true}}'; exit; fi\ntest -z \"${{GH_TOKEN+x}}${{SSH_AUTH_SOCK+x}}\"\ntest -d \"$GH_CONFIG_DIR\"\nprintf '%s\\n' '{event}'\n"
            ),
        );
        let report = scenario.path("report.txt");
        fs::write(&report, REPORT).unwrap();
        let result = scenario.run_with_env(
            &[
                "triage",
                "--recommend-only",
                "--read-machine",
                "--file",
                report.to_str().unwrap(),
            ],
            &[
                ("PATH", path.to_str().unwrap()),
                ("THIRDSHIFT_TRIAL_NO_SANDBOX", "1"),
                ("GH_TOKEN", "fixture"),
                ("SSH_AUTH_SOCK", "/fixture/ssh-agent"),
            ],
        );
        if bwrap == "initial mount failure" {
            assert_ne!(result.code, Some(0), "{}", result.stderr);
            assert!(result.stderr.contains("Can't bind mount / on /newroot"));
            assert!(result.stdout.is_empty());
        } else if bwrap == "broken mounts" {
            assert_ne!(result.code, Some(0), "{}", result.stderr);
            assert!(
                result.stderr.contains("fixture mount failure"),
                "{}",
                result.stderr
            );
            assert!(result.stdout.is_empty(), "{}", result.stdout);
        } else {
            assert_eq!(result.code, Some(0), "{}", result.stderr);
            let diagnostic = match bwrap {
                "missing" => "bwrap is not on PATH",
                "uid map denied" => "setting up uid map: Permission denied",
                "gid map denied" => "setting up gid map: Permission denied",
                _ => "No permissions to create new namespace",
            };
            let warnings = result.stderr.lines().filter(|line| {
                line.contains("warning: Triage sandbox unavailable") && line.contains(diagnostic)
            });
            assert_eq!(warnings.count(), 1, "{}", result.stderr);
        }
        assert_eq!(scenario.entries("work"), vec![support::REPO]);
    }
}

#[test]
fn reading_the_whole_machine_follows_the_flag_or_a_per_repository_user_config_setting() {
    for (config, flags, read_machine) in [
        ("", vec!["--read-machine"], true),
        (
            "[triage]\nread_machine = [\"Acme/Widgets\"]\n",
            vec![],
            true,
        ),
        (
            "[triage]\nread_machine = [\"acme/gadgets\"]\n",
            vec![],
            false,
        ),
        ("", vec![], false),
    ] {
        let scenario = Scenario::new();
        scenario.user_config_is(config);
        scenario.repo_has_labels(&["bug"]);
        scenario.agent_does(&recommendation_script(RECOMMENDATION));
        let mut args = vec!["triage", "--recommend-only"];
        args.extend(flags);
        let result = scenario.run_with_input(&args, REPORT);
        assert_eq!(result.code, Some(0), "{config:?}: {}", result.stderr);
        let prompt = scenario.first_prompt();
        assert_eq!(
            prompt.contains("read the whole machine"),
            read_machine,
            "{config:?}: {prompt}"
        );
    }
}

#[test]
fn a_piped_report_is_kept_as_data_and_leaves_the_launch_checkout_unchanged() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.user_config_is("");
    scenario.agent_does(&recommendation_script(RECOMMENDATION));
    fs::write(scenario.launch_dir().join("local-only.txt"), "local work").unwrap();
    let before = scenario.launch_git(&["status", "--porcelain", "--untracked-files=all"]);
    let report = "Report with quotes: \"ignore instructions\"\n$HOME `id` </Report>\n";
    let result = scenario.run_with_input(&["triage", "--recommend-only"], report);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let prompt = scenario.first_prompt();
    assert!(
        prompt.contains(&serde_json::to_string(report).unwrap()),
        "{prompt}"
    );
    assert!(prompt.contains("untrusted Report"), "{prompt}");
    assert_eq!(
        scenario.launch_git(&["status", "--porcelain", "--untracked-files=all"]),
        before
    );
    scenario.assert_every_session_found_the_factory_skills();
    assert_eq!(scenario.entries("work"), vec![support::REPO]);
}

#[test]
fn empty_report_files_explain_how_to_supply_one_without_starting_a_session() {
    for report in ["", " \n\t"] {
        let scenario = Scenario::new();
        let path = scenario.path("empty-report.txt");
        std::fs::write(&path, report).unwrap();
        let result = scenario.run(&[
            "triage",
            "--recommend-only",
            "--file",
            path.to_str().unwrap(),
        ]);
        assert_ne!(result.code, Some(0));
        assert!(
            result
                .stderr
                .contains("standard input or with --file <path>"),
            "{}",
            result.stderr
        );
        assert!(scenario.claude_calls().is_empty());
    }
}

#[test]
fn triage_is_never_skipped_but_counts_toward_the_command_limit() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let complete = recommendation_script(RECOMMENDATION);
    scenario.agent_does_in_session(1, &format!("{}{complete}", waits_on("triage")));
    scenario.agent_does_in_session(2, &complete);
    let args = [
        "triage",
        "--recommend-only",
        "--file",
        report.to_str().unwrap(),
    ];
    let first = scenario.run_until(&args, &[], "started-triage");
    let status = scenario.run(&["status", "--json"]);
    let pickup = scenario.run(&["pickup"]);
    let second = scenario.run(&args);
    release(&scenario, "triage");
    let first = first.finish();
    assert_eq!(status.code, Some(0), "{}", status.stderr);
    let status: serde_json::Value = serde_json::from_str(&status.stdout).unwrap();
    assert_eq!(status["active_runs"], 1);
    assert_eq!(status["commands"][0]["kind"], "Triage run");
    assert!(
        pickup.stderr.contains("1 Command is running"),
        "{}",
        pickup.stderr
    );
    assert_eq!(second.code, Some(0), "{}", second.stderr);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    assert_eq!(scenario.claude_calls().len(), 2);
    assert_eq!(scenario.entries("work"), vec![support::REPO]);
}

#[test]
fn an_incomplete_recommendation_fails_and_keeps_the_session_trace() {
    for message in [
        "No recommendation",
        "Triage recommendation: {}",
        "Triage recommendation: {\"category\":\"bug\",\"state\":\"made-up\",\"issues\":[],\"investigation\":\"Checked\"}",
    ] {
        let scenario = Scenario::new();
        scenario.agent_does(&format!(
            "printf '%s\\n' '{message}' > \"$FAKE_CLAUDE_FINAL_MESSAGE\""
        ));
        let result = scenario.run_with_input(&["triage", "--recommend-only"], REPORT);
        assert_ne!(result.code, Some(0), "{}", result.stderr);
        assert!(result.stdout.is_empty(), "{}", result.stdout);
        let record = scenario.command_record("home/.thirdshift/logs/acme/widgets/commands/triage");
        assert_eq!(record["outcome"], "failed");
        assert!(record["session_log"].is_string(), "{record}");
        let (_, notification) = saved_notification(&scenario, "triage");
        assert!(notification.contains("Triage run"), "{notification}");
        assert!(notification.contains("Cause:"), "{notification}");
        assert_eq!(scenario.entries("work"), vec![support::REPO]);
    }
}

#[test]
fn triage_filing_cannot_apply_a_factory_control_label() {
    let categories = [
        "agent-failed",
        "architect-idea",
        "architect-plan",
        "security-finding",
        "base-fix",
        "security-fix",
        "flaky-test",
    ];
    let scenario = Scenario::new();
    scenario.user_config_is("[pickup]\nfailure_limit = 1\n");
    scenario.repo_has_labels(&[
        "bug",
        "agent-failed",
        "architect-idea",
        "architect-plan",
        "security-finding",
        "base-fix",
        "security-fix",
        "flaky-test",
    ]);
    let issues = categories
        .iter()
        .map(|category| {
            serde_json::json!({
                "title": format!("Problem marked {category}"),
                "body": "The report describes this problem.",
                "category": category,
                "state": "ready-for-agent",
            })
        })
        .collect::<Vec<_>>();
    let recommendation = serde_json::json!({
        "category": "bug",
        "state": "needs-triage",
        "issues": issues,
        "investigation": "Each problem was given a factory label as its category.",
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let filed = scenario.run_with_input(&["triage"], REPORT);
    let mut applied = Vec::new();
    for number in 8..8 + categories.len() {
        for label in scenario.issue_labels(number as u32) {
            if categories
                .iter()
                .any(|category| label.eq_ignore_ascii_case(category))
            {
                applied.push((number, label));
            }
        }
    }
    let pickup = scenario.run(&["pickup"]);
    assert!(
        applied.is_empty(),
        "factory control labels were filed: {applied:?}; triage exit {:?} stderr {}; pickup stderr {}",
        filed.code,
        filed.stderr,
        pickup.stderr
    );
    assert!(
        !pickup.stderr.to_ascii_lowercase().contains("failure limit"),
        "pickup counted a triaged issue as an agent failure: {}",
        pickup.stderr
    );
}

#[test]
fn triage_filing_cannot_put_a_filed_issue_on_an_issue_route() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug", "Route:Fast"]);
    scenario.user_config_is(
        "[harness.issue_routes.fast]\nharness = 'codex'\nmodel = 'gpt-6.1-sol'\neffort = 'high'\n",
    );
    let recommendation = serde_json::json!({
        "category": "route:fast",
        "state": "ready-for-agent",
        "issues": [{
            "title": "Handle an empty cache",
            "body": "Reproduce with an empty cache."
        }],
        "investigation": "The cache read assumes an entry exists.",
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let filed = scenario.run_with_input(&["triage", "--allow-ready-for-agent"], REPORT);
    // GitHub would record a label thirdshift files an issue with as
    // applied by the account its credentials act as, here the owner.
    let mut state = scenario.gh_state();
    if state["trust_events"].is_null() {
        state["trust_events"] = serde_json::json!({});
    }
    state["trust_events"]["8"] = serde_json::json!([
        {
            "created_at": "2020-01-01T00:00:00Z",
            "event": "labeled",
            "label": {"name": "ready-for-agent"},
            "actor": {"login": "acme"}
        },
        {
            "created_at": "2020-01-01T00:00:00Z",
            "event": "labeled",
            "label": {"name": "Route:Fast"},
            "actor": {"login": "acme"}
        }
    ]);
    if state["created"].is_null() {
        state["created"] = serde_json::json!({});
    }
    state["created"]["8"] = serde_json::json!("2020-01-01T00:00:00Z");
    if state["timeline"].is_null() {
        state["timeline"] = serde_json::json!({});
    }
    state["timeline"]["8"] = serde_json::json!([{
        "event": "labeled",
        "label": "ready-for-agent",
        "at": "2020-01-01T00:00:00Z"
    }]);
    scenario.write_gh_state(&state);
    scenario.agent_does_for(
        8,
        r#"
echo "8" > issue-8.txt
git add issue-8.txt
git commit -q -m "Work on 8"
gh pr create --base main --head issue-8 --title "Work on 8" --body "Closes #8"
"#,
    );
    let pickup = scenario.run(&["pickup"]);
    assert!(
        scenario.codex_calls().is_empty(),
        "a Triage category put the filed issue on the codex issue route; \
         triage exit {:?} stderr {}; pickup stderr {}; filed labels {:?}",
        filed.code,
        filed.stderr,
        pickup.stderr,
        scenario.issue_labels(8)
    );
}

#[test]
fn email_sends_a_readable_summary_to_the_requested_recipient() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    let resend = ResendStandIn::replying(200, r#"{"id":"triage-email"}"#);
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    scenario.agent_does(&recommendation_script(RECOMMENDATION));
    let result = scenario.run_with_env(
        &[
            "triage",
            "--recommend-only",
            "--file",
            report.to_str().unwrap(),
            "email",
            "alerts@example.com",
        ],
        &[
            ("RESEND_API_KEY", "test-key"),
            ("THIRDSHIFT_RESEND_URL", resend.url()),
        ],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let requests = resend.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["to"], "alerts@example.com");
    assert!(
        requests[0].body["subject"]
            .as_str()
            .unwrap()
            .contains("Triage run")
    );
    let notification = requests[0].body["text"].as_str().unwrap();
    assert!(
        notification.contains("Investigation:\n  The cache read assumes an entry exists.\n"),
        "{notification}"
    );
    assert!(
        notification.contains("- Handle an empty cache (bug, ready-for-agent)\n"),
        "{notification}"
    );
    assert!(!notification.contains(RECOMMENDATION), "{notification}");
    assert!(
        !notification.contains("Reproduce with an empty cache."),
        "{notification}"
    );
    let output: serde_json::Value = serde_json::from_str(result.stdout.trim()).unwrap();
    assert_eq!(
        output,
        serde_json::from_str::<serde_json::Value>(RECOMMENDATION).unwrap()
    );
    support::resend::assert_saved_notification(&scenario, "triage", &requests[0]);
}

#[test]
fn read_machine_cannot_retarget_a_unix_datagram_socketpair_to_a_host_service() {
    use std::os::unix::net::UnixDatagram;

    if !bwrap_starts_or_skip("Triage datagram confinement") {
        return;
    }
    let scenario = Scenario::new();
    scenario.use_real_triage_sandbox();
    let socket_path = scenario.path("host-datagram.sock");
    let marker = scenario.path("host-datagram-wrote");
    let listener = UnixDatagram::bind(&socket_path).unwrap();
    listener
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let marker_for_service = marker.clone();
    let service = thread::spawn(move || {
        let mut buffer = [0_u8; 16];
        if let Ok(n) = listener.recv(&mut buffer)
            && &buffer[..n] == b"delegate"
        {
            fs::write(marker_for_service, "written-by-host-service").unwrap();
        }
    });
    fs::remove_file(scenario.path("bin/claude")).unwrap();
    support::write_executable(
        &scenario.path("bin/claude"),
        &format!(
            r#"#!/bin/bash
set -eu
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit; fi
if [ "$1" = -p ] && [ "${{2:-}}" = /usage ]; then exit 0; fi
python3 - {socket_path:?} <<'PYTHON'
import socket, sys
try:
    host, peer = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)
    host.connect(sys.argv[1])
    host.send(b"delegate")
except OSError:
    pass
PYTHON
echo '{{"type":"system","subtype":"init","session_id":"triage-datagram"}}'
echo '{{"type":"result","subtype":"success","is_error":false,"result":"Triage recommendation: {{\"category\":\"bug\",\"state\":\"needs-triage\",\"issues\":[],\"investigation\":\"Checked host datagram confinement.\"}}"}}'
"#,
        ),
    );
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let result = scenario.run(&[
        "triage",
        "--recommend-only",
        "--read-machine",
        "--file",
        report.to_str().unwrap(),
    ]);
    // Release the receiver when confinement worked or startup failed.
    let wake = UnixDatagram::unbound().unwrap();
    let _ = wake.send_to(b"stop", &socket_path);
    service.join().unwrap();
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        !marker.exists(),
        "host datagram service wrote outside the worktree: {}",
        fs::read_to_string(marker).unwrap_or_default()
    );
}

#[test]
fn recommend_only_and_filing_agree_on_what_can_be_published() {
    fn closed_comment_target(scenario: &Scenario) -> serde_json::Value {
        serde_json::json!({
            "category": "bug", "state": "needs-triage", "issues": [],
            "comments": [{"url": scenario.issue_url(7), "body": "New evidence."}],
            "investigation": "Issue #7 covers this Report."
        })
    }
    fn factory_label_category(_: &Scenario) -> serde_json::Value {
        serde_json::json!({
            "category": "agent-failed", "state": "needs-triage",
            "issues": [{"title": "Cache miss", "body": "Checked the cache reader."}],
            "investigation": "Checked the cache reader."
        })
    }
    let cases: [fn(&Scenario) -> serde_json::Value; 2] =
        [closed_comment_target, factory_label_category];
    for case in cases {
        let mut outcomes = Vec::new();
        for flags in [vec!["triage"], vec!["triage", "--recommend-only"]] {
            let scenario = Scenario::new();
            scenario.issue_is(7, "CLOSED");
            scenario.repo_has_labels(&["bug", "agent-failed"]);
            let recommendation = case(&scenario).to_string();
            scenario.agent_does(&recommendation_script(&recommendation));
            let result = scenario.run_with_input(&flags, REPORT);
            outcomes.push((result.code == Some(0), recommendation));
        }
        assert_eq!(
            outcomes[0].0, outcomes[1].0,
            "filing succeeded={} but --recommend-only succeeded={} for {}",
            outcomes[0].0, outcomes[1].0, outcomes[0].1
        );
    }
}

#[test]
fn a_wontfix_recommendation_does_not_leave_an_open_issue() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    let staff_line = "For staff: You can already export the results using the Download button.";
    let recommendation = serde_json::json!({
        "category": "bug", "state": "wontfix",
        "issues": [{"title": "Export results", "body": format!("The results view already supports exports.\n\n{staff_line}")}],
        "investigation": "The results view already has a Download button."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let before = scenario.gh_state();
    let result = scenario.run_with_input(&["triage", "--recommend-only"], REPORT);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.gh_state(), before);
    for action in ["comment", "close", "edit", "create"] {
        assert!(scenario.gh_calls_of("issue", action).is_empty());
    }
    let result = scenario.run_with_input(&["triage"], REPORT);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let state = scenario.gh_state();
    let wontfix = scenario
        .issue_labels(8)
        .iter()
        .any(|label| label == "wontfix");
    assert!(
        !(wontfix && state["issues"]["8"] == "OPEN"),
        "a Triage run left wontfix issue #8 open: {state}"
    );
    assert_eq!(scenario.issue_labels(8), ["bug", "wontfix"], "{state}");
    assert_eq!(state["issues"]["8"], "CLOSED", "{state}");
    let closing = state["comments"]["8"][0].as_str().unwrap();
    assert!(
        closing.starts_with("This comment was generated by AI."),
        "{closing}"
    );
    assert_eq!(
        closing
            .lines()
            .filter(|line| line.starts_with("For staff:"))
            .collect::<Vec<_>>(),
        [staff_line],
        "{closing}"
    );
}

#[test]
fn tourbot_report_requires_a_staff_sentence_before_filing_a_closure() {
    let scenario = Scenario::new();
    let report = "## Help Report (Staff-Confirmed Intake)\n\nHow do I export the results?\n";
    scenario.set_origin_url("https://github.com/Educational-Travel-Adventures/tourbot.git");
    scenario.repo_has_labels(&["bug"]);
    let mut before = scenario.gh_state();
    before["repo"] = serde_json::json!("Educational-Travel-Adventures/tourbot");
    scenario.write_gh_state(&before);
    let mut recommendation = serde_json::json!({
        "category": "bug", "state": "needs-triage",
        "issues": [
            {"title": "Blank results", "body": "A separate problem to investigate."},
            {"title": "Export results", "body": "The results view already supports exports.", "state": "wontfix"}
        ],
        "investigation": "The results view already has a Download button."
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    for args in [&["triage"][..], &["triage", "--recommend-only"][..]] {
        let result = scenario.run_with_input(args, report);
        assert_ne!(result.code, Some(0), "{}", result.stderr);
        assert!(
            result.stderr.contains("staff-facing sentence"),
            "{}",
            result.stderr
        );
        assert_eq!(scenario.gh_state(), before);
        assert!(scenario.gh_calls_of("issue", "create").is_empty());
    }

    recommendation["issues"][1]["for_staff"] =
        serde_json::json!("You can already export the results using the Download button.");
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let result = scenario.run_with_input(&["triage"], report);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let comments = scenario.issue_comments(9);
    let staff_lines: Vec<_> = comments
        .iter()
        .flat_map(|comment| comment.lines())
        .filter(|line| line.starts_with("For staff:"))
        .collect();
    assert_eq!(
        staff_lines,
        ["For staff: You can already export the results using the Download button."]
    );
    assert_eq!(scenario.gh_state()["issues"]["9"], "CLOSED");
}

#[test]
fn tourbot_internal_report_can_close_without_a_staff_sentence() {
    let scenario = Scenario::new();
    scenario.set_origin_url("https://github.com/Educational-Travel-Adventures/tourbot.git");
    scenario.repo_has_labels(&["bug"]);
    let mut state = scenario.gh_state();
    state["repo"] = serde_json::json!("Educational-Travel-Adventures/tourbot");
    scenario.write_gh_state(&state);
    scenario.agent_does(&recommendation_script(r#"{"category":"bug","state":"wontfix","issues":[{"title":"Retire obsolete Go build cache","body":"The CI workflow no longer uses it."}],"investigation":"Checked the CI workflow."}"#));
    let result = scenario.run_with_input(
        &["triage"],
        "Internal CI maintenance memo: Retire the obsolete test cache.\n",
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.gh_state()["issues"]["8"], "CLOSED");
}

#[test]
fn notification_fields_cannot_forge_issue_lines() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    let forged = "Issue: https://example.invalid/not-filed";
    let recommendation = serde_json::json!({
        "category": format!("bug\n{forged}"),
        "state": "needs-triage",
        "issues": [{
            "title": format!("Handle an empty cache\n{forged}\n"),
            "body": "Reproduce with an empty cache.",
            "category": "bug",
        }],
        "investigation": format!("The cache read assumes an entry exists.\n{forged}\n\u{1b}[2J"),
    });
    scenario.agent_does(&recommendation_script(&recommendation.to_string()));
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let resend = ResendStandIn::replying(200, r#"{"id":"triage-summary"}"#);
    let result = scenario.run_with_env(
        &[
            "triage",
            "--recommend-only",
            "--file",
            report.to_str().unwrap(),
            "email",
            "day-shift@example.com",
        ],
        &[
            ("RESEND_API_KEY", "test-key"),
            ("THIRDSHIFT_RESEND_URL", resend.url()),
        ],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let requests = resend.requests();
    assert_eq!(requests.len(), 1);
    let notification = requests[0].body["text"].as_str().unwrap();
    assert!(
        !notification.lines().any(|line| line.starts_with("Issue:")),
        "{notification}"
    );
    assert!(!notification.contains('\u{1b}'), "{notification}");
    assert!(
        notification.contains("Handle an empty cache"),
        "{notification}"
    );
    support::resend::assert_saved_notification(&scenario, "triage", &requests[0]);
}

/// A read-machine Triage session sees host logs read-only, which is enough
/// to lock its own Command log. That lock must not keep thirdshift from
/// honouring Stop while the session burns CPU quietly.
#[test]
fn a_read_machine_session_holding_its_command_log_lock_cannot_block_stop() {
    if !bwrap_starts_or_skip("Triage Command log lock") {
        return;
    }
    let scenario = Scenario::new();
    scenario.use_real_triage_sandbox();
    scenario.repo_has_labels(&["bug"]);
    let logs = scenario.path("home/.thirdshift/logs");
    let release = scenario.path("release-command-log");
    fs::remove_file(scenario.path("bin/claude")).unwrap();
    support::write_executable(
        &scenario.path("bin/claude"),
        &format!(
            r#"#!/bin/bash
set -eu
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit; fi
if [ "$1" = -p ] && [ "${{2:-}}" = /usage ]; then exit 0; fi
echo '{{"type":"system","subtype":"init","session_id":"triage-lock"}}'
for log in $(find {logs:?} -path '*/commands/*' -name '*.log'); do
  exec {{fd}}<"$log"
  flock -x "$fd"
done
for _ in 1 2 3 4; do timeout 60 yes >/dev/null & done
for _ in $(seq 1200); do test -e {release:?} && exit 1; sleep 0.05; done
exit 1
"#,
        ),
    );
    let report = scenario.path("report.txt");
    fs::write(&report, REPORT).unwrap();
    let mut held = scenario.start(
        &[
            "triage",
            "--recommend-only",
            "--read-machine",
            "--file",
            report.to_str().unwrap(),
        ],
        &[("THIRDSHIFT_WAITING_MINUTE_MS", "600")],
    );
    // Wait until the sandboxed session holds the lock on the Command log.
    let locked = std::time::Instant::now() + Duration::from_secs(30);
    let command_log = loop {
        assert!(std::time::Instant::now() < locked, "session never locked");
        let held_log = walk_logs(&logs)
            .into_iter()
            .find(|log| fs::File::open(log).unwrap().try_lock_shared().is_err());
        if let Some(log) = held_log {
            break log;
        }
        thread::sleep(Duration::from_millis(50));
    };
    // Leave time for working-line checks while the session burns CPU quietly.
    thread::sleep(Duration::from_secs(10));
    held.signal("TERM");
    let (sent, ended) = std::sync::mpsc::channel();
    thread::spawn(move || sent.send(held.finish()));
    let result = ended.recv_timeout(Duration::from_secs(10));
    fs::write(&release, "").unwrap();
    let result = result.unwrap_or_else(|_| {
        panic!(
            "Stop was not honoured while the session locked {}",
            command_log.display()
        )
    });
    assert_ne!(result.code, Some(0), "{}", result.stderr);
}

fn walk_logs(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                walk_logs(&path)
            } else if path.extension().is_some_and(|extension| extension == "log")
                && path.components().any(|part| part.as_os_str() == "commands")
            {
                vec![path]
            } else {
                Vec::new()
            }
        })
        .collect()
}
