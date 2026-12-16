//! Plan usage routing: a factory Command whose Harness comes from the User
//! config's `harness.routes` starts each session Step on its first route
//! that machine-local Plan usage says can take it, and starts a Step again
//! as a fresh session on the next route when its session stops on a
//! structured Plan-usage limit or Harness error, keeping commits and discarding the rest.
//! Explicit Harness flags stay pinned.

mod support;

use serde_json::{Value, json};
use support::Scenario;

/// A future Unix time, so a recorded reset is still ahead.
const RESET: i64 = 4_000_000_000;

/// The agent commits its work and opens a PR.
const OPENS_PR: &str = r#"
echo "feature" > feature.txt
git add feature.txt
git commit -q -m "Add feature"
gh pr create --base main --head issue-7 --title "Add feature" --body "Closes #7"
"#;

/// Work begins: the agent says something before it stops.
const WORKING: &str =
    r#"echo '{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}'"#;

/// Claude Code's own structured refusal of included work.
fn claude_limit() -> String {
    json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected",
        "rateLimitType": "five_hour", "resetsAt": RESET}})
    .to_string()
}

/// Claude Code's agent sessions, without its sign-in checks.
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

/// Claude Code first, then Codex.
const ROUTES: &str = "[harness]\nroutes = [\"claude\", \"codex\"]\n";

#[test]
fn a_safeguard_refusal_on_implement_routes_to_the_next_harness() {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\nroutes = ['codex', 'grok']\n");
    scenario.agent_does(&format!(
        r#"
if [ -n "${{FAKE_CODEX_ERROR:-}}" ]; then
    printf '%s\n' 'Cybersecurity safeguard refused: Private refusal evidence' > "$FAKE_CODEX_ERROR"
    exit 1
fi
{OPENS_PR}
"#
    ));
    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        scenario
            .grok_calls()
            .iter()
            .any(|call| call["prompt"].is_string()),
        "{}",
        result.stderr
    );
    assert!(
        result
            .stderr
            .contains("routed after Codex's cybersecurity safeguard refusal on codex"),
        "{}",
        result.stderr
    );
    assert!(
        !scenario.saved_plan_usage()["harnesses"]["codex"]["cooldown"].is_object(),
        "a refusal creates no cooldown: {}",
        scenario.saved_plan_usage()
    );
}

#[test]
fn a_step_starts_on_its_first_route_below_its_reserve_ceiling() {
    let scenario = Scenario::new();
    scenario.user_config_is(&format!("{ROUTES}max_utilization = 85\n"));
    scenario.plan_usage_is(json!({"claude": {"observed_at": chrono::Utc::now().to_rfc3339(),
            "windows": [{"name": "five_hour", "used_percent": 90.0, "resets_at": "2096-10-02T07:06:40Z"}]}}),
    );
    scenario.agent_does(OPENS_PR);

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(claude_sessions(&scenario).is_empty(), "{}", result.stderr);
    assert_eq!(scenario.codex_calls().len(), 1);
    assert!(
        result
            .stderr
            .contains("routed by Plan usage: claude is at its ceiling"),
        "{}",
        result.stderr
    );
    // The Command record names what the Step ran on.
    let record = scenario.command_record("home/.thirdshift/logs/acme/widgets/commands/issue");
    let stages = record["stages"].as_array().unwrap();
    assert!(
        stages.iter().any(|stage| stage["harness"] == "codex"),
        "{record:#}"
    );
    // The pull request keeps the Command's single primary Built-with tuple.
    let state = scenario.gh_state();
    let body = state["prs"][0]["body"].as_str().unwrap();
    assert_eq!(
        body.matches("<!-- thirdshift:built-with -->").count(),
        1,
        "{body}"
    );
}

#[test]
fn a_limit_after_work_keeps_commits_discards_the_rest_and_continues_on_the_next_route() {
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
{WORKING}
echo '{limit}'
exit 1
"#,
        limit = claude_limit(),
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(claude_sessions(&scenario).len(), 1);
    assert_eq!(scenario.codex_calls().len(), 1);
    assert!(
        result
            .stderr
            .contains("implement: claude stopped at its Plan usage limit; starting the Step again as a fresh session on codex"),
        "{}",
        result.stderr
    );
    // The commit made before the limit landed, beside the next route's.
    assert_eq!(
        scenario.origin_log("issue-7"),
        Some(vec![
            "Add feature".to_string(),
            "Keep this".to_string(),
            "Initial commit".to_string(),
        ])
    );
    // The next route was given the existing Continuation prompt, unchanged.
    let prompt = scenario.codex_calls()[0]["prompt"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(prompt.contains("Push branch issue-7.\n"), "{prompt}");
    assert!(
        !prompt.contains("Push branch issue-7 and create"),
        "{prompt}"
    );
    for said in ["limit", "Plan usage", "quota", "ran out"] {
        assert!(!prompt.contains(said), "{said}: {prompt}");
    }
    // The limit is recorded for the next Step's proactive choice.
    assert!(scenario.saved_plan_usage()["harnesses"]["claude"]["cooldown"].is_object());
    let logs = scenario.log_files("home/.thirdshift/logs/acme/widgets/commands/issue", "jsonl");
    assert!(
        logs.iter()
            .any(|name| name.ends_with("-implement-route-2.logs.jsonl")),
        "{logs:?}"
    );
}

#[test]
fn a_harness_error_after_work_keeps_commits_and_continues_on_the_next_route() {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\nroutes = ['grok', 'codex']\n");
    scenario.agent_does(&format!(
        r#"
if [ -n "${{FAKE_GROK_RESULT:-}}" ]; then
    echo kept > kept.txt
    git add kept.txt
    git commit -q -m 'Keep this'
    echo changed >> kept.txt
    echo scratch > scratch.txt
    printf '%s\n' '{{"type":"result","subtype":"error_during_execution","num_turns":1}}' > "$FAKE_GROK_RESULT"
else
    test "$(cat kept.txt)" = kept
    test ! -e scratch.txt
    {OPENS_PR}
fi
"#
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let calls = scenario.codex_calls();
    assert_eq!(calls.len(), 1);
    let prompt = calls[0]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Push branch issue-7.\n"), "{prompt}");
    assert_eq!(
        scenario.origin_log("issue-7"),
        Some(vec![
            "Add feature".to_string(),
            "Keep this".to_string(),
            "Initial commit".to_string(),
        ])
    );
}

#[test]
fn internal_error_in_a_successful_result_does_not_route() {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\nroutes = ['grok', 'codex']\n");
    scenario.agent_does(&format!(
        r#"
{OPENS_PR}
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"Internal error"}}' > "$FAKE_GROK_RESULT"
"#
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(scenario.codex_calls().is_empty());
}

#[test]
fn a_conflict_repair_that_stops_at_a_limit_starts_again_from_the_same_conflicted_merge() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    // The implement session pushes its work while main moves on beneath it.
    scenario.agent_does(&format!(
        r#"
if [ -n "${{FAKE_CODEX_ERROR:-}}" ]; then
    git rev-parse -q --verify MERGE_HEAD > /dev/null
    grep -q '<<<<<<<' feature.txt
    test ! -e extra.txt
    printf 'feature\nbase feature\n' > feature.txt
    git add feature.txt
    git commit -q --no-edit
    exit 0
fi
{OPENS_PR}
git push -q origin issue-7
other="$(mktemp -d)"
git clone -q https://github.com/acme/widgets.git "$other"
echo "base feature" > "$other/feature.txt"
git -C "$other" add -A
git -C "$other" commit -q -m "Base moves on"
git -C "$other" push -q origin main
rm -rf "$other"
"#
    ));
    // Claude's conflict Repair half-resolves the merge, then stops.
    scenario.agent_does_in_session(
        2,
        &format!(
            "echo partial > feature.txt\ngit add feature.txt\necho extra > extra.txt\ngit add extra.txt\n{WORKING}\necho '{}'\nexit 1\n",
            claude_limit()
        ),
    );

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(claude_sessions(&scenario).len(), 2);
    assert_eq!(scenario.codex_calls().len(), 1);
    assert_eq!(
        scenario.origin_git(&["log", "--first-parent", "--format=%s", "issue-7"]),
        "Merge remote-tracking branch 'origin/main' into issue-7\n\
         Add feature\n\
         Initial commit\n"
    );
    assert_eq!(
        scenario.origin_git(&["show", "issue-7:feature.txt"]),
        "feature\nbase feature\n"
    );
    assert!(
        scenario
            .origin_git(&["ls-tree", "--name-only", "issue-7"])
            .lines()
            .all(|name| name != "extra.txt")
    );
}

#[test]
fn an_explicit_harness_flag_stays_pinned_through_a_limit() {
    let scenario = Scenario::new();
    scenario.user_config_is(&format!("{ROUTES}max_utilization = 85\n"));
    scenario.plan_usage_is(json!({"claude": {"observed_at": chrono::Utc::now().to_rfc3339(),
            "windows": [{"name": "five_hour", "used_percent": 90.0, "resets_at": "2096-10-02T07:06:40Z"}]}}),
    );
    scenario.agent_does(&format!("{WORKING}\necho '{}'\nexit 1\n", claude_limit()));

    let result = scenario.run(&[&scenario.issue_url(7), "--harness", "claude"]);

    assert_ne!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(claude_sessions(&scenario).len(), 1);
    assert!(scenario.codex_calls().is_empty());
    assert!(
        !result.stderr.contains("routed by Plan usage"),
        "{}",
        result.stderr
    );
    assert!(
        !result.stderr.contains("starting the Step again"),
        "{}",
        result.stderr
    );
}

#[test]
fn bare_rate_limits_and_agent_written_limit_text_never_route() {
    for script in [
        // A transient HTTP 429 without a structured terminal execution error.
        format!(
            "{WORKING}\necho '{}'\nexit 1\n",
            json!({"type": "assistant", "is_api_error_message": true,
                "error": "429 Too Many Requests: rate limited"})
        ),
        // The agent itself writes limit text.
        format!(
            "echo '{}'\nexit 1\n",
            json!({"type": "assistant", "message": {"content": [{"type": "text",
                "text": "You've hit your usage limit: quota exhausted, spend limit reached"}]}})
        ),
    ] {
        let scenario = Scenario::new();
        scenario.user_config_is(ROUTES);
        scenario.agent_does(&script);

        let result = scenario.run(&[&scenario.issue_url(7)]);

        assert_ne!(result.code, Some(0), "{}", result.stderr);
        assert!(
            scenario.codex_calls().is_empty(),
            "{script}: {}",
            result.stderr
        );
        assert!(
            !result.stderr.contains("starting the Step again"),
            "{}",
            result.stderr
        );
    }
}

#[test]
fn a_security_review_routes_past_a_plan_limited_security_harness_through_harness_routes() {
    let scenario = Scenario::new();
    scenario.user_config_is(
        "[harness]\nroutes = [\"claude\", \"muse\"]\n[security]\nharness = \"codex\"\n",
    );
    let cooldown = json!({"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"});
    scenario.plan_usage_is(
        json!({"codex": {"observed_at": chrono::Utc::now().to_rfc3339(),
            "read_at": chrono::Utc::now().to_rfc3339(), "cooldown": cooldown}}),
    );
    let reviewed = scenario.path("reviewed");
    scenario.agent_does(&format!(
        r#"
if printf '%s' "$FAKE_CLAUDE_PROMPT" | grep -q 'guidance mode'; then
    touch '{reviewed}'
    report=$(printf '%s' "$FAKE_CLAUDE_PROMPT" | sed -n 's/^Private report file: `\(.*\)`\.$/\1/p')
    test -n "$report"
    printf '%s\n' '[]' > "$report"
    printf '%s\n' 'Security review: {{"unaddressed_count":0,"findings":[],"pre_existing_count":0}}' > "$FAKE_CLAUDE_FINAL_MESSAGE"
    exit 0
fi
{OPENS_PR}
"#,
        reviewed = reviewed.display()
    ));

    let result = scenario.run(&[&scenario.issue_url(7), "security-review", "merge"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(reviewed.exists(), "{}", result.stderr);
    // Codex, in cooldown, never ran; the review ran on the first of
    // harness.routes, Claude Code, after the implement session.
    assert!(scenario.codex_calls().is_empty(), "{}", result.stderr);
    assert_eq!(claude_sessions(&scenario).len(), 2);
    assert!(
        result.stderr.contains("security-review: on claude"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("codex is in cooldown"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_spend_cap_that_still_rejects_after_its_backoff_backs_off_twice_as_long() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    // A backoff of an hour that lapsed a minute ago: Claude is revalidating.
    let lapsed = chrono::Utc::now() - chrono::TimeDelta::minutes(1);
    scenario.plan_usage_is(
        json!({"claude": {"observed_at": lapsed.to_rfc3339(), "cooldown": {
            "since": (lapsed - chrono::TimeDelta::hours(1)).to_rfc3339(),
            "until": lapsed.to_rfc3339(),
            "backoff_minutes": 60
        }}}),
    );
    let spend_cap = json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
        "api_error": "usage_limit", "api_error_params": {"rate_limit_info": {"overageStatus": "rejected"}}});
    scenario.agent_does(&format!(
        r#"
if [ -n "${{FAKE_CODEX_ERROR:-}}" ]; then
    {OPENS_PR}
    exit 0
fi
echo '{spend_cap}'
exit 1
"#
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    // Claude was tried once, rejected before its first turn, and the Step
    // went on on Codex with no reset.
    assert_eq!(claude_sessions(&scenario).len(), 1);
    assert_eq!(scenario.codex_calls().len(), 1);
    assert!(
        !result.stderr.contains("discarded its uncommitted changes"),
        "{}",
        result.stderr
    );
    let cooldown = &scenario.saved_plan_usage()["harnesses"]["claude"]["cooldown"];
    assert_eq!(cooldown["backoff_minutes"], json!(120), "{cooldown:#}");
}

#[test]
fn a_limit_after_the_pr_opened_continues_by_updating_that_pr() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    scenario.agent_does(&format!(
        r#"
if [ -n "${{FAKE_CODEX_ERROR:-}}" ]; then
    exit 0
fi
{OPENS_PR}
git push -q origin issue-7
{WORKING}
echo '{limit}'
exit 1
"#,
        limit = claude_limit(),
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    let calls = scenario.codex_calls();
    assert_eq!(calls.len(), 1, "{}", result.stderr);
    let prompt = calls[0]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("Update PR https://github.com/acme/widgets/pull/1"),
        "{prompt}"
    );
    assert!(
        !prompt.contains("Create a pull request against main"),
        "{prompt}"
    );
}

#[test]
fn a_security_review_on_harness_routes_does_not_route_on_a_startup_error() {
    let scenario = Scenario::new();
    scenario.user_config_is(ROUTES);
    scenario.agent_does(&format!(
        r#"
if printf '%s' "$FAKE_CLAUDE_PROMPT" | grep -q 'guidance mode'; then
    printf '%s\n' 'Not signed in.' > "$FAKE_CLAUDE_FINAL_MESSAGE"
    exit 1
fi
{OPENS_PR}
"#
    ));

    let result = scenario.run(&[&scenario.issue_url(7), "security-review"]);

    assert!(scenario.codex_calls().is_empty(), "{}", result.stderr);
    assert!(
        !result.stderr.contains("its next route"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_security_review_walks_security_routes_after_its_security_harness() {
    let scenario = Scenario::new();
    scenario.user_config_is(
        "[harness]\ndefault = \"claude\"\n[security]\nharness = \"codex\"\nroutes = [\"agy\", \"claude\"]\n",
    );
    let now = chrono::Utc::now().to_rfc3339();
    let cooldown = json!({"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"});
    scenario.plan_usage_is(json!({
        "codex": {"observed_at": now, "read_at": now, "cooldown": cooldown},
        "agy": {"observed_at": now, "cooldown": cooldown}
    }));
    let reviewed = scenario.path("reviewed");
    scenario.agent_does(&format!(
        r#"
if printf '%s' "$FAKE_CLAUDE_PROMPT" | grep -q 'guidance mode'; then
    touch '{reviewed}'
    report=$(printf '%s' "$FAKE_CLAUDE_PROMPT" | sed -n 's/^Private report file: `\(.*\)`\.$/\1/p')
    test -n "$report"
    printf '%s\n' '[]' > "$report"
    printf '%s\n' 'Security review: {{"unaddressed_count":0,"findings":[],"pre_existing_count":0}}' > "$FAKE_CLAUDE_FINAL_MESSAGE"
    exit 0
fi
{OPENS_PR}
"#,
        reviewed = reviewed.display()
    ));

    let result = scenario.run(&[&scenario.issue_url(7), "security-review", "merge"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(reviewed.exists(), "{}", result.stderr);
    assert!(scenario.codex_calls().is_empty(), "{}", result.stderr);
    assert!(scenario.agy_calls().is_empty(), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("routed by Plan usage: codex is in cooldown; agy is in cooldown"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_model_named_on_the_command_stays_pinned_past_a_reserve_ceiling() {
    let scenario = Scenario::new();
    scenario.user_config_is(&format!("{ROUTES}max_utilization = 85\n"));
    scenario.plan_usage_is(json!({"claude": {"observed_at": chrono::Utc::now().to_rfc3339(),
            "windows": [{"name": "five_hour", "used_percent": 90.0, "resets_at": "2096-10-02T07:06:40Z"}]}}),
    );
    scenario.agent_does_for(7, OPENS_PR);

    let result = scenario.run(&[&scenario.issue_url(7), "--model", "sonnet"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(claude_sessions(&scenario).len(), 1);
    assert!(scenario.codex_calls().is_empty(), "{}", result.stderr);
    assert!(
        !result.stderr.contains("routed by Plan usage"),
        "{}",
        result.stderr
    );
}

#[test]
fn built_with_names_the_route_the_implement_session_ran_on() {
    let scenario = Scenario::new();
    scenario.user_config_is(&format!("{ROUTES}max_utilization = 85\n"));
    scenario.plan_usage_is(json!({"claude": {"observed_at": chrono::Utc::now().to_rfc3339(),
        "windows": [{"name": "five_hour", "used_percent": 90.0, "resets_at": "2096-10-02T07:06:40Z"}]}}));
    scenario.agent_does(OPENS_PR);
    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(claude_sessions(&scenario).is_empty());
    let state = scenario.gh_state();
    let body = state["prs"][0]["body"].as_str().unwrap();
    let line = body
        .lines()
        .find(|l| l.contains("<!-- thirdshift:built-with -->"))
        .unwrap();
    assert!(line.starts_with("Built with codex"), "{line}");
}
