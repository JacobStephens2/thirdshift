//! A safeguard refusal starts the Step again on the next untried route, the
//! same way a Harness error does, and a refusal on every route leaves the
//! issue `agent-failed`.

mod support;

use serde_json::Value;
use support::Scenario;

const OPENS_PR: &str = r#"
echo "feature" > feature.txt
git add feature.txt
git commit -q -m "Add feature"
gh pr create --base main --head issue-7 --title "Add feature" --body "Closes #7"
"#;

const ROUTES: &str = "[harness]\nroutes = [\"claude\", \"codex\"]\n";

const CLAUDE_REFUSAL: &str = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"API Error: [cyber] Private refusal evidence"}"#;

fn claude_sessions(scenario: &Scenario) -> Vec<Value> {
    scenario
        .claude_calls()
        .into_iter()
        .filter(|call| {
            call["argv"]
                .as_array()
                .is_some_and(|argv| argv.iter().any(|arg| arg == "--output-format"))
        })
        .collect()
}

fn refuse_on_claude() -> String {
    format!("printf '%s\\n' '{CLAUDE_REFUSAL}' > \"$FAKE_CLAUDE_AFTER_RESULT\"\nexit 1")
}

fn log_text(scenario: &Scenario, extension: &str, suffix: &str) -> String {
    let folder = "home/.thirdshift/logs/acme/widgets/commands/issue";
    let logs = scenario.log_files(folder, extension);
    let name = logs
        .iter()
        .find(|name| name.ends_with(suffix))
        .unwrap_or_else(|| panic!("{suffix} missing from {logs:?}"));
    std::fs::read_to_string(scenario.path(folder).join(name)).unwrap()
}

#[test]
fn a_refused_implement_session_finishes_on_the_next_route() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    scenario.agent_does(&format!(
        r#"
if [ -n "${{FAKE_CODEX_ERROR:-}}" ]; then
    {OPENS_PR}
    exit 0
fi
{refuse}
"#,
        refuse = refuse_on_claude(),
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(claude_sessions(&scenario).len(), 1, "{}", result.stderr);
    assert_eq!(scenario.codex_calls().len(), 1, "{}", result.stderr);
    assert!(
        result.stderr.contains(
            "implement: on codex · default model · default effort, routed after Claude Code's [cyber] safeguard refusal on claude"
        ),
        "{}",
        result.stderr
    );
    assert!(
        !scenario.saved_plan_usage()["harnesses"]["claude"]["cooldown"].is_object(),
        "a refusal creates no cooldown: {}",
        scenario.saved_plan_usage()
    );
    let first = log_text(&scenario, "jsonl", "-implement.logs.jsonl");
    assert!(first.contains("claude"), "{first}");
    assert!(first.contains("[cyber]"), "{first}");
    let second = log_text(&scenario, "jsonl", "-implement-route-2.logs.jsonl");
    assert!(second.contains("codex"), "{second}");
}

#[test]
fn a_session_that_commits_and_is_then_refused_keeps_its_commits() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    scenario.agent_does(&format!(
        r#"
if [ -n "${{FAKE_CODEX_ERROR:-}}" ]; then
    test -f kept.txt
    test ! -e scratch.txt
    test "$(cat kept.txt)" = kept
    {OPENS_PR}
    exit 0
fi
echo kept > kept.txt
git add kept.txt
git commit -q -m "Keep this"
echo changed >> kept.txt
echo scratch > scratch.txt
{refuse}
"#,
        refuse = refuse_on_claude(),
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario.origin_log("issue-7"),
        Some(vec![
            "Add feature".to_string(),
            "Keep this".to_string(),
            "Initial commit".to_string(),
        ])
    );
    let calls = scenario.codex_calls();
    let prompt = calls[0]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Push branch issue-7.\n"), "{prompt}");
}

#[test]
fn a_refused_review_session_finishes_on_the_next_route() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    scenario.origin_has_branch("colleague", "main", &["Colleague feature"]);
    let url = scenario.github_has_pr("colleague", "main", "OPEN");
    scenario.agent_does(&format!(
        r#"
if [ -z "${{FAKE_CODEX_ERROR:-}}" ]; then
    {refuse}
fi
printf '%s\n' 'Standards: no findings. Spec: no findings.' > "$FAKE_CLAUDE_FINAL_MESSAGE"
"#,
        refuse = refuse_on_claude(),
    ));

    let result = scenario.run(&["review", &url]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(claude_sessions(&scenario).len(), 1, "{}", result.stderr);
    assert_eq!(scenario.codex_calls().len(), 1, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("routed after Claude Code's [cyber] safeguard refusal on claude"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_refused_security_review_finishes_on_the_next_route() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    scenario.agent_does(&format!(
        r#"
if printf '%s' "$FAKE_CLAUDE_PROMPT" | grep -q 'guidance mode'; then
    if [ -z "${{FAKE_CODEX_ERROR:-}}" ]; then
        {refuse}
    fi
    report=$(printf '%s' "$FAKE_CLAUDE_PROMPT" | sed -n 's/^Private report file: `\(.*\)`\.$/\1/p')
    test -n "$report"
    printf '%s\n' '[]' > "$report"
    printf '%s\n' 'Security review: {{"unaddressed_count":0,"findings":[],"pre_existing_count":0}}' > "$FAKE_CLAUDE_FINAL_MESSAGE"
    exit 0
fi
{OPENS_PR}
"#,
        refuse = refuse_on_claude(),
    ));

    let result = scenario.run(&[&scenario.issue_url(7), "security-review"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains(
            "security-review: on codex · default model · default effort, routed after Claude Code's [cyber] safeguard refusal on claude"
        ),
        "{}",
        result.stderr
    );
    let logs = scenario.log_files("home/.thirdshift/logs/acme/widgets/commands/issue", "jsonl");
    assert!(
        logs.iter()
            .any(|name| name.contains("security-review-fallback")),
        "{logs:?}"
    );
}

#[test]
fn a_refused_repair_session_finishes_on_the_next_route() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    scenario.agent_does(&format!(
        r#"
if printf '%s' "$FAKE_CLAUDE_PROMPT" | grep -q 'CI failed on pull request'; then
    if [ -z "${{FAKE_CODEX_ERROR:-}}" ]; then
        {refuse}
    fi
    git commit --allow-empty -qm 'Repair CI'
    gh fake checks "$(git rev-parse HEAD)" '[{{"name":"test","conclusion":"success"}}]'
    exit 0
fi
{OPENS_PR}
gh fake checks "$(git rev-parse HEAD)" '[{{"name":"test","conclusion":"failure"}}]'
"#,
        refuse = refuse_on_claude(),
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("repair-1: on codex · default model · default effort, routed after Claude Code's [cyber] safeguard refusal on claude"),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.codex_calls().len(), 1, "{}", result.stderr);
}

#[test]
fn every_route_refusing_labels_agent_failed_and_blocks_pickup() {
    let scenario = Scenario::new();
    scenario.user_config_is(&format!("{ROUTES}[pickup]\nfailure_limit = 1\n"));
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.issue_labelled(9, &["ready-for-agent"]);
    scenario.agent_does(&format!(
        r#"
if [ -n "${{FAKE_CODEX_ERROR:-}}" ]; then
    printf '%s\n' 'Cybersecurity safeguard refused: Private refusal evidence' > "$FAKE_CODEX_ERROR"
    exit 1
fi
{refuse}
"#,
        refuse = refuse_on_claude(),
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert_eq!(
        scenario.issue_labels(7),
        ["agent-failed"],
        "{}",
        result.stderr
    );
    let comment = scenario.issue_comments(7).join("\n");
    // The cause is the refusal that had no route left, which is the last one.
    assert!(
        comment.contains("Codex's cybersecurity safeguard refusal"),
        "{comment}"
    );
    let command = log_text(&scenario, "log", ".log");
    assert!(
        command.contains("Claude Code's [cyber] safeguard refusal"),
        "{command}"
    );
    assert!(
        command.contains("Codex's cybersecurity safeguard refusal"),
        "{command}"
    );
    assert!(!comment.contains("Private refusal evidence"), "{comment}");
    assert!(
        !comment.contains("No other route is available after a Harness error"),
        "{comment}"
    );
    let sessions = claude_sessions(&scenario).len();
    let codex = scenario.codex_calls().len();

    let pickup = scenario.run(&["pickup"]);

    assert_eq!(pickup.code, Some(0), "{}", pickup.stderr);
    assert!(
        pickup
            .stderr
            .contains("at the Failure limit on acme/widgets: #7 is labelled agent-failed, pickup.failure_limit is 1"),
        "{}",
        pickup.stderr
    );
    assert_eq!(scenario.issue_labels(7), ["agent-failed"]);
    assert_eq!(scenario.issue_labels(9), ["ready-for-agent"]);
    assert_eq!(claude_sessions(&scenario).len(), sessions);
    assert_eq!(scenario.codex_calls().len(), codex);
}

#[test]
fn a_pinned_harness_refusal_fails_the_run_as_before() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.agent_does(&refuse_on_claude());

    let result = scenario.run(&[&scenario.issue_url(7), "harness", "claude"]);

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(scenario.codex_calls().is_empty(), "{}", result.stderr);
    assert!(!result.stderr.contains("routed after"), "{}", result.stderr);
    assert_eq!(
        scenario.issue_labels(7),
        ["ready-for-agent"],
        "{}",
        result.stderr
    );
    let comment = scenario.issue_comments(7).join("\n");
    assert!(!comment.contains("Private refusal evidence"), "{comment}");
    assert!(
        !comment.contains("Claude Code's [cyber] safeguard refusal"),
        "a pinned refusal keeps today's cause: {comment}"
    );
}

#[test]
fn a_security_finding_starts_on_the_security_route_and_a_command_choice_wins() {
    let config = "\
[harness]\n\
routes = [\"claude\", \"codex\"]\n\
[security]\n\
routes = [\"codex\", \"grok\"]\n";
    let unlabelled = Scenario::new();
    unlabelled.user_config_is(config);
    unlabelled.agent_does(OPENS_PR);
    let ordinary = unlabelled.run(&[&unlabelled.issue_url(7)]);
    assert_eq!(ordinary.code, Some(0), "{}", ordinary.stderr);
    assert_eq!(claude_sessions(&unlabelled).len(), 1, "{}", ordinary.stderr);
    assert!(unlabelled.codex_calls().is_empty(), "{}", ordinary.stderr);

    let labelled = Scenario::new();
    labelled.user_config_is(config);
    labelled.issue_labelled(7, &["security-finding"]);
    labelled.agent_does(OPENS_PR);
    let security = labelled.run(&[&labelled.issue_url(7)]);
    assert_eq!(security.code, Some(0), "{}", security.stderr);
    assert!(claude_sessions(&labelled).is_empty(), "{}", security.stderr);
    assert_eq!(labelled.codex_calls().len(), 1, "{}", security.stderr);

    let pinned = Scenario::new();
    pinned.user_config_is(config);
    pinned.issue_labelled(7, &["security-finding"]);
    pinned.agent_does(OPENS_PR);
    let chosen = pinned.run(&[&pinned.issue_url(7), "harness", "claude"]);
    assert_eq!(chosen.code, Some(0), "{}", chosen.stderr);
    assert_eq!(claude_sessions(&pinned).len(), 1, "{}", chosen.stderr);
    assert!(pinned.codex_calls().is_empty(), "{}", chosen.stderr);
}

#[test]
fn a_sole_configured_route_refusing_labels_agent_failed() {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\nroutes = [\"claude\"]\n");
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.agent_does(&refuse_on_claude());

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert_eq!(
        scenario.issue_labels(7),
        ["agent-failed"],
        "{}",
        result.stderr
    );
    let comment = scenario.issue_comments(7).join("\n");
    assert!(
        comment.contains("Claude Code's [cyber] safeguard refusal"),
        "{comment}"
    );
    assert!(!comment.contains("Private refusal evidence"), "{comment}");
}

#[test]
fn every_security_review_route_refusing_agent_fails_and_holds_self_merge() {
    let scenario = Scenario::new();
    scenario.user_config_is(
        "[harness]\nroutes = [\"claude\", \"codex\"]\n[merge]\nalways = true\n[pickup]\nfailure_limit = 1\n",
    );
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.issue_labelled(9, &["ready-for-agent"]);
    scenario.agent_does(&format!(
        r#"
if printf '%s' "$FAKE_CLAUDE_PROMPT" | grep -q 'guidance mode'; then
    if [ -n "${{FAKE_CODEX_ERROR:-}}" ]; then
        printf '%s\n' 'Cybersecurity safeguard refused: Private refusal evidence' > "$FAKE_CODEX_ERROR"
        exit 1
    fi
    {refuse}
fi
{OPENS_PR}
"#,
        refuse = refuse_on_claude(),
    ));

    let result = scenario.run(&[&scenario.issue_url(7), "security-review"]);

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result.stderr.contains("Security review refused"),
        "{}",
        result.stderr
    );
    assert!(
        !result.stderr.contains("is merged"),
        "self-merge must stay held: {}",
        result.stderr
    );
    assert_eq!(
        scenario.issue_labels(7),
        ["agent-failed"],
        "{}",
        result.stderr
    );
    let pickup = scenario.run(&["pickup"]);
    assert!(
        pickup.stderr.contains(
            "at the Failure limit on acme/widgets: #7 is labelled agent-failed, pickup.failure_limit is 1"
        ),
        "{}",
        pickup.stderr
    );
    assert_eq!(scenario.issue_labels(9), ["ready-for-agent"]);
}
