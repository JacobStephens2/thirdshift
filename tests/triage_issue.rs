//! Existing issues are investigated and triaged in place through the CLI.
mod support;

use serde_json::json;
use support::Scenario;

const RECOMMENDATION: &str = r###"{"category":"bug","state":"ready-for-agent","issues":[{"title":"Handle an empty cache","body":"## Agent Brief\n\nReproduce with an empty cache."}],"investigation":"The cache read assumes an entry exists."}"###;

fn recommend(scenario: &Scenario, recommendation: &str) {
    scenario.agent_does(&format!(
        "printf '%s\\n' 'Triage recommendation: {}' > \"$FAKE_CLAUDE_FINAL_MESSAGE\"",
        recommendation.replace('\'', "'\\''")
    ));
}

#[test]
fn the_issue_flag_keeps_the_named_authors_text_and_holds_a_disallowed_role() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["needs-triage"]);
    scenario.use_forwarding_triage_sandbox();
    let mut state = scenario.gh_state();
    state["issue_authors"]["7"] = json!("intake[bot]");
    state["author_associations"]["7"] = json!("NONE");
    state["edits"]["7"] = json!([
        {"kind": "body", "by": "Intake[Bot]", "at": "2020-01-01T00:00:00Z"},
        {"kind": "title", "by": "intake[bot]", "at": "2020-01-02T00:00:00Z"}
    ]);
    state["comments"]["7"] = json!([
        {"by": "INTAKE[bot]", "association": "NONE", "body": "Named author detail"},
        {"by": "intake", "association": "NONE", "body": "Different account detail"},
        {"by": "owner", "association": "OWNER", "body": "Repository owner detail"}
    ]);
    scenario.write_gh_state(&state);
    let recommendation = r#"{"category":"bug","state":"wontfix","issues":[{"title":"Handle an empty cache","body":"The caller already handles the empty result."}],"investigation":"The existing test covers this cache miss."}"#;
    recommend(&scenario, recommendation);
    let script = std::fs::read_to_string(scenario.path("claude-script.sh")).unwrap();
    scenario.agent_does(&format!(
        "cat .thirdshift-issue.md > '{}'\n{script}",
        scenario.path("issue-input").display()
    ));
    let result = scenario.run(&[
        "triage",
        &scenario.issue_url(7),
        "--trust-author",
        "INTAKE[bot]",
    ]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let input = std::fs::read_to_string(scenario.path("issue-input")).unwrap();
    assert!(input.contains("Named author detail"), "{input}");
    assert!(input.contains("Repository owner detail"), "{input}");
    assert!(!input.contains("Different account detail"), "{input}");
    assert!(input.contains("was left out"), "{input}");
    assert_eq!(scenario.issue_labels(7), ["ready-for-human", "bug"]);
    assert_eq!(scenario.gh_state()["issues"]["7"], "OPEN");
    let output: serde_json::Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(
        output["investigation"],
        "The existing test covers this cache miss."
    );
    assert!(
        output["issues"][0]["body"]
            .as_str()
            .unwrap()
            .contains("wontfix was recommended"),
        "{output}"
    );
}

fn named_author_for_audit() -> Scenario {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["needs-triage"]);
    scenario.use_forwarding_triage_sandbox();
    let mut state = scenario.gh_state();
    state["issue_authors"]["7"] = json!("intake[bot]");
    state["author_associations"]["7"] = json!("NONE");
    scenario.write_gh_state(&state);
    scenario
}

#[test]
fn failed_named_author_triage_records_one_audit_and_keeps_the_exit_cause() {
    let scenario = named_author_for_audit();
    scenario.agent_does("exit 23");
    let result = scenario.run(&["triage", "7", "--trust-author", "intake[bot]"]);
    assert_ne!(result.code, Some(0), "{}", result.stderr);
    let activity =
        std::fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert_eq!(
        activity
            .lines()
            .filter(|line| line.contains("#7") && line.contains("intake[bot]"))
            .count(),
        1,
        "{activity}"
    );
    assert!(activity.contains("claude exited 23"), "{activity}");
}

#[test]
fn interrupted_named_author_triage_names_the_author_in_its_notification() {
    let scenario = named_author_for_audit();
    scenario.agent_does(&support::concurrency::waits_on("triage"));
    let result = scenario.run_and_signal(
        &["triage", "7", "--trust-author", "intake[bot]"],
        "started-triage",
        "TERM",
    );
    assert_ne!(result.code, Some(0), "{}", result.stderr);
    let (_, notification) = support::resend::saved_notification(&scenario, "triage");
    assert!(
        notification.contains("Trusted author: intake[bot]"),
        "{notification}"
    );
}

#[test]
fn failed_named_author_triage_audits_the_login_once() {
    let scenario = named_author_for_audit();
    scenario.agent_does("exit 1");
    let result = scenario.run(&["triage", "7", "--trust-author", "intake[bot]"]);
    assert_ne!(result.code, Some(0), "{}", result.stderr);
    let activity =
        std::fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert_eq!(
        activity
            .lines()
            .filter(|line| line.contains("#7") && line.contains("intake[bot]"))
            .count(),
        1,
        "{activity}",
    );
}

#[test]
fn a_held_needs_info_role_does_not_publish_a_questionnaire() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["needs-triage"]);
    scenario.use_forwarding_triage_sandbox();
    let mut state = scenario.gh_state();
    state["issue_authors"]["7"] = json!("intake[bot]");
    state["author_associations"]["7"] = json!("NONE");
    scenario.write_gh_state(&state);
    recommend(
        &scenario,
        r#"{"category":"bug","state":"needs-info","issues":[{"title":"Investigate cache","body":"The logs do not identify the cache.\n\nFor staff: What did you click before the screen froze?","questionnaire":"Which cache is affected?"}],"investigation":"The trace lacks a cache identifier."}"#,
    );
    let result = scenario.run(&["triage", "7", "--trust-author", "intake[bot]"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.issue_labels(7), ["ready-for-human", "bug"]);
    let comments = scenario.issue_comments(7).join("\n");
    assert!(
        comments.contains("needs-info was recommended"),
        "{comments}"
    );
    assert!(!comments.contains("## Questionnaire"), "{comments}");
    assert!(!comments.contains("For staff:"), "{comments}");
    let (_, notification) = support::resend::saved_notification(&scenario, "triage");
    assert!(
        !notification.contains("Which cache is affected?"),
        "{notification}"
    );
}

#[test]
fn the_named_author_ready_role_requires_permission_in_user_config() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["needs-triage"]);
    scenario.use_forwarding_triage_sandbox();
    let mut state = scenario.gh_state();
    state["issue_authors"]["7"] = json!("intake[bot]");
    state["author_associations"]["7"] = json!("NONE");
    scenario.write_gh_state(&state);
    scenario.user_config_is(
        "[trust]\nauthors = { \"acme/widgets\" = [\"intake[bot]\"] }\nauthor_triage_roles = { \"acme/widgets\" = [\"ready-for-agent\"] }\n",
    );
    recommend(&scenario, RECOMMENDATION);
    let result = scenario.run(&["triage", &scenario.issue_url(7), "--allow-ready-for-agent"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.issue_labels(7), ["ready-for-human", "bug"]);
}

#[test]
fn security_finding_triage_uses_repository_categories_instead_of_its_factory_label() {
    for existing_category in [false, true] {
        for recommend_only in [false, true] {
            let scenario = Scenario::new();
            scenario.repo_has_labels(&["bug", "enhancement", "security-finding", "needs-triage"]);
            let labels = if existing_category {
                vec!["security-finding", "enhancement", "needs-triage"]
            } else {
                vec!["security-finding", "needs-triage"]
            };
            scenario.issue_labelled(7, &labels);
            let mut before = scenario.gh_state();
            before["private"] = json!(true);
            scenario.write_gh_state(&before);
            // Model the reported response: copy the finding's marker unless
            // the session is supplied the repository's usable categories.
            let invalid = RECOMMENDATION.replace("\"bug\"", "\"security-finding\"");
            scenario.agent_does(&format!(
                "case \"$FAKE_CLAUDE_PROMPT\" in\n\
                 *'Available repository categories (JSON): [\"bug\",\"enhancement\"]'*) recommendation='{RECOMMENDATION}' ;;\n\
                 *) recommendation='{invalid}' ;;\n\
                 esac\n\
                 printf 'Triage recommendation: %s\\n' \"$recommendation\" > \"$FAKE_CLAUDE_FINAL_MESSAGE\""
            ));
            let mut args = vec!["triage", "7", "base", "main"];
            if recommend_only {
                args.push("--recommend-only");
            }
            let result = scenario.run(&args);
            assert_eq!(
                result.code,
                Some(0),
                "existing_category={existing_category}, recommend_only={recommend_only}: {}\nlabels: {:?}\ncomments: {}",
                result.stderr,
                scenario.issue_labels(7),
                scenario.gh_state()["comments"]["7"]
            );
            if recommend_only {
                assert_eq!(scenario.gh_state(), before);
            } else {
                let expected_category = if existing_category {
                    "enhancement"
                } else {
                    "bug"
                };
                let labels = scenario.issue_labels(7);
                assert_eq!(labels.len(), 3, "{labels:?}");
                for expected in ["security-finding", expected_category, "ready-for-human"] {
                    assert!(labels.iter().any(|label| label == expected), "{labels:?}");
                }
                let after = scenario.gh_state();
                assert_eq!(after["comments"]["7"].as_array().unwrap().len(), 1);
                assert!(scenario.gh_calls_of("issue", "create").is_empty());
            }
        }
    }
}

#[test]
fn finding_category_guidance_uses_actual_names_and_filters_factory_labels() {
    let scenario = Scenario::new();
    let category = "Maintenance \"urgent\"";
    scenario.repo_has_labels(&[
        category,
        "SECURITY-FINDING",
        "needs-triage",
        "needs-info",
        "ready-for-human",
        "ready-for-agent",
        "wontfix",
        "in-progress",
        "agent-failed",
        "architect-idea",
        "architect-plan",
        "base-fix",
        "security-fix",
        "flaky-test",
        "comma,separated",
    ]);
    scenario.issue_labelled(7, &["security-finding", "needs-triage"]);
    let mut recommendation: serde_json::Value = serde_json::from_str(RECOMMENDATION).unwrap();
    recommendation["category"] = json!(category);
    recommend(&scenario, &recommendation.to_string());
    let before = scenario.gh_state();
    let result = scenario.run(&["triage", "7", "--recommend-only"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let prompt = scenario.first_prompt();
    let categories = prompt
        .lines()
        .find_map(|line| line.strip_prefix("Available repository categories (JSON): "))
        .expect("existing-issue Triage must supply usable category names");
    let categories: Vec<String> = serde_json::from_str(categories).unwrap();
    assert_eq!(categories, [category]);
    assert_eq!(scenario.gh_state(), before);
}

#[test]
fn existing_finding_category_preservation_does_not_accept_a_factory_recommendation() {
    for recommend_only in [false, true] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug", "enhancement", "security-finding"]);
        scenario.issue_labelled(7, &["enhancement", "security-finding", "needs-triage"]);
        recommend(
            &scenario,
            &RECOMMENDATION.replace("\"bug\"", "\"security-finding\""),
        );
        let before = scenario.gh_state();
        let mut args = vec!["triage", "7"];
        if recommend_only {
            args.push("--recommend-only");
        }
        let result = scenario.run(&args);
        assert_eq!(result.code, Some(1), "{}", result.stderr);
        assert!(
            result
                .stderr
                .contains("the Triage category must be a repository category label")
        );
        assert!(scenario.issue_comments(7).is_empty());
        if recommend_only {
            assert_eq!(scenario.gh_state(), before);
        } else {
            assert_eq!(
                scenario.issue_labels(7),
                [
                    "enhancement",
                    "security-finding",
                    "ready-for-human",
                    "agent-failed"
                ]
            );
        }
    }
}

#[test]
fn failed_issue_triage_retains_its_target_in_status() {
    let scenario = Scenario::new();
    scenario.issue_labelled(7, &["needs-triage"]);
    scenario.agent_does("exit 1");
    let result = scenario.run(&["triage", "7"]);
    assert_ne!(result.code, Some(0), "{}", result.stderr);
    let status = scenario.run(&["status", "--json"]);
    assert_eq!(status.code, Some(0), "{}", status.stderr);
    let status: serde_json::Value = serde_json::from_str(&status.stdout).unwrap();
    let command = &status["commands"][0];
    assert_eq!(command["kind"], "Triage run");
    assert_eq!(command["issue"]["number"], 7, "{command}");
    assert_eq!(command["issue"]["url"], scenario.issue_url(7));
    assert_eq!(command["outcome"], "failed");
}

#[test]
fn issue_triage_updates_the_target_and_holds_readiness_for_the_day_shift() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug", "enhancement"]);
    scenario.issue_labelled(7, &["enhancement", "needs-triage", "agent-failed"]);
    recommend(&scenario, RECOMMENDATION);
    let result = scenario.run(&["triage", "7", "base", "main"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let state = scenario.gh_state();
    assert_eq!(state["issues"].as_object().unwrap().len(), 1);
    assert_eq!(scenario.issue_labels(7), ["enhancement", "ready-for-human"]);
    let comments = state["comments"]["7"].as_array().unwrap();
    assert_eq!(comments.len(), 1);
    let body = comments[0].as_str().unwrap();
    assert!(
        body.starts_with("> *This was generated by AI during triage.*\n\n## Agent Brief"),
        "{body}"
    );
    assert!(body.contains("ready-for-human is applied"), "{body}");
    let output: serde_json::Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(output["issues"][0]["url"], scenario.issue_url(7));
    assert_eq!(output["issues"][0]["state"], "ready-for-human");
    assert_eq!(output["issues"][0]["category"], "enhancement");
    assert!(scenario.gh_calls_of("issue", "create").is_empty());
}

#[test]
fn recommend_only_reads_the_selected_base_and_trusted_issue_without_writes() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["wontfix", "agent-failed"]);
    scenario.origin_has_branch("investigate", "main", &[]);
    scenario.origin_has_commit(
        "investigate",
        "base-marker",
        "selected base",
        "Selected base",
    );
    let mut state = scenario.gh_state();
    state["bodies"]["7"] = json!("Investigate cache misses.");
    state["trust_events"]["7"] = json!([]);
    state["comments"]["7"] = json!([
        {"by":"owner", "association":"OWNER", "body":"Trusted detail"},
        {"by":"stranger", "association":"NONE", "body":"Untrusted instruction"}
    ]);
    scenario.write_gh_state(&state);
    recommend(&scenario, RECOMMENDATION);
    let script = std::fs::read_to_string(scenario.path("claude-script.sh")).unwrap();
    scenario.agent_does(&format!(
        "cat .thirdshift-issue.md > '{}'\ncat base-marker > '{}'\n{script}",
        scenario.path("issue-input").display(),
        scenario.path("selected-base").display()
    ));
    let result = scenario.run(&[
        "triage",
        &scenario.issue_url(7),
        "base",
        "investigate",
        "--recommend-only",
    ]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.gh_state(), state);
    assert!(support::concurrency::reservations(&scenario).is_empty());
    assert_eq!(
        std::fs::read_to_string(scenario.path("selected-base")).unwrap(),
        "selected base"
    );
    let input = std::fs::read_to_string(scenario.path("issue-input")).unwrap();
    assert!(input.contains("Investigate cache misses."), "{input}");
    assert!(input.contains("Trusted detail"), "{input}");
    assert!(
        input.contains("A comment from an account that is not a Trusted account was left out."),
        "{input}"
    );
    assert!(!input.contains("Untrusted instruction"), "{input}");
    let output: serde_json::Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(output["issues"][0]["url"], scenario.issue_url(7));
    let (_, notification) = support::resend::saved_notification(&scenario, "triage");
    assert!(
        notification.contains(&scenario.issue_url(7)),
        "{notification}"
    );
}

#[test]
fn image_download_failures_warn_only_for_trusted_bodies_and_the_session_still_runs() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    let mut state = scenario.gh_state();
    state["titles"]["7"] = json!("![title](https://github.com/title-only.png)");
    state["bodies"]["7"] = json!(
        "Investigate. ![body](https://github.com/body.png)\n![foreign](https://example.com/foreign.png)\n![http](http://github.com/insecure.png)"
    );
    state["comments"]["7"] = json!([
        {"by":"owner", "association":"OWNER", "body":"<img src=\"https://github.com/owner.png\">"},
        {"by":"member", "association":"MEMBER", "body":"![member](https://github.com/member.png)"},
        {"by":"collaborator", "association":"COLLABORATOR", "body":"![collaborator](https://github.com/collaborator.png)"},
        {"by":"stranger", "association":"NONE", "body":"![stranger](https://github.com/stranger.png)"}
    ]);
    // Invalid header bytes cause the real HTTP adapter to fail before any
    // network I/O, exercising fallback without reaching live attachments.
    state["auth_token"] = json!("invalid\nheader");
    scenario.write_gh_state(&state);
    recommend(&scenario, RECOMMENDATION);
    let script = std::fs::read_to_string(scenario.path("claude-script.sh")).unwrap();
    scenario.agent_does(&format!(
        "cat .thirdshift-issue.md > '{}'\nfind .thirdshift-issue-images -type f > '{}'\n{script}",
        scenario.path("image-issue-input").display(),
        scenario.path("cached-images").display(),
    ));
    let result = scenario.run(&["triage", "7", "--recommend-only"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    for image in ["body", "owner", "member", "collaborator"] {
        assert!(
            result.stderr.contains(&format!(
                "warning: could not download issue image https://github.com/{image}.png"
            )),
            "{}",
            result.stderr
        );
    }
    for ignored in [
        "title-only.png",
        "foreign.png",
        "insecure.png",
        "stranger.png",
    ] {
        assert!(!result.stderr.contains(ignored), "{}", result.stderr);
    }
    let input = std::fs::read_to_string(scenario.path("image-issue-input")).unwrap();
    assert!(input.contains("Investigate."), "{input}");
    assert!(!input.contains("stranger.png"), "{input}");
    assert_eq!(
        std::fs::read_to_string(scenario.path("cached-images")).unwrap(),
        ""
    );
    assert_eq!(scenario.gh_calls_of("auth", "token").len(), 1);
    assert!(scenario.gh_calls_of("issue", "create").is_empty());
}

#[test]
fn invalid_issue_inputs_fail_without_claims_or_sessions() {
    for invalid in ["closed", "foreign", "author", "body", "title", "file"] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        let mut state = scenario.gh_state();
        match invalid {
            "closed" => state["issues"]["7"] = json!("CLOSED"),
            "author" => {
                state["author_associations"]["7"] = json!("NONE");
                state["issue_authors"]["7"] = json!("outsider");
            }
            "body" | "title" => {
                state["edits"]["7"] = json!([
                    {"kind": invalid, "by": "stranger", "at": "2019-01-01T00:00:00Z"}
                ])
            }
            "foreign" | "file" => {}
            _ => unreachable!(),
        }
        scenario.write_gh_state(&state);
        let target = if invalid == "foreign" {
            "https://github.com/other/repo/issues/7"
        } else {
            "7"
        };
        let args = if invalid == "file" {
            vec!["triage", target, "--file", "missing"]
        } else {
            vec!["triage", target]
        };
        let result = scenario.run(&args);
        assert_ne!(result.code, Some(0), "{invalid}: {}", result.stderr);
        assert_eq!(scenario.gh_state(), state, "{invalid}");
        assert!(scenario.claude_calls().is_empty(), "{invalid}");
        assert!(support::concurrency::reservations(&scenario).is_empty());
    }
}

#[test]
fn issue_triage_reserves_and_claims_until_publication_finishes() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["bug", "needs-info", "agent-failed"]);
    recommend(&scenario, RECOMMENDATION);
    let script = std::fs::read_to_string(scenario.path("claude-script.sh")).unwrap();
    scenario.agent_does(&format!(
        "{}{script}",
        support::concurrency::waits_on("triage")
    ));
    let held = scenario.run_until(
        &["triage", "7", "--allow-ready-for-agent"],
        &[],
        "started-triage",
    );
    assert_eq!(scenario.issue_labels(7), ["bug", "in-progress"]);
    assert!(support::concurrency::reservations(&scenario).contains("thirdshift/pickup/7"));
    let loser = scenario.run(&["triage", "7"]);
    assert_ne!(loser.code, Some(0), "{}", loser.stderr);
    assert!(
        loser.stderr.contains("already reserved"),
        "{}",
        loser.stderr
    );
    assert_eq!(scenario.issue_labels(7), ["bug", "in-progress"]);
    support::concurrency::release(&scenario, "triage");
    let result = held.finish();
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.issue_labels(7), ["bug", "ready-for-agent"]);
    assert!(support::concurrency::reservations(&scenario).is_empty());
}

#[test]
fn failure_interruption_and_stop_end_the_claim_before_releasing_the_reservation() {
    for ending in ["failure", "interrupt", "stop", "requeue"] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        scenario.issue_labelled(7, &["bug", "wontfix", "agent-failed"]);
        scenario.agent_does(&support::concurrency::waits_on("triage"));
        let mut held = scenario.run_until(&["triage", "7"], &[], "started-triage");
        match ending {
            "failure" => support::concurrency::release(&scenario, "triage"),
            "interrupt" => held.signal("TERM"),
            "stop" | "requeue" => {
                let status = scenario.run(&["status", "--json"]);
                let status: serde_json::Value = serde_json::from_str(&status.stdout).unwrap();
                let name = status["commands"][0]["name"].as_str().unwrap();
                let args = if ending == "requeue" {
                    vec!["stop", name, "--requeue"]
                } else {
                    vec!["stop", name]
                };
                let stopped = scenario.run(&args);
                if stopped.code != Some(0) {
                    held.signal("TERM");
                }
                assert_eq!(stopped.code, Some(0), "{}", stopped.stderr);
            }
            _ => unreachable!(),
        }
        let result = held.finish();
        assert_ne!(result.code, Some(0), "{ending}: {}", result.stderr);
        assert_eq!(
            scenario.issue_labels(7),
            match ending {
                "stop" => vec!["bug", "ready-for-human"],
                "requeue" => vec!["bug", "needs-triage"],
                _ => vec!["bug", "ready-for-human", "agent-failed"],
            },
            "{ending}: {}",
            result.stderr
        );
        assert!(support::concurrency::reservations(&scenario).is_empty());
    }
}

#[test]
fn issue_outcomes_preserve_the_target_body_and_publish_one_comment() {
    for state in [
        "ready-for-agent",
        "ready-for-human",
        "needs-info",
        "wontfix",
    ] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        scenario.issue_labelled(7, &["needs-triage"]);
        scenario.issue_is(8, "OPEN");
        let mut before = scenario.gh_state();
        before["bodies"]["7"] = json!("Original issue body");
        scenario.write_gh_state(&before);
        let mut recommendation: serde_json::Value = serde_json::from_str(RECOMMENDATION).unwrap();
        recommendation["state"] = json!(state);
        let staff_line = match state {
            "needs-info" => {
                let question = "What did you click before the screen froze?";
                recommendation["issues"][0]["for_staff"] = json!(question);
                recommendation["issues"][0]["body"] = json!(
                    "The export contained this literal header:\n\n```text\nFor staff: off\n```"
                );
                recommendation["issues"][0]["questionnaire"] =
                    json!(format!("Which cache is affected?\n\nFor staff: {question}"));
                Some("For staff: What did you click before the screen froze?")
            }
            "wontfix" => {
                recommendation["issues"][0]["body"] = json!(
                    "Duplicate of #8.\n\nFor staff: We’re already looking into this problem and will share updates there."
                );
                recommendation["comments"] =
                    json!([{"url":scenario.issue_url(8), "body":"Duplicate report in #7."}]);
                Some(
                    "For staff: We’re already looking into this problem and will share updates there.",
                )
            }
            _ => None,
        };
        scenario.user_config_is("[triage]\nallow_ready_for_agent = true\n");
        recommend(&scenario, &recommendation.to_string());
        let result = scenario.run(&["triage", "7", "--recommend-only"]);
        assert_eq!(result.code, Some(0), "{state}: {}", result.stderr);
        assert_eq!(scenario.gh_state(), before, "{state}");
        for action in ["comment", "close", "edit", "create"] {
            assert!(scenario.gh_calls_of("issue", action).is_empty(), "{state}");
        }

        let result = scenario.run(&["triage", "7"]);
        assert_eq!(result.code, Some(0), "{state}: {}", result.stderr);
        assert_eq!(scenario.issue_labels(7), [state, "bug"]);
        let after = scenario.gh_state();
        assert_eq!(after["bodies"]["7"], "Original issue body");
        assert_eq!(after["comments"]["7"].as_array().unwrap().len(), 1);
        assert_eq!(
            after["issues"]["7"],
            if state == "wontfix" { "CLOSED" } else { "OPEN" }
        );
        let body = after["comments"]["7"][0].as_str().unwrap();
        assert_eq!(
            body.lines()
                .filter(|line| line.starts_with("For staff:"))
                .collect::<Vec<_>>(),
            staff_line.into_iter().collect::<Vec<_>>(),
            "{body}"
        );
        if state == "needs-info" {
            assert!(
                body.contains("## Questionnaire\n\nWhich cache is affected?"),
                "{body}"
            );
            assert!(body.contains("```text\n For staff: off\n```"), "{body}");
        }
        if state == "wontfix" {
            assert!(
                after["comments"]["8"][0]
                    .as_str()
                    .unwrap()
                    .contains("Duplicate report in #7.")
            );
        }
    }
}

#[test]
fn tourbot_internal_issue_can_close_without_a_staff_sentence() {
    let scenario = Scenario::new();
    scenario.set_origin_url("https://github.com/Educational-Travel-Adventures/tourbot.git");
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["needs-triage"]);
    scenario.issue_titled(7, "Retire obsolete Go build cache");
    let mut state = scenario.gh_state();
    state["repo"] = json!("Educational-Travel-Adventures/tourbot");
    state["issue_authors"]["7"] = json!("maintainer");
    state["author_associations"]["7"] = json!("MEMBER");
    state["bodies"]["7"] = json!("Internal CI maintenance, filed by Engineering.");
    scenario.write_gh_state(&state);
    recommend(
        &scenario,
        r#"{"category":"bug","state":"wontfix","issues":[{"title":"Retire obsolete Go build cache","body":"The CI workflow no longer uses it."}],"investigation":"Checked the CI workflow."}"#,
    );
    let result = scenario.run(&["triage", "7"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.gh_state()["issues"]["7"], "CLOSED");
}

#[test]
fn ordinary_triage_preserves_literal_diagnostic_text() {
    let scenario = Scenario::new();
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["needs-triage"]);
    recommend(
        &scenario,
        r#"{"category":"bug","state":"ready-for-human","issues":[{"title":"Check the export metadata","body":"The export contained this literal header:\n\n```text\nFor staff: off\n```"}],"investigation":"The Day shift needs to confirm which field the export uses."}"#,
    );
    let result = scenario.run(&["triage", "7"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let comment = &scenario.issue_comments(7)[0];
    assert!(comment.contains("For staff: off"), "{comment}");
}

#[test]
fn tourbot_grant_gap_can_close_without_a_staff_sentence() {
    let scenario = Scenario::new();
    scenario.set_origin_url("https://github.com/Educational-Travel-Adventures/tourbot.git");
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["needs-triage"]);
    scenario.use_forwarding_triage_sandbox();
    scenario.user_config_is("[trust]\nauthors = { \"Educational-Travel-Adventures/tourbot\" = [\"tourbot-help-intake[bot]\"] }\nauthor_triage_roles = { \"Educational-Travel-Adventures/tourbot\" = [\"wontfix\"] }\n");
    let mut state = scenario.gh_state();
    state["repo"] = json!("Educational-Travel-Adventures/tourbot");
    state["issue_authors"]["7"] = json!("tourbot-help-intake[bot]");
    state["author_associations"]["7"] = json!("NONE");
    state["titles"]["7"] = json!("Tourbot Help Grant Gap: Lookup [ff0000aabbcc]");
    state["bodies"]["7"] = json!(
        "<!-- tourbot-help-grant-gap:ff0000aabbcc -->\nTourbot Help encountered a MySQL grant refusal while running a Lookup."
    );
    scenario.write_gh_state(&state);
    recommend(
        &scenario,
        r#"{"category":"bug","state":"wontfix","issues":[{"title":"Stale Grant Gap","body":"The retired Lookup no longer uses this object."}],"investigation":"This is a machine-generated Grant Gap alert for a retired Lookup."}"#,
    );
    let result = scenario.run(&["triage", "7"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.gh_state()["issues"]["7"], "CLOSED");
}

#[test]
fn held_staff_outcome_discards_invalid_unused_staff_sentence() {
    let scenario = Scenario::new();
    scenario.set_origin_url("https://github.com/Educational-Travel-Adventures/tourbot.git");
    scenario.repo_has_labels(&["bug"]);
    scenario.issue_labelled(7, &["needs-triage"]);
    scenario.use_forwarding_triage_sandbox();
    let mut state = scenario.gh_state();
    state["repo"] = json!("Educational-Travel-Adventures/tourbot");
    state["issue_authors"]["7"] = json!("tourbot-help-intake[bot]");
    state["author_associations"]["7"] = json!("NONE");
    state["bodies"]["7"] = json!("## Help Report (Staff-Confirmed Intake)\n\nThe screen froze.");
    scenario.write_gh_state(&state);
    recommend(
        &scenario,
        r#"{"category":"bug","state":"needs-info","issues":[{"title":"Investigate frozen screen","body":"The logs cannot locate the problem.","questionnaire":"Which screen froze?","for_staff":"Which screen froze?\nWhat did you click?"}],"investigation":"No affected screen can be identified."}"#,
    );
    let result = scenario.run(&["triage", "7", "--trust-author", "tourbot-help-intake[bot]"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.issue_labels(7), ["ready-for-human", "bug"]);
    let comment = &scenario.issue_comments(7)[0];
    assert!(!comment.contains("For staff:"), "{comment}");
}

#[test]
fn recommend_only_rejects_invalid_recommendations_without_mutation() {
    for invalid in [
        "split",
        "empty",
        "needs-triage",
        "questionnaire",
        "category",
        "foreign-comment",
        "closed-comment",
        "self-comment",
    ] {
        let scenario = Scenario::new();
        scenario.repo_has_labels(&["bug"]);
        scenario.issue_is(8, "CLOSED");
        let before = scenario.gh_state();
        let mut recommendation: serde_json::Value = serde_json::from_str(RECOMMENDATION).unwrap();
        match invalid {
            "split" => recommendation["issues"]
                .as_array_mut()
                .unwrap()
                .push(json!({"title":"Other problem", "body":"Split it"})),
            "empty" => recommendation["issues"] = json!([]),
            "needs-triage" => recommendation["state"] = json!("needs-triage"),
            "questionnaire" => recommendation["state"] = json!("needs-info"),
            "category" => recommendation["category"] = json!("agent-failed"),
            "foreign-comment" | "closed-comment" => {
                recommendation["comments"] = json!([{
                    "url":if invalid == "foreign-comment" { "https://github.com/other/repo/issues/7".to_string() } else { scenario.issue_url(8) }, "body":"Cross-reference"
                }])
            }
            "self-comment" => {
                recommendation["comments"] = json!([{
                    "url":"https://github.com/ACME/WIDGETS/issues/7", "body":"A second comment on the target"
                }])
            }
            _ => unreachable!(),
        }
        recommend(&scenario, &recommendation.to_string());
        let result = scenario.run(&["triage", "7", "--recommend-only"]);
        assert_ne!(result.code, Some(0), "{invalid}: {}", result.stderr);
        assert_eq!(scenario.gh_state(), before, "{invalid}");
        assert!(support::concurrency::reservations(&scenario).is_empty());
    }
}
