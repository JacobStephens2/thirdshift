//! Run notifications: `email` / `--email`, optionally followed by an address,
//! makes a Run send exactly one email through Resend, here a local stand-in,
//! when it ends, whatever the outcome.

mod support;

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use support::resend::{
    Request, ResendStandIn, assert_one_issue_line, assert_saved_notification, saved_notification,
};
use support::{RunResult, Scenario, leaves_running};

const KEY: &str = "re_test_123";

const ACCEPTED: &str = r#"{"id":"49a3999c-0ce1-4ea6-ab68-afcd6dc2e794"}"#;

const PR_URL: &str = "https://github.com/acme/widgets/pull/1";

/// The agent commits its work and opens a PR that closes issue #7.
const AGENT_OPENS_PR: &str = r#"
echo "feature" > feature.txt
git add feature.txt
git commit -q -m "Add feature"
gh pr create --base main --head issue-7 --title "Add feature" --body "Closes #7"
"#;

/// The environment for a Run against `resend`, with `RESEND_API_KEY` set to
/// `key`, or unset if `None`.
fn env<'a>(resend: &'a ResendStandIn, key: Option<&'a str>) -> Vec<(&'a str, &'a str)> {
    let mut env = vec![("THIRDSHIFT_RESEND_URL", resend.url())];
    if let Some(key) = key {
        env.push(("RESEND_API_KEY", key));
    }
    env
}

/// Run thirdshift with `args` against `resend`, with `RESEND_API_KEY` set to
/// `key`, or unset if `None`.
fn run(scenario: &Scenario, resend: &ResendStandIn, args: &[&str], key: Option<&str>) -> RunResult {
    scenario.run_with_env(args, &env(resend, key))
}

/// The one request the stand-in received.
fn the_one_request(resend: &ResendStandIn) -> Request {
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    requests.into_iter().next().unwrap()
}

fn subject(request: &Request) -> &str {
    request.body["subject"].as_str().unwrap()
}

fn text(request: &Request) -> &str {
    request.body["text"].as_str().unwrap()
}

/// The path of the one session trace the Run wrote.
fn the_one_log(scenario: &Scenario) -> String {
    let logs = scenario.log_files("home/.thirdshift/logs/acme/widgets/commands/issue", "jsonl");
    assert_eq!(logs.len(), 1, "logs: {logs:?}");
    let log = scenario
        .path("home/.thirdshift/logs/acme/widgets/commands/issue")
        .join(&logs[0]);
    log.to_str().unwrap().to_string()
}

fn hostname() -> String {
    let output = Command::new("hostname").output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn assert_contains(text: &str, part: &str) {
    assert!(text.contains(part), "expected {part:?} in: {text}");
}

#[test]
fn a_run_without_email_saves_its_notification_beside_its_command_log() {
    let scenario = Scenario::new();
    scenario.issue_titled(7, "Add export button");
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(&scenario, &resend, &[&scenario.issue_url(7)], None);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(result.stdout, format!("{PR_URL}\n"));
    assert!(resend.requests().is_empty());
    let (path, saved) = saved_notification(&scenario, "issue");
    assert!(
        saved.starts_with(
            "Subject: [thirdshift] acme/widgets#7 Add export button: ready for review\n\n\
         Result:       ready for review\n\
         Issue:        https://github.com/acme/widgets/issues/7\n"
        ),
        "{saved}"
    );
    assert_contains(&saved, "\nCommand:      Ticket run\n");
    assert_contains(&saved, PR_URL);
    assert_contains(&saved, path.to_str().unwrap());
    assert_contains(&saved, "\nSession models:\n");

    let details = scenario.run(&["show", "widgets#7", "--json"]);
    assert_eq!(details.code, Some(0), "{}", details.stderr);
    let details: serde_json::Value = serde_json::from_str(&details.stdout).unwrap();
    let (subject, body) = saved
        .strip_prefix("Subject: ")
        .unwrap()
        .split_once("\n\n")
        .unwrap();
    assert_eq!(details["command"]["notification"]["subject"], subject);
    assert_eq!(details["command"]["notification"]["body"], body);
    let shown = scenario.run(&["show", "widgets#7"]);
    assert_eq!(shown.code, Some(0), "{}", shown.stderr);
    assert_contains(&shown.stdout, &saved);
}

#[test]
fn a_review_required_notification_and_summary_name_the_refusal() {
    let scenario = Scenario::new();
    scenario.agent_does(&format!(
        "{AGENT_OPENS_PR}gh fake pr issue-7 reviewDecision '\"REVIEW_REQUIRED\"'\n"
    ));
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &["merge", &scenario.issue_url(7), "email", "me@example.com"],
        Some(KEY),
    );

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert_eq!(result.stdout, format!("{PR_URL}\n"));
    let request = the_one_request(&resend);
    assert!(
        subject(&request).ends_with(": review required"),
        "{}",
        subject(&request)
    );
    assert!(
        text(&request).starts_with("Result:       review required\nIssue:        https://github.com/acme/widgets/issues/7\n"),
        "{}",
        text(&request)
    );
    assert_contains(
        text(&request),
        &format!(
            "Cause:        PR {PR_URL} needs an approving review before it can merge; it is ready for review"
        ),
    );
    let activity =
        std::fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert_contains(
        &activity,
        &format!("review required: PR {PR_URL} needs an approving review"),
    );
}

#[test]
fn a_notification_keeps_current_models_when_an_owned_record_is_corrupt() {
    let scenario = Scenario::new();
    let started = scenario.path("agent-started");
    let release = scenario.path("agent-release");
    scenario.agent_does(&format!(
        "printf '%s\\n' '{}'\nprintf '%s\\n' '{}'\ntouch '{}'\n\
         while [ ! -e '{}' ]; do sleep 0.01; done\n{AGENT_OPENS_PR}",
        r#"{"type":"assistant","message":{"model":"current-model","content":[]}}"#,
        r#"{"type":"assistant","message":{"model":"second-model","content":[]}}"#,
        started.display(),
        release.display(),
    ));
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let held = scenario.run_until(
        &[&scenario.issue_url(7), "email", "me@example.com"],
        &env(&resend, Some(KEY)),
        "agent-started",
    );
    let folder = "home/.thirdshift/logs/acme/widgets/commands/issue";
    let command_logs = scenario.log_files(folder, "log");
    assert_eq!(command_logs.len(), 1, "{command_logs:?}");
    let identity_fragment = command_logs[0]
        .strip_prefix("7-")
        .unwrap()
        .strip_suffix(".log")
        .unwrap();
    std::fs::write(
        scenario
            .path(folder)
            .join(format!("8-{identity_fragment}-implement.models.json")),
        "{ truncated",
    )
    .unwrap();
    std::fs::write(&release, "").unwrap();
    let result = held.finish();
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_contains(
        &result.stderr,
        "warning: could not read session models for the Run notification:",
    );
    let request = the_one_request(&resend);
    assert_contains(
        text(&request),
        "- implement: claude · current-model, second-model",
    );
}

#[test]
fn a_notification_excludes_an_unrelated_commands_models_with_the_same_stamp() {
    let scenario = Scenario::new();
    let started = scenario.path("agent-started");
    let release = scenario.path("agent-release");
    scenario.agent_does(&format!(
        "printf '%s\\n' '{}'\ntouch '{}'\n\
         while [ ! -e '{}' ]; do sleep 0.01; done\n{AGENT_OPENS_PR}",
        r#"{"type":"assistant","message":{"model":"current-model","content":[]}}"#,
        started.display(),
        release.display(),
    ));
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let held = scenario.run_until(
        &[&scenario.issue_url(7), "email", "me@example.com"],
        &env(&resend, Some(KEY)),
        "agent-started",
    );

    let folder = "home/.thirdshift/logs/acme/widgets/commands/issue";
    let command_logs = scenario.log_files(folder, "log");
    assert_eq!(command_logs.len(), 1, "{command_logs:?}");
    let stamp = command_logs[0]
        .strip_prefix("7-")
        .unwrap()
        .strip_suffix(".log")
        .unwrap()
        .split('~')
        .next()
        .unwrap();
    let directory = scenario.path(folder);

    // Normal files belonging to an independent issue #8 Command that
    // started in the same second; #8 is not a child of this Run.
    std::fs::write(directory.join(format!("8-{stamp}.log")), "").unwrap();
    std::fs::write(
        directory.join(format!("8-{stamp}-implement.models.json")),
        r#"{"kind":"implement","harness":"claude","requested":null,"effort":null,"observed":["unrelated-model"]}"#,
    ).unwrap();
    // A record with explicit ownership must also be excluded when its
    // owning Command differs, even though its timestamp matches.
    std::fs::write(
        directory.join(format!("9-{stamp}-implement.models.json")),
        serde_json::json!({
            "command_log": directory.join(format!("9-{stamp}.log")),
            "kind": "implement", "harness": "claude", "requested": null,
            "effort": null, "observed": ["other-command-model"]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(&release, "").unwrap();

    let result = held.finish();
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let request = the_one_request(&resend);
    assert_contains(text(&request), "- implement: claude · current-model");
    assert!(
        !text(&request).contains("other-command-model"),
        "{}",
        text(&request)
    );
    assert!(
        !text(&request).contains("unrelated-model"),
        "{}",
        text(&request),
    );
}

#[test]
fn an_interrupted_notification_keeps_models_observed_before_the_signal() {
    let scenario = Scenario::new();
    let started = scenario.path("agent-started");
    scenario.agent_does(&format!(
        "printf '%s\\n' '{}'\nprintf '%s\\n' '{}'\ntouch '{}'\nsleep 30\n",
        r#"{"type":"assistant","message":{"model":"claude-opus-5-5","content":[]}}"#,
        r#"{"type":"assistant","parent_tool_use_id":"child","message":{"model":"claude-sonnet-5","content":[]}}"#,
        started.display(),
    ));
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = scenario.run_and_signal_with_env(
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        &env(&resend, Some(KEY)),
        "agent-started",
        "TERM",
    );

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    let transcript = std::fs::read_to_string(the_one_log(&scenario)).unwrap();
    assert_contains(&transcript, "claude-opus-5-5");
    assert_contains(&transcript, "claude-sonnet-5");
    let request = the_one_request(&resend);
    assert!(subject(&request).ends_with(": interrupted"));
    assert_contains(
        text(&request),
        "- implement: claude · claude-opus-5-5, claude-sonnet-5",
    );
}

#[test]
fn a_spec_with_missing_harness_still_names_its_command() {
    let scenario = Scenario::new();
    scenario.spec_has_tickets(20, &[(21, &[])]);
    std::fs::remove_file(scenario.path("bin/claude")).unwrap();
    let path = format!("{}:/usr/bin:/bin", scenario.path("bin").display());
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let result = scenario.run_with_env(
        &[&scenario.issue_url(20), "email", "me@example.com"],
        &[
            ("PATH", &path),
            ("THIRDSHIFT_RESEND_URL", resend.url()),
            ("RESEND_API_KEY", KEY),
        ],
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert_contains(&result.stderr, "claude is not on PATH");
    let request = the_one_request(&resend);
    assert_contains(text(&request), "\nCommand:      Spec run\n");
}

#[test]
fn a_spec_notification_names_the_command_before_any_tickets_start() {
    let scenario = Scenario::new();
    scenario.spec_has_tickets(20, &[(21, &[])]);
    scenario.issue_is(21, "CLOSED");
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(20), "email", "me@example.com"],
        Some(KEY),
    );

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    let request = the_one_request(&resend);
    assert_contains(text(&request), "\nCommand:      Spec run\n");
    assert_contains(
        text(&request),
        "every Ticket is closed and there is no Spec branch",
    );
    assert!(
        !text(&request).contains("\nTickets:\n"),
        "{}",
        text(&request)
    );
}

#[test]
fn a_spec_notification_includes_child_models_and_excludes_an_earlier_commands_models() {
    let scenario = Scenario::new();
    scenario.agent_does_for(7, &format!(
        "printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"model\":\"earlier-model\",\"content\":[]}}}}'\n{AGENT_OPENS_PR}"
    ));
    let earlier = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(earlier.code, Some(0), "{}", earlier.stderr);
    scenario.spec_has_tickets(20, &[(21, &[]), (22, &[])]);
    for (ticket, model) in [(21, "claude-sonnet-5"), (22, "claude-opus-4-8")] {
        scenario.agent_does_for(ticket, &format!(r#"
printf '%s\n' '{{"type":"assistant","message":{{"model":"{model}","content":[]}}}}'
echo {ticket} > feature-{ticket}.txt
git add feature-{ticket}.txt
git commit -q -m 'Ticket {ticket}'
gh pr create --base issue-20 --head issue-{ticket} --title 'Ticket {ticket}' --body 'Closes #{ticket}'
"#));
    }
    scenario.agent_does_for(20, "true\n");
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let result = run(
        &scenario,
        &resend,
        &[
            &scenario.issue_url(20),
            "parallel",
            "2",
            "email",
            "me@example.com",
        ],
        Some(KEY),
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let request = the_one_request(&resend);
    let text = text(&request);
    assert_contains(text, "\nCommand:      Spec run\n");
    assert_contains(text, "- implement: claude · claude-sonnet-5");
    assert_contains(text, "- implement: claude · claude-opus-4-8");
    assert_contains(
        text,
        "- spec-review: claude · Harness default (actual model not reported)",
    );
    assert!(!text.contains("earlier-model"), "{text}");
}

#[test]
fn a_codex_notification_distinguishes_launched_sessions_from_unconfirmed_models() {
    let scenario = Scenario::new();
    scenario.agent_does_in_session(1, AGENT_OPENS_PR);
    scenario.agent_does_in_session(2, r#"
printf '%s\n' '{"type":"item.started","item":{"id":"test","type":"command_execution","command":"cargo test","status":"in_progress"}}'
"#);
    scenario.agent_does_in_session(3, "exit 3\n");
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let result = run(
        &scenario,
        &resend,
        &[
            &scenario.issue_url(7),
            "harness",
            "codex",
            "model",
            "gpt-6.1-sol",
            "effort",
            "high",
            "security-review",
            "merge",
            "email",
            "me@example.com",
        ],
        Some(KEY),
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert_eq!(scenario.codex_calls().len(), 3);
    let request = the_one_request(&resend);
    let text = text(&request);
    assert_contains(
        text,
        "Built with codex 9.8.7 · gpt-6.1-sol · high (configured)",
    );
    assert_contains(
        text,
        "Listed sessions launched the harness. Requested models are not confirmed by harness evidence.",
    );
    for kind in ["implement", "security-review", "security-review-resume"] {
        assert_contains(
            text,
            &format!(
                "- {kind}: codex · gpt-6.1-sol (requested; actual model not reported) · session effort: high"
            ),
        );
    }
}

#[test]
fn a_notification_includes_delegated_models_and_result_usage_without_synthetic_answers() {
    let scenario = Scenario::new();
    scenario.agent_does(&format!(
        r#"
printf '%s\n' '{{"type":"assistant","message":{{"model":"claude-opus-5-5","content":[]}}}}'
printf '%s\n' '{{"type":"assistant","parent_tool_use_id":"child","message":{{"model":"claude-sonnet-5","content":[]}}}}'
printf '%s\n' '{{"type":"assistant","message":{{"model":"<synthetic>","content":[]}}}}'
printf '%s\n' '{{"type":"assistant","is_api_error_message":true,"message":{{"model":"refused-model","content":[]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","modelUsage":{{"claude-haiku-4-5":{{"inputTokens":100}}}}}}'
{AGENT_OPENS_PR}
"#
    ));
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "email", "me@example.com"],
        Some(KEY),
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let request = the_one_request(&resend);
    let text = text(&request);
    assert_contains(text, "claude-opus-5-5, claude-sonnet-5, claude-haiku-4-5");
    assert!(!text.contains("<synthetic>"), "{text}");
    assert!(!text.contains("refused-model"), "{text}");
}

#[test]
fn a_failed_security_review_notification_names_each_sessions_models() {
    let scenario = Scenario::new();
    // The explicit Model is checked before the Run's sessions start.
    scenario.agent_does_in_session(1, "true\n");
    scenario.agent_does_in_session(
        2,
        &format!(
            "printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"model\":\"claude-opus-5-5\",\"content\":[]}}}}'\n{AGENT_OPENS_PR}"
        ),
    );
    scenario.agent_does_in_session(
        3,
        r#"
printf '%s\n' '{"type":"assistant","message":{"model":"claude-opus-4-8","content":[]}}'
printf '%s\n' '{"type":"assistant","message":{"model":"claude-opus-4-8","content":[]}}'
exit 3
"#,
    );
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let result = run(
        &scenario,
        &resend,
        &[
            &scenario.issue_url(7),
            "model",
            "claude-opus-5-5",
            "security-review",
            "merge",
            "email",
            "me@example.com",
        ],
        Some(KEY),
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    let request = the_one_request(&resend);
    let text = text(&request);
    assert_contains(text, "Security review incomplete");
    assert_contains(
        text,
        "Built with claude 9.8.7 · claude-opus-5-5 · default effort (configured)",
    );
    assert_contains(
        text,
        "- implement: claude · claude-opus-5-5 (reported) · session effort: default effort",
    );
    assert_contains(
        text,
        "- security-review: claude · claude-opus-4-8 (reported) · session effort: default effort",
    );
    assert!(!text.contains("actual model not reported"), "{text}");
    assert_eq!(text.matches("claude-opus-4-8").count(), 1, "{text}");
}

#[test]
fn a_run_ready_for_review_sends_one_notification_to_the_address_given() {
    let scenario = Scenario::new();
    scenario.issue_titled(7, "Add export button");
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, format!("{PR_URL}\n"));
    let request = the_one_request(&resend);
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/emails");
    assert_eq!(request.authorization.as_deref(), Some("Bearer re_test_123"));
    assert_eq!(request.body["to"], "me@example.com");
    assert_eq!(
        subject(&request),
        "[thirdshift] acme/widgets#7 Add export button: ready for review"
    );
    assert_saved_notification(&scenario, "issue", &request);
    let text = text(&request);
    assert!(
        text.starts_with("Result:       ready for review\nIssue:        https://github.com/acme/widgets/issues/7\n"),
        "{text}"
    );
    assert_one_issue_line(text);
    assert_contains(text, "\nCommand:      Ticket run\n");
    assert_contains(text, PR_URL);
    assert_contains(text, &the_one_log(&scenario));
    assert_contains(text, &hostname());
    assert_contains(text, "Took:");
}

#[test]
fn a_merge_run_sends_one_notification_that_it_merged() {
    let scenario = Scenario::new();
    scenario.issue_titled(
        7,
        "I cancelled my subscription but the account still shows as part of the monthly revenue total on the site",
    );
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &["email", "me@example.com", "merge", &scenario.issue_url(7)],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let request = the_one_request(&resend);
    assert_eq!(
        subject(&request),
        "[thirdshift] acme/widgets#7 I cancelled my subscription but the account still shows as part of the monthly revenue total on the site: merged"
    );
    assert!(
        text(&request).starts_with(
            "Result:       merged\nIssue:        https://github.com/acme/widgets/issues/7\n"
        ),
        "{}",
        text(&request)
    );
    assert_contains(text(&request), PR_URL);
    assert_contains(text(&request), "\nCommand:      Ticket run\n");
}

#[test]
fn a_failed_run_sends_one_notification_with_the_cause() {
    let scenario = Scenario::new();
    scenario.issue_titled(7, "Add export button");
    scenario.agent_does("echo 'half done' > wip.txt\nexit 3\n");
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &["--email", "me@example.com", &scenario.issue_url(7)],
        Some(KEY),
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "");
    let request = the_one_request(&resend);
    assert_eq!(
        subject(&request),
        "[thirdshift] acme/widgets#7 Add export button: failed"
    );
    let text = text(&request);
    assert!(
        text.starts_with(
            "Result:       failed\nIssue:        https://github.com/acme/widgets/issues/7\n"
        ),
        "{text}"
    );
    assert_contains(text, "claude exited 3");
    assert_contains(text, &the_one_log(&scenario));
    assert!(!text.contains("Pull request:"), "{text}");
}

#[test]
fn a_claude_limit_failure_has_the_same_meaningful_cause_in_terminal_and_notification() {
    const MESSAGE: &str = "You've hit your monthly spend limit · raise it at https://claude.ai/settings/usage?from=cc_cli_limit_message · your weekly limit resets Oct 10, 2am (UTC)";
    const SCRIPT: &str = r#"
echo '{"type":"result","subtype":"success","result":"Earlier work completed."}'
cat > "$FAKE_CLAUDE_AFTER_RESULT" <<'EVENTS'
{"type":"assistant","parent_tool_use_id":null,"is_api_error_message":true,"api_error":"usage_limit_reached","api_error_status":429,"api_error_params":{"rate_limit_info":{"status":"rejected","rateLimitType":"seven_day","resetsAt":1791597600,"overageStatus":"rejected","overageDisabledReason":"org_level_disabled_until","unrelated":"private raw event content"}},"message":{"content":[{"type":"text","text":"Provider's limit message."}]}}
{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"You've hit your monthly spend limit · raise it at https://claude.ai/settings/usage?from=cc_cli_limit_message · your weekly limit resets Oct 10, 2am (UTC)"}
EVENTS
"#;
    for exit in [0, 1] {
        let scenario = Scenario::new();
        scenario.issue_titled(7, "Add export button");
        scenario.agent_does(&format!("{SCRIPT}\nexit {exit}\n"));
        let resend = ResendStandIn::replying(200, ACCEPTED);
        let result = run(
            &scenario,
            &resend,
            &["--email", "me@example.com", &scenario.issue_url(7)],
            Some(KEY),
        );
        // A structured usage limit ends the Run as a Paused Command.
        assert_eq!(result.code, Some(75), "{}", result.stderr);
        let request = the_one_request(&resend);
        assert!(subject(&request).ends_with(": paused"), "{request:?}");
        let prefix = if exit == 0 {
            "claude's turn failed"
        } else {
            "claude exited 1"
        };
        let cause = format!("{prefix}: {MESSAGE}");
        assert_contains(&result.stderr, &cause);
        assert_contains(
            text(&request),
            "Cause:        no allowed route has available Plan usage: claude seven-day window",
        );
        assert_contains(text(&request), &cause);
        assert_contains(
            text(&request),
            "Usage limit:  Harness usage allowance exhausted. Retry when usage is available.",
        );
        for output in [result.stderr.as_str(), text(&request)] {
            for fact in [
                "api_error: usage_limit_reached",
                "api_error_status: 429",
                "rateLimitType: seven_day",
                "resetsAt: 1791597600",
                "overageStatus: rejected",
                "overageDisabledReason: org_level_disabled_until",
            ] {
                assert_contains(output, fact);
            }
            assert!(!output.contains("private raw event content"), "{output}");
        }
        assert_eq!(scenario.claude_calls().len(), 1, "unexpected Resume");
    }
}

#[test]
fn a_muse_usage_failure_is_explained_in_the_saved_and_emailed_notification() {
    const CAUSE: &str = "API error 429: Subscription quota exhausted. Your usage window resets at 2026-10-24T03:28:16Z. (rate_limit_error)";
    let scenario = Scenario::new();
    scenario.agent_does(&format!("echo '{CAUSE}' > \"$FAKE_MUSE_ERROR\"\nexit 1\n"));
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[
            "harness",
            "muse",
            "email",
            "me@example.com",
            &scenario.issue_url(7),
        ],
        Some(KEY),
    );

    // A structured usage limit ends the Run as a Paused Command.
    assert_eq!(result.code, Some(75), "{}", result.stderr);
    let request = the_one_request(&resend);
    assert!(subject(&request).ends_with(": paused"), "{request:?}");
    assert_contains(text(&request), CAUSE);
    assert_contains(
        text(&request),
        "Usage limit:  Harness usage allowance exhausted. Retry when usage is available.",
    );
    assert_saved_notification(&scenario, "issue", &request);
}

#[test]
fn a_run_that_fails_after_killed_background_work_names_that_work_in_its_notification() {
    let scenario = Scenario::new();
    // The session, and its Resume, end with a task still running, and no PR.
    scenario.agent_does(&leaves_running("cargo test"));
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &["--email", "me@example.com", &scenario.issue_url(7)],
        Some(KEY),
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    let request = the_one_request(&resend);
    assert_contains(
        text(&request),
        "implement session ended with a background task still running (cargo test), \
         which was killed, and a later step failed: \
         the implement session made no commits and opened no pull request",
    );
}

#[test]
fn an_interrupted_run_sends_one_notification_that_it_was_interrupted() {
    // One signal end to end; the interrupt's unit tests take SIGINT, SIGTERM
    // and SIGHUP alike.
    let scenario = Scenario::new();
    let started = scenario.path("agent-started");
    scenario.agent_does(&format!("touch {}\nsleep 30\n", started.display()));
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = scenario.run_and_signal_with_env(
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        &env(&resend, Some(KEY)),
        "agent-started",
        "TERM",
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    let request = the_one_request(&resend);
    assert!(
        subject(&request).ends_with(": interrupted"),
        "{}",
        subject(&request)
    );
    assert!(
        text(&request).starts_with(
            "Result:       interrupted\nIssue:        https://github.com/acme/widgets/issues/7\n"
        ),
        "{}",
        text(&request)
    );
}

#[test]
fn a_run_whose_issue_title_cant_be_read_sends_a_notification_without_it() {
    let scenario = Scenario::new();
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let url = "https://github.com/Other/Widgets/issues/007/";

    let result = run(
        &scenario,
        &resend,
        &["--email", "me@example.com", url],
        Some(KEY),
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    let request = the_one_request(&resend);
    assert_eq!(subject(&request), "[thirdshift] Other/Widgets#7: failed");
    assert!(
        text(&request).starts_with(&format!("Result:       failed\nIssue:        {url}\n")),
        "{}",
        text(&request)
    );
    assert_contains(
        text(&request),
        &format!(
            "origin mismatch: {url} is not in the repository at origin {}; \
             start it from a clone of Other/Widgets",
            scenario.github_url()
        ),
    );
}

// Where `email` and `--email` can go, and when an address follows them, are
// covered by the unit tests in `args`. These two Runs check that what they
// parse to reaches the Run notification.

#[test]
fn a_bare_flag_sends_to_email_to() {
    let scenario = Scenario::new();
    scenario.user_config_is("[email]\nto = \"config@example.com\"\n");
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email"],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(the_one_request(&resend).body["to"], "config@example.com");
}

#[test]
fn repository_notification_routing_preserves_flags_and_fallbacks() {
    for (settings, repo, flags, expected) in [
        (
            "always = true\nto = 'work@example.com'",
            "ACME/WIDGETS",
            vec![],
            Some("personal@example.com"),
        ),
        (
            "always = true\nto = 'work@example.com'",
            "acme/work",
            vec![],
            Some("work@example.com"),
        ),
        (
            "always = true",
            "acme/widgets",
            vec![],
            Some("personal@example.com"),
        ),
        (
            "",
            "acme/widgets",
            vec!["--email"],
            Some("personal@example.com"),
        ),
        (
            "always = true",
            "acme/widgets",
            vec!["email", "once@example.com"],
            Some("once@example.com"),
        ),
        (
            "",
            "acme/widgets",
            vec!["email-unless-merged"],
            Some("personal@example.com"),
        ),
        (
            "unless_merged = true",
            "acme/widgets",
            vec![],
            Some("personal@example.com"),
        ),
        ("always = true", "acme/widgets", vec!["no-email"], None),
        ("", "acme/widgets", vec![], None),
    ] {
        let scenario = Scenario::new();
        scenario.user_config_is(&format!(
            "[email]\n{settings}\n[ email.to_by_repo ]\n\"{repo}\" = 'personal@example.com'\n"
        ));
        scenario.agent_does(AGENT_OPENS_PR);
        let resend = ResendStandIn::replying(200, ACCEPTED);
        let issue = scenario.issue_url(7);
        let mut args = vec![issue.as_str()];
        args.extend_from_slice(&flags);

        let result = run(&scenario, &resend, &args, expected.map(|_| KEY));

        assert_eq!(
            result.code,
            Some(0),
            "{settings}; {flags:?}: {}",
            result.stderr
        );
        match expected {
            Some(to) => assert_eq!(the_one_request(&resend).body["to"], to),
            None => assert!(resend.requests().is_empty()),
        }
    }
}

#[test]
fn merge_after_a_bare_flag_reaches_the_run_notification_as_the_goal() {
    let scenario = Scenario::new();
    scenario.user_config_is("[email]\nto = \"me@example.com\"\n");
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email", "merge"],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let request = the_one_request(&resend);
    assert_eq!(request.body["to"], "me@example.com");
    assert!(
        subject(&request).ends_with(": merged"),
        "{}",
        subject(&request)
    );
}

#[test]
fn email_unless_merged_saves_a_merged_ticket_runs_notification_without_emailing_it() {
    let scenario = Scenario::new();
    scenario.issue_titled(7, "Add export button");
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[
            "email-unless-merged",
            "me@example.com",
            "merge",
            &scenario.issue_url(7),
        ],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, format!("{PR_URL}\n"));
    assert!(resend.requests().is_empty(), "{:?}", resend.requests());
    let (_, saved) = saved_notification(&scenario, "issue");
    assert!(
        saved.starts_with(
            "Subject: [thirdshift] acme/widgets#7 Add export button: merged\n\n\
             Result:       merged\n"
        ),
        "{saved}"
    );
}

#[test]
fn email_unless_merged_emails_a_ticket_run_left_ready_for_review() {
    let scenario = Scenario::new();
    scenario.issue_titled(7, "Add export button");
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[
            &scenario.issue_url(7),
            "--email-unless-merged",
            "me@example.com",
        ],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let request = the_one_request(&resend);
    assert_eq!(request.body["to"], "me@example.com");
    assert_eq!(
        subject(&request),
        "[thirdshift] acme/widgets#7 Add export button: ready for review"
    );
    assert_saved_notification(&scenario, "issue", &request);
}

#[test]
fn email_unless_merged_emails_a_failed_ticket_run() {
    let scenario = Scenario::new();
    scenario.user_config_is("[email]\nto = \"config@example.com\"\n");
    scenario.agent_does("exit 3\n");
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &["merge", "email-unless-merged", &scenario.issue_url(7)],
        Some(KEY),
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    let request = the_one_request(&resend);
    assert_eq!(request.body["to"], "config@example.com");
    assert!(
        subject(&request).ends_with(": failed"),
        "{}",
        subject(&request)
    );
}

#[test]
fn email_unless_merged_checks_for_a_key_before_any_work() {
    let scenario = Scenario::new();
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[
            &scenario.issue_url(7),
            "email-unless-merged",
            "me@example.com",
        ],
        None,
    );

    scenario.assert_rejected_before_any_work(&result, "RESEND_API_KEY");
    assert!(scenario.gh_calls().is_empty(), "{:?}", scenario.gh_calls());
    assert!(resend.requests().is_empty());
}

#[test]
fn email_unless_merged_in_the_user_config_emails_only_a_ticket_run_that_did_not_merge() {
    for (goal, emailed) in [("merge", false), ("no-merge", true)] {
        let scenario = Scenario::new();
        scenario.user_config_is(
            "[email]\nalways = true\nunless_merged = true\nto = \"me@example.com\"\n",
        );
        scenario.agent_does(AGENT_OPENS_PR);
        let resend = ResendStandIn::replying(200, ACCEPTED);

        let result = run(
            &scenario,
            &resend,
            &[goal, &scenario.issue_url(7)],
            Some(KEY),
        );

        assert_eq!(result.code, Some(0), "{goal}: {}", result.stderr);
        assert_eq!(resend.requests().len(), usize::from(emailed), "{goal}");
        saved_notification(&scenario, "issue");
    }
}

#[test]
fn unless_merged_alone_in_the_user_config_emails_a_ticket_run_that_did_not_merge() {
    let scenario = Scenario::new();
    scenario.user_config_is("[email]\nunless_merged = true\nto = \"me@example.com\"\n");
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let result = run(
        &scenario,
        &resend,
        &["no-merge", &scenario.issue_url(7)],
        Some(KEY),
    );
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(resend.requests().len(), 1, "{:?}", resend.requests());
}

#[test]
fn the_email_flag_wins_over_unless_merged_in_the_user_config() {
    let scenario = Scenario::new();
    scenario
        .user_config_is("[email]\nalways = true\nunless_merged = true\nto = \"me@example.com\"\n");
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &["merge", "email", &scenario.issue_url(7)],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert!(subject(&the_one_request(&resend)).ends_with(": merged"));
}

#[test]
fn with_no_address_known_the_run_stops_before_any_work_and_sends_nothing() {
    let scenario = Scenario::new();
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &["--email", &scenario.issue_url(7)],
        Some(KEY),
    );

    scenario.assert_rejected_before_any_work(&result, "no email address");
    assert!(scenario.gh_calls().is_empty(), "{:?}", scenario.gh_calls());
    assert!(resend.requests().is_empty());
}

#[test]
fn without_resend_api_key_the_run_stops_before_any_work_and_sends_nothing() {
    // Unset end to end; the key lookup's unit tests take an empty one alike.
    let scenario = Scenario::new();
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "email", "me@example.com"],
        None,
    );

    scenario.assert_rejected_before_any_work(&result, "RESEND_API_KEY");
    assert!(scenario.gh_calls().is_empty(), "{:?}", scenario.gh_calls());
    assert!(resend.requests().is_empty());
}

#[test]
fn a_failed_send_is_a_warning_that_changes_neither_the_exit_code_nor_stdout() {
    // One reply end to end; the email's unit tests take the other shapes of
    // reply.
    let scenario = Scenario::new();
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(
        401,
        r#"{"statusCode":401,"message":"API key is invalid","name":"validation_error"}"#,
    );

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, format!("{PR_URL}\n"));
    assert_eq!(resend.requests().len(), 1);
    assert_contains(the_warning(&result), "API key is invalid");
}

#[test]
fn a_failed_send_after_a_failed_run_is_a_warning_that_keeps_its_exit_code() {
    let scenario = Scenario::new();
    scenario.agent_does("exit 3");
    let resend = ResendStandIn::replying(500, "upstream exploded");

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        Some(KEY),
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "");
    assert_eq!(resend.requests().len(), 1);
    assert_contains(the_warning(&result), "upstream exploded");
    assert_saved_notification(&scenario, "issue", &the_one_request(&resend));
}

#[test]
fn an_unwritable_notification_folder_warns_without_changing_the_outcome_or_email() {
    for (agent, expected_code, expected_stdout) in [
        (AGENT_OPENS_PR, 0, format!("{PR_URL}\n")),
        ("exit 3\n", 1, String::new()),
    ] {
        let scenario = Scenario::new();
        let relative = "home/.thirdshift/logs/acme/widgets/commands/issue";
        let folder = scenario.path(relative);
        scenario.agent_does(&format!("chmod 500 '{}'\n{agent}", folder.display()));
        let resend = ResendStandIn::replying(200, ACCEPTED);

        let result = run(
            &scenario,
            &resend,
            &[&scenario.issue_url(7), "email", "me@example.com"],
            Some(KEY),
        );
        // Restore the folder so the Scenario can remove it, including if an assertion fails.
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert_eq!(result.code, Some(expected_code), "{}", result.stderr);
        assert_eq!(result.stdout, expected_stdout);
        assert_contains(
            &result.stderr,
            "warning: could not save the Run notification to ",
        );
        assert_contains(&result.stderr, ".notification.txt: Permission denied");
        assert!(scenario.log_files(relative, "txt").is_empty());
        the_one_request(&resend);
    }
}

/// The first line of the Run's stderr that is a warning.
fn the_warning(result: &RunResult) -> &str {
    result
        .stderr
        .lines()
        .find(|line| line.contains("warning:"))
        .unwrap_or_else(|| panic!("no warning in stderr: {}", result.stderr))
}

#[test]
fn email_always_without_an_address_stops_the_run_before_any_work() {
    // Without a key it stops as a Run with the flag does, shown above; the
    // unit tests in `asks` show email.always asks for a notification.
    let scenario = Scenario::new();
    scenario.user_config_is("[email]\nalways = true\n");
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(&scenario, &resend, &[&scenario.issue_url(7)], Some(KEY));

    scenario.assert_rejected_before_any_work(&result, "no email address");
    assert!(scenario.gh_calls().is_empty(), "{:?}", scenario.gh_calls());
    assert!(resend.requests().is_empty());
}

/// Credentials holding the key `re_file_456`.
const CREDENTIALS: &str = "[resend]\nkey = \"re_file_456\"\n";

#[test]
fn without_resend_api_key_a_run_sends_with_the_key_in_the_credentials() {
    // Unset end to end; the key lookup's unit tests take an empty one alike,
    // and email.always finds the key the same way as the flag.
    let scenario = Scenario::new();
    scenario.credentials_are(CREDENTIALS);
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        None,
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(
        the_one_request(&resend).authorization.as_deref(),
        Some("Bearer re_file_456")
    );
}

#[test]
fn resend_api_key_wins_over_the_credentials_for_a_run() {
    let scenario = Scenario::new();
    scenario.credentials_are(CREDENTIALS);
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(
        the_one_request(&resend).authorization.as_deref(),
        Some("Bearer re_test_123")
    );
}

#[test]
fn with_no_key_anywhere_the_run_stops_before_any_work_listing_every_way_to_give_one() {
    let scenario = Scenario::new();
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        None,
    );

    let path = scenario.path("home/.thirdshift/credentials.toml");
    for part in [
        "no Resend API key. Either:",
        "run `thirdshift setup`",
        &format!("add it to {} (mode 600):", path.display()),
        "key = \"re_...\"",
        "set RESEND_API_KEY in the environment the Ticket run starts from",
    ] {
        scenario.assert_rejected_before_any_work(&result, part);
    }
    assert!(resend.requests().is_empty());
}

#[test]
fn broken_credentials_stop_a_run_that_asks_for_a_notification_before_any_work() {
    // One way to break them end to end; the key lookup's unit tests take the
    // rest.
    let scenario = Scenario::new();
    let path = scenario.credentials_are("[resend]\nkye = \"re_file_456\"\n");
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        None,
    );

    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    for part in ["resend.kye", &path.display().to_string()] {
        scenario.assert_rejected_before_any_work(&result, part);
    }
    assert!(scenario.gh_calls().is_empty(), "{:?}", scenario.gh_calls());
    assert!(resend.requests().is_empty());
}

#[test]
fn credentials_others_can_read_still_send_the_notification_with_a_warning() {
    let scenario = Scenario::new();
    let path = scenario.credentials_are(CREDENTIALS);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "--email", "me@example.com"],
        None,
    );

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(
        the_one_request(&resend).authorization.as_deref(),
        Some("Bearer re_file_456")
    );
    let warning = result
        .stderr
        .lines()
        .find(|line| line.contains("warning:"))
        .unwrap_or_else(|| panic!("no warning in stderr: {}", result.stderr));
    assert_contains(warning, &format!("chmod 600 {}", path.display()));
}

#[test]
fn a_run_without_a_notification_ignores_broken_credentials() {
    let scenario = Scenario::new();
    scenario.credentials_are("[resend]\nkye = \"re_file_456\"\n");
    scenario.agent_does(AGENT_OPENS_PR);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(&scenario, &resend, &[&scenario.issue_url(7)], None);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert!(!result.stderr.contains("Credentials"), "{}", result.stderr);
    assert!(resend.requests().is_empty());
}

#[test]
fn help_version_and_update_never_read_the_credentials() {
    // One run of each command, as each is a behavior of its own.
    let scenario = Scenario::new();
    scenario.credentials_are("[resend]\nkye = \"re_file_456\"\n");

    for command in ["help", "version"] {
        let result = scenario.run(&[command]);

        assert_eq!(result.code, Some(0), "{command}: {}", result.stderr);
        assert_eq!(result.stderr, "", "{command}");
    }
    let result = scenario.run(&["update"]);
    assert!(!result.stderr.contains("Credentials"), "{}", result.stderr);
}

#[test]
fn a_notification_names_muses_retained_models() {
    let scenario = Scenario::new();
    let directory = scenario.path("home/.local/share/muse/sessions/2026/10/06/fake-muse-1");
    scenario.agent_does(&format!(r#"
mkdir -p '{}'
cat > '{}/session.jsonl' <<'RETAINED'
{{"stream":{{"id":"fake-muse-1"}},"payload":{{"kind":"run","event":{{"kind":"model_completed","model":"muse-retained-model"}}}}}}
RETAINED
{AGENT_OPENS_PR}
"#, directory.display(), directory.display()));
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut environment = env(&resend, Some(KEY));
    environment.push(("FAKE_MUSE_NO_LOG", "1"));
    let result = scenario.run_with_env(
        &[
            &scenario.issue_url(7),
            "harness",
            "muse",
            "email",
            "me@example.com",
        ],
        &environment,
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_contains(
        text(&the_one_request(&resend)),
        "- implement: muse · muse-retained-model (reported) · session effort: default effort",
    );
}

#[test]
fn a_notification_names_opencodes_retained_models() {
    let scenario = Scenario::new();
    scenario.agent_does(AGENT_OPENS_PR);
    let script = scenario.path("replace-export.sh");
    std::fs::write(&script, format!(r#"
cat > '{}' <<'RETAINED'
{{"info":{{"outcome":"succeeded"}},"messages":[{{"type":"assistant","model":{{"providerID":"provider","id":"retained-model"}},"content":[]}}]}}
RETAINED
"#, scenario.path("opencode-calls.fake-opencode-1.export.json").display())).unwrap();
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut environment = env(&resend, Some(KEY));
    environment.push(("FAKE_OPENCODE_EXPORT_SCRIPT", script.to_str().unwrap()));
    let result = scenario.run_with_env(
        &[
            &scenario.issue_url(7),
            "harness",
            "opencode",
            "email",
            "me@example.com",
        ],
        &environment,
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_contains(
        text(&the_one_request(&resend)),
        "- implement: opencode · provider/retained-model (reported) · session effort: default effort",
    );
}

#[test]
fn failure_reports_distinguish_remote_local_and_absent_work() {
    for preservation in ["remote", "local", "none"] {
        let scenario = Scenario::new();
        if preservation == "local" {
            scenario.repo_has_hook(&scenario.origin_dir(), "pre-receive", "#!/bin/sh\nexit 1\n");
        }
        scenario.agent_does(if preservation == "none" {
            "exit 3\n"
        } else {
            "echo unfinished > wip.txt\nexit 3\n"
        });
        let resend = ResendStandIn::replying(200, ACCEPTED);
        let result = run(
            &scenario,
            &resend,
            &[&scenario.issue_url(7), "email", "me@example.com"],
            Some(KEY),
        );
        assert_eq!(result.code, Some(1), "{}", result.stderr);
        let request = the_one_request(&resend);
        let notification = text(&request);
        let expected = match preservation {
            "remote" => "Preserved: remotely on issue-7",
            "local" => "Preserved: work may exist only locally on issue-7",
            _ => "Preserved: no work preserved",
        };
        for output in [&*result.stderr, notification] {
            assert_contains(output, expected);
            assert_contains(output, "Stopped at: Implementation");
            assert_contains(output, "claude exited 3");
            assert_contains(
                output,
                "Recovery: thirdshift https://github.com/acme/widgets/issues/7 --no-merge",
            );
            if preservation == "local" {
                assert_contains(
                    output,
                    scenario.path("work/widgets-issue-7").to_str().unwrap(),
                );
                assert_contains(
                    output,
                    "Before retrying: inspect and publish the retained work",
                );
            }
        }
    }
}

#[test]
fn delivery_failures_name_the_stopped_stage_in_terminal_and_notification() {
    for stage in ["Repair", "CI watching", "Self-merge", "Security review"] {
        let scenario = Scenario::new();
        let setup = match stage {
            "Repair" => {
                "gh fake checks \"$(git rev-parse HEAD)\" '[{\"name\":\"test\",\"conclusion\":\"failure\"}]'\n"
            }
            "CI watching" => "gh fake fails 'api --paginate --jq .check_runs[]'\n",
            "Security review" => "",
            _ => "gh fake refuse-merges 1 'Merge commits are not allowed'\n",
        };
        scenario.agent_does(&format!("{AGENT_OPENS_PR}{setup}"));
        scenario.agent_does_in_session(2, "exit 3\n");
        let resend = ResendStandIn::replying(200, ACCEPTED);
        let result = run(
            &scenario,
            &resend,
            &[
                &scenario.issue_url(7),
                "merge",
                "email",
                "me@example.com",
                if stage == "Security review" {
                    "security-review"
                } else {
                    "no-security-review"
                },
            ],
            Some(KEY),
        );
        assert_eq!(result.code, Some(1), "{}", result.stderr);
        let request = the_one_request(&resend);
        let expected = format!("Stopped at: {stage}");
        assert_contains(&result.stderr, &expected);
        assert_contains(text(&request), &expected);
        assert_contains(text(&request), "Pull request:");
        assert_contains(text(&request), "Command log:");
    }
}

#[test]
fn a_dropped_stream_while_selecting_the_issue_branch_is_retried_without_a_failure() {
    let scenario = Scenario::new();
    scenario.agent_does(AGENT_OPENS_PR);
    // Origin drops the first connection, as an HTTP/2 stream can.
    let connections = scenario.path("connections");
    let upload_pack = scenario.path("upload-pack");
    support::write_executable(
        &upload_pack,
        &format!(
            "#!/bin/sh\n\
             if [ ! -e '{0}' ]; then\n\
             touch '{0}'\n\
             printf '%s\\n' 'error: RPC failed; curl 16 Error in the HTTP2 framing layer' \
             'fatal: expected flush after ref listing' >&2\n\
             exit 128\n\
             fi\n\
             exec git upload-pack \"$@\"\n",
            connections.display()
        ),
    );
    scenario.launch_git(&[
        "config",
        "remote.origin.uploadpack",
        &upload_pack.display().to_string(),
    ]);
    let resend = ResendStandIn::replying(200, ACCEPTED);

    let result = run(
        &scenario,
        &resend,
        &[&scenario.issue_url(7), "email", "me@example.com"],
        Some(KEY),
    );

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    // A dropped stream is a closed connection, so the read waits for it.
    assert!(
        result.stderr.contains(
            "GitHub could not be reached (git ls-remote: connection closed); trying again"
        ),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("GitHub reachable again after"),
        "{}",
        result.stderr
    );
    assert_eq!(scenario.claude_calls()[0]["branch"], "issue-7");
    let request = the_one_request(&resend);
    assert!(
        text(&request).starts_with("Result:       ready for review\n"),
        "{}",
        text(&request)
    );
}
