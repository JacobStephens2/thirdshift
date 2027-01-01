//! Plan usage: running sessions record subscription Harnesses' windows and
//! limits in `~/.thirdshift/plan-usage.json`, `thirdshift plan-usage` adds
//! official non-billed reads at most once a minute and shows the User
//! config's routes, `--clear` forgets cooldowns, and headless agy keeps to
//! included usage unless its route allows credits.

mod support;

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::Scenario;

/// The agent commits its work and opens a PR.
const OPENS_PR: &str = r#"
echo "feature" > feature.txt
git add feature.txt
git commit -q -m "Add feature"
gh pr create --base main --head issue-7 --title "Add feature" --body "Closes #7"
"#;

/// A future Unix time, so a recorded reset is still ahead.
const RESET: i64 = 4_000_000_000;

/// Replace the fake `name` on the scenario's PATH with a bash script.
fn scripted(scenario: &Scenario, name: &str, body: &str) {
    let path = scenario.path("bin").join(name);
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, format!("#!/bin/bash\n{body}")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Take the fake `name` off the scenario's PATH.
fn uninstalled(scenario: &Scenario, name: &str) {
    std::fs::remove_file(scenario.path("bin").join(name)).unwrap();
}

fn plan_usage(scenario: &Scenario, args: &[&str]) -> Value {
    let mut all = vec!["plan-usage", "--json"];
    all.extend(args);
    let result = scenario.run(&all);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    serde_json::from_str(&result.stdout).unwrap()
}

fn row<'a>(view: &'a Value, harness: &str) -> &'a Value {
    view["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["harness"] == harness)
        .unwrap_or_else(|| panic!("no {harness} row: {view:#}"))
}

fn harnesses(view: &Value) -> Vec<&str> {
    view["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["harness"].as_str().unwrap())
        .collect()
}

fn window<'a>(row: &'a Value, name: &str) -> &'a Value {
    row["windows"]
        .as_array()
        .unwrap_or_else(|| panic!("no windows: {row:#}"))
        .iter()
        .find(|window| window["name"] == name)
        .unwrap_or_else(|| panic!("no {name} window: {row:#}"))
}

#[test]
fn interrupting_a_local_refresh_stops_the_probes_and_keeps_saved_plan_usage() {
    let scenario = Scenario::new();
    scenario.plan_usage_is(json!({"claude": {
        "observed_at": "2020-01-01T00:00:00Z",
        "read_at": "2020-01-01T00:00:00Z",
        "windows": [{"name": "five_hour", "used_percent": 73.0}],
        "cooldown": {
            "window": "five_hour", "since": "2020-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"
        }
    }}));
    let snapshot = scenario.path("home/.thirdshift/plan-usage.json");
    let saved = std::fs::read(&snapshot).unwrap();
    scripted(
        &scenario,
        "muse",
        r#"
[ "$1" = serve ] || exit 2
read -r request
printf '%s\n' '{"id":1,"result":{"usage":{"window":{"usedPercent":88}}}}'
set -m
sleep 30 &
printf '%s\n%s\n' "$$" "$!" > "$PROBE_DIR/muse-pids"
: > "$PROBE_DIR/muse-started"
wait
"#,
    );
    scripted(
        &scenario,
        "claude",
        r#"
[ "$*" = 'auth status --json' ] || exit 2
until [ -e "$PROBE_DIR/muse-started" ]; do sleep 0.01; done
set -m
sleep 30 &
printf '%s\n%s\n' "$$" "$!" > "$PROBE_DIR/claude-pids"
: > "$PROBE_DIR/claude-started"
wait
"#,
    );
    let mut run = scenario.run_until(
        &["plan-usage", "--local", "--json"],
        &[("PROBE_DIR", scenario.path(".").to_str().unwrap())],
        "claude-started",
    );
    let started = Instant::now();
    run.signal("INT");
    let result = run.finish();

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(result.stderr.contains("interrupted"), "{}", result.stderr);
    assert!(result.stdout.is_empty(), "{}", result.stdout);
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "{}",
        result.stderr
    );
    for file in ["claude-pids", "muse-pids"] {
        for pid in std::fs::read_to_string(scenario.path(file))
            .unwrap()
            .lines()
        {
            let pid = pid.parse::<libc::pid_t>().unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            // SAFETY: signal 0 only checks the fixture PID.
            while unsafe { libc::kill(pid, 0) } == 0 {
                assert!(Instant::now() < deadline, "probe process {pid} survived");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    assert_eq!(std::fs::read(&snapshot).unwrap(), saved);

    readable_fakes(&scenario, 25);
    assert_eq!(
        row(&plan_usage(&scenario, &["--local"]), "muse")["windows"][0]["used_percent"],
        25.0
    );
    assert_eq!(reads(&scenario, "claude"), 1);
}

#[test]
fn sessions_record_claude_windows_at_every_utilization_and_codex_token_counts() {
    for (harness, events) in [
        (
            "claude",
            vec![
                json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed",
                    "rateLimitType": "five_hour", "utilization": 0.12, "resetsAt": RESET}}),
                json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed_warning",
                    "rateLimitType": "seven_day", "utilization": 0.91, "resetsAt": RESET}}),
            ],
        ),
        (
            "codex",
            vec![json!({"type": "token_count", "rate_limits": {
                "primary": {"used_percent": 7.0, "window_minutes": 300, "resets_at": RESET},
                "secondary": {"used_percent": 95.0, "window_minutes": 10080, "resets_at": RESET}
            }})],
        ),
    ] {
        let scenario = Scenario::new();
        let echoes: String = events
            .iter()
            .map(|event| format!("echo '{event}'\n"))
            .collect();
        scenario.agent_does(&format!("{echoes}{OPENS_PR}"));
        let result = scenario.run(&[&scenario.issue_url(7), "--harness", harness]);
        assert_eq!(result.code, Some(0), "{harness}: {}", result.stderr);

        let view = plan_usage(&scenario, &[]);
        let row = row(&view, harness);
        assert_eq!(row["source"], "session", "{harness}: {row:#}");
        assert!(row["cooldown"].is_null(), "{harness}: {row:#}");
        if harness == "claude" {
            assert_eq!(window(row, "five_hour")["used_percent"], json!(12.0));
            assert_eq!(window(row, "five_hour")["status"], "allowed");
            assert_eq!(window(row, "seven_day")["used_percent"], json!(91.0));
        } else {
            assert_eq!(window(row, "primary")["used_percent"], json!(7.0));
            assert_eq!(window(row, "primary")["duration_minutes"], json!(300));
            assert_eq!(window(row, "secondary")["used_percent"], json!(95.0));
        }
    }
}

#[test]
fn muse_saves_the_subscription_reset_from_its_own_terminal_failure() {
    let scenario = Scenario::new();
    let failure = json!({"payload_type": "run.terminal.failed", "payload": {
        "reason": "API error 429: Subscription quota exhausted. Your usage window resets at 2096-10-02T07:06:40Z. (rate_limit_error)"
    }});
    scenario.agent_does(&format!("echo '{failure}'\nexit 1\n"));
    let result = scenario.run(&[&scenario.issue_url(7), "--harness", "muse"]);
    assert_ne!(result.code, Some(0), "{}", result.stderr);
    let saved = scenario.saved_plan_usage();
    let cooldown = &saved["harnesses"]["muse"]["cooldown"];
    assert_eq!(cooldown["until"], "2096-10-02T07:06:40Z");
    assert!(cooldown["backoff_minutes"].is_null());
}

#[test]
fn muse_ignores_subscription_errors_in_tool_failures_and_agent_output() {
    let scenario = Scenario::new();
    scenario.plan_usage_is(json!({"muse": {}}));
    let reason = "API error 429: Subscription quota exhausted. Your usage window resets at 2096-10-02T07:06:40Z. (rate_limit_error)";
    let tool = json!({"payload_type": "task.lifecycle.failed", "payload": {
        "event": {"task_kind": "tool.bash", "task_id": "t", "reason": reason}
    }});
    let output = json!({"payload_type": "run.output.delta", "payload": {"text": reason}});
    scenario.agent_does(&format!("echo '{tool}'\necho '{output}'\n{OPENS_PR}"));
    let result = scenario.run(&[&scenario.issue_url(7), "--harness", "muse"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(scenario.saved_plan_usage()["harnesses"]["muse"]["cooldown"].is_null());
}

#[test]
fn terminal_usage_limits_record_a_cooldown_on_every_subscription_harness() {
    let claude = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected",
        "rateLimitType": "seven_day", "resetsAt": RESET, "overageStatus": "rejected"}});
    let grok = json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
        "errors": ["usage limit reached for your plan"]});
    let muse = json!({"payload_type": "run.terminal.failed", "payload": {"reason": "usage limit exceeded"}});
    let agy =
        json!({"event": "result", "result": {"status": "ERROR", "error": "usage limit exceeded"}});
    for (harness, script) in [
        ("claude", format!("echo '{claude}'\nexit 1\n")),
        (
            "codex",
            "echo \"You've hit your usage limit.\" > \"$FAKE_CODEX_ERROR\"\nexit 1\n".to_string(),
        ),
        ("grok", format!("echo '{grok}'\nexit 1\n")),
        ("muse", format!("echo '{muse}'\nexit 1\n")),
        ("agy", format!("echo '{agy}'\nexit 1\n")),
    ] {
        let scenario = Scenario::new();
        scenario.agent_does(&script);
        let result = scenario.run(&[&scenario.issue_url(7), "--harness", harness]);
        assert_ne!(result.code, Some(0), "{harness}: {}", result.stderr);

        let saved = scenario.saved_plan_usage();
        let cooldown = &saved["harnesses"][harness]["cooldown"];
        assert!(cooldown.is_object(), "{harness}: {saved:#}");
        if harness == "claude" {
            assert_eq!(cooldown["window"], "seven_day");
            assert_eq!(cooldown["overage"], "rejected");
            assert_eq!(cooldown["until"], "2096-10-02T07:06:40Z");
            assert!(cooldown["backoff_minutes"].is_null());
        } else {
            assert_eq!(
                cooldown["backoff_minutes"],
                json!(60),
                "{harness}: {saved:#}"
            );
        }
        let view = plan_usage(&scenario, &[]);
        assert!(
            row(&view, harness)["cooldown"].is_object(),
            "{harness}: {view:#}"
        );
    }
}

/// A fake `codex app-server` and `muse serve` answering one JSON-RPC
/// request per line, and a `claude auth status --json`, each counting its
/// reads in `reads.<cli>`.
fn readable_fakes(scenario: &Scenario, muse_used: u64) {
    let reads = scenario.path("reads");
    let codex = json!({"id": 1, "result": {
        "accountId": "acct-7", "planType": "pro", "ordinaryUsageAllowed": true,
        "rateLimits": {
            "primary": {"usedPercent": 87, "windowDurationMins": 10080, "resetsAt": RESET},
            "secondary": {"usedPercent": 20, "windowDurationMins": 300, "resetsAt": RESET}
        },
        "credits": {"hasCredits": true, "balance": "28719.46"}
    }});
    scripted(
        scenario,
        "codex",
        &format!(
            "[ \"$1\" = app-server ] || exit 2\necho read >> '{reads}.codex'\n\
             while read -r line; do\n  case \"$line\" in\n    *account/rateLimits/read*) echo '{codex}' ;;\n  esac\ndone\n",
            reads = reads.display()
        ),
    );
    let usage = json!({"id": 1, "result": {"usage": {"tier": "pro", "observedAtMs": 1_700_000_000_000_i64,
        "window": {"usedPercent": muse_used, "resetsAtMs": RESET * 1000, "windowDurationMins": 300},
        "weekly": {"usedPercent": 64, "resetsAtMs": RESET * 1000}}}});
    let account = json!({"id": 2, "result": {"state": "accountLogin", "label": "muse-me", "credentialRequired": true}});
    scripted(
        scenario,
        "muse",
        &format!(
            "[ \"$1\" = serve ] || exit 2\necho read >> '{reads}.muse'\n\
             while read -r line; do\n\
               case \"$line\" in\n\
                 *'\"jsonrpc\":\"2.0\"'*) ;;\n\
                 *) echo '{{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{{\"code\":-32600,\"message\":\"missing or invalid jsonrpc member\"}}}}'; exit 0 ;;\n\
               esac\n\
               case \"$line\" in\n\
                 *usage/read*) echo '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}' ;;\n\
                 *usage/refresh*) echo '{usage}' ;;\n\
                 *account/read*) echo '{account}' ;;\n\
               esac\n\
             done\n",
            reads = reads.display()
        ),
    );
    let status = json!({"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "max",
        "planTier": "default_claude_max_20x", "orgId": "org-7", "email": "me@example.com"});
    scripted(
        scenario,
        "claude",
        &format!(
            "[ \"$*\" = 'auth status --json' ] || exit 2\necho read >> '{reads}.claude'\necho '{status}'\n",
            reads = reads.display()
        ),
    );
}

fn reads(scenario: &Scenario, cli: &str) -> usize {
    std::fs::read_to_string(scenario.path(&format!("reads.{cli}")))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

#[test]
fn plan_usage_reads_agy_windows_by_model_group_and_reports_grok_as_passive() {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\nroutes = ['agy', 'grok']\n");
    scripted(
        &scenario,
        "agy",
        r#"[ "$*" = '-p /usage --output-format json --sandbox --settings {"useG1Credits":false}' ] || exit 2
cat <<'JSON'
{"status":"SUCCESS","num_turns":0,"usage":{"input_tokens":0,"output_tokens":0,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":0},"command":{"name":"usage","data":{"groups":[
  {"name":"Gemini Models","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.25,"reset_time":"2096-10-02T07:06:40Z"},{"id":"gemini-5h","window":"5h","remaining_fraction":0.5,"reset_time":"2096-10-02T03:06:40Z"}]},
  {"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":0,"reset_time":"2096-10-03T07:06:40Z"}]}
]}}}
JSON
"#,
    );
    let view = plan_usage(&scenario, &[]);
    let agy = row(&view, "agy");
    assert_eq!(agy["routes"][0]["availability"], "available");
    let windows = agy["windows"].as_array().expect("agy Plan windows");
    let windows: Vec<_> = windows
        .iter()
        .map(|window| {
            (
                window["model_group"].as_str().unwrap(),
                window["name"].as_str().unwrap(),
                window["used_percent"].as_f64().unwrap(),
                window["resets_at"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        windows,
        [
            ("Gemini Models", "weekly", 75.0, "2096-10-02T07:06:40Z"),
            ("Gemini Models", "5h", 50.0, "2096-10-02T03:06:40Z"),
            (
                "Claude and GPT models",
                "weekly",
                100.0,
                "2096-10-03T07:06:40Z"
            ),
        ]
    );
    assert_eq!(row(&view, "grok")["usage_read_available"], false);
    for args in [&["plan-usage"][..], &["plan-usage", "--fleet"][..]] {
        let result = scenario.run(args);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        for text in [
            "Gemini Models · weekly: 75% used, resets",
            "Gemini Models · 5h: 50% used, resets",
            "Claude and GPT models · weekly: 100% used, resets",
            "no usage read available",
        ] {
            assert!(result.stdout.contains(text), "{}", result.stdout);
        }
    }
    let fleet = plan_usage(&scenario, &["--fleet"]);
    assert_eq!(row(&fleet, "grok")["usage_read_available"], false);
}

#[test]
fn agy_plan_usage_keeps_windows_without_reset_times() {
    for (case, reset_time, expected_error) in [
        ("Unix epoch", Some(json!("1970-01-01T00:00:00Z")), None),
        (
            "malformed",
            Some(json!("not a timestamp")),
            Some("agy /usage returned an invalid reset time"),
        ),
        ("missing", None, None),
        ("null", Some(Value::Null), None),
    ] {
        let scenario = Scenario::new();
        scenario.user_config_is("[harness]\nroutes = ['agy']\n");
        let reset = "2096-10-02T07:06:40Z";
        let mut unused = json!({"window":"5h","remaining_fraction":1.0});
        if let Some(reset_time) = reset_time {
            unused["reset_time"] = reset_time;
        }
        let answer =
            json!({"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[
                {"name":"Gemini Models","buckets":[
                    {"window":"weekly","remaining_fraction":0.75,"reset_time":reset}, unused
                ]}
            ]}}})
            .to_string();
        let result = scenario.run_with_env(
            &["plan-usage", "--json"],
            &[("FAKE_AGY_PLAN_USAGE", &answer)],
        );
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        let view = serde_json::from_str(&result.stdout).unwrap();
        let agy = row(&view, "agy");
        assert_eq!(agy["read_error"], json!(expected_error), "{case}: {agy:#}");
        if expected_error.is_some() {
            assert_eq!(agy["windows"], Value::Null);
        } else {
            assert_eq!(agy["windows"].as_array().unwrap().len(), 2, "{case}");
            assert_eq!(window(agy, "weekly")["resets_at"], reset, "{case}");
            let unused = window(agy, "5h");
            assert_eq!(unused["used_percent"], 0.0, "{case}");
            assert_eq!(unused["resets_at"], Value::Null, "{case}");
        }
    }
}

#[test]
fn claude_reads_session_and_weekly_windows_with_model_scope_and_reset_times() {
    use chrono::{TimeDelta, Utc};

    let scenario = Scenario::new();
    scenario.user_config_is(
        "[harness]\nroutes = ['claude', { harness = 'claude', model = 'fable' }, 'grok']\n\
         [harness.claude]\nmodel = 'claude-sonnet-5-5'\n",
    );
    let short = Utc::now() + TimeDelta::hours(1);
    let weekly = short
        .date_naive()
        .succ_opt()
        .unwrap()
        .and_hms_opt(20, 59, 0)
        .unwrap()
        .and_utc();
    let answer = json!({"type":"result", "subtype":"success", "num_turns":0, "total_cost_usd":0,
        "result": format!("You are currently using your subscription to power your Claude Code usage\n\n\
            Current session: 41% used · resets {} (UTC)\n\
            Current week (all models): 26% used · resets {} (UTC)\n\
            Current week (Fable): 100% used · resets {} (UTC)\n\n\
            What's contributing to your usage?\nApproximate · sessions on this machine only",
            short.format("%-I:%M%P"), weekly.format("%b %-d, %-I:%M%P"), weekly.format("%b %-d at %-I:%M%P"))}).to_string();
    let text = scenario.run_with_env(&["plan-usage"], &[("FAKE_CLAUDE_PLAN_USAGE", &answer)]);
    assert_eq!(text.code, Some(0), "{}", text.stderr);
    for line in [
        "five_hour: 41% used, resets",
        "seven_day: 26% used, resets",
        "Fable · seven_day_fable: 100% used, resets",
    ] {
        assert!(text.stdout.contains(line), "{}", text.stdout);
    }
    let view = plan_usage(&scenario, &[]);
    let claude = row(&view, "claude");
    assert_eq!(claude["account"]["signed_in"], true);
    assert_eq!(claude["routes"][1]["availability"], "available");
    assert_eq!(claude["routes"][2]["availability"], "at_ceiling");
    assert_eq!(
        window(claude, "five_hour")["resets_at"],
        short.format("%Y-%m-%dT%H:%M:00Z").to_string()
    );
    assert_eq!(
        window(claude, "seven_day")["resets_at"],
        weekly.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    );
}

#[test]
fn claude_reads_plan_windows_with_extra_usage_segments() {
    use chrono::{TimeZone, Utc};
    use chrono_tz::America::New_York;

    let local_date = Utc::now()
        .with_timezone(&New_York)
        .date_naive()
        .succ_opt()
        .unwrap();
    let local_reset = New_York
        .from_local_datetime(&local_date.and_hms_opt(21, 0, 0).unwrap())
        .single()
        .unwrap();
    let reset = format!(
        "resets {} (America/New_York)",
        local_reset.format("%b %-d, %-I:%M%P")
    );
    let reset_without_minutes = format!(
        "resets {} (America/New_York)",
        local_reset.format("%b %-d, %-I%P")
    );
    let expected_reset = json!(local_reset.to_utc());
    for (line, name, percent, expected_reset) in [
        (
            format!("Current week (all models): 46% used · {reset}"),
            "seven_day",
            46.0,
            &expected_reset,
        ),
        (
            format!("Current week (all models): 46% used · day 4 of 7 · {reset}"),
            "seven_day",
            46.0,
            &expected_reset,
        ),
        (
            format!("Current week (all models): 46% used · {reset_without_minutes}"),
            "seven_day",
            46.0,
            &expected_reset,
        ),
        (
            format!("Current week (all models): 46% used · day 4 of 7 · {reset_without_minutes}"),
            "seven_day",
            46.0,
            &expected_reset,
        ),
        (
            format!("Current session: 41% used · in progress · another detail · {reset}"),
            "five_hour",
            41.0,
            &expected_reset,
        ),
        (
            "Current session: 41% used".into(),
            "five_hour",
            41.0,
            &Value::Null,
        ),
    ] {
        let scenario = Scenario::new();
        let answer = json!({"type":"result", "subtype":"success", "num_turns":0,
            "total_cost_usd":0, "result":line})
        .to_string();
        let result = scenario.run_with_env(
            &["plan-usage", "--json"],
            &[("FAKE_CLAUDE_PLAN_USAGE", &answer)],
        );
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        let view = serde_json::from_str(&result.stdout).unwrap();
        let claude = row(&view, "claude");
        assert_eq!(claude["read_error"], Value::Null, "{line}");
        let window = window(claude, name);
        assert_eq!(window["used_percent"], percent, "{line}");
        assert_eq!(&window["resets_at"], expected_reset, "{line}");
    }
}

#[test]
fn malformed_and_billed_plan_usage_reads_keep_windows_and_billed_reads_stay_disabled() {
    for (harness, malformed, billed) in [
        (
            "claude",
            json!({"type":"result","subtype":"success","num_turns":0,
            "result":"Current session: 76% used\nCurrent week (all models): about 8 percent"}),
            json!({"type":"result","subtype":"success","num_turns":1,"result":"Current session: 99% used"}),
        ),
        (
            "agy",
            json!({"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.25,"reset_time":"2096-10-02T07:06:40Z"},
            {"window":"5h","remaining_fraction":1.25,"reset_time":"2096-10-02T03:06:40Z"}]}]}}}),
            json!({"status":"SUCCESS","num_turns":0,"usage":{"input_tokens":17,"output_tokens":2}}),
        ),
    ] {
        let scenario = Scenario::new();
        scenario.user_config_is(&format!("[harness]\ndefault = '{harness}'\n"));
        let attempts = scenario.path(&format!("reads.{harness}"));
        let answer = scenario.path("usage-answer.json");
        let usage = match harness {
            "claude" => "-p /usage --output-format json --tools  --strict-mcp-config",
            _ => "-p /usage --output-format json --sandbox --settings {\"useG1Credits\":false}",
        };
        scripted(
            &scenario,
            harness,
            &format!(
                "[ \"$*\" = '{usage}' ] || exit 2\necho read >> '{}'\ncat '{}'\n",
                attempts.display(),
                answer.display(),
            ),
        );
        let windows =
            json!([{"name":"weekly","used_percent":64.0,"resets_at":"2096-10-02T07:06:40Z"}]);
        let snapshot = |read_at: &str| json!({"observed_at":"2020-01-01T00:00:00Z","read_at":read_at,"windows":windows});
        scenario.plan_usage_is(json!({harness: snapshot("2020-01-01T00:00:00Z")}));
        std::fs::write(&answer, malformed.to_string()).unwrap();
        let view = plan_usage(&scenario, &[]);
        let state = row(&view, harness);
        assert!(state["read_error"].is_string(), "{state:#}");
        assert_eq!(state["windows"], windows);
        assert_eq!(reads(&scenario, harness), 1);

        // An ordinary failure observes the view freshness window, then retries.
        plan_usage(&scenario, &[]);
        assert_eq!(reads(&scenario, harness), 1);
        scenario.plan_usage_is(json!({harness: snapshot("2020-01-01T00:00:00Z")}));
        std::fs::write(&answer, billed.to_string()).unwrap();
        let view = plan_usage(&scenario, &[]);
        let state = row(&view, harness);
        assert!(
            state["read_error"]
                .as_str()
                .unwrap()
                .contains("ran a model turn"),
            "{state:#}"
        );
        assert_eq!(state["windows"], windows);
        assert_eq!(reads(&scenario, harness), 2);

        let mut saved = scenario.saved_plan_usage();
        saved["harnesses"][harness]["read_at"] = json!("2020-01-01T00:00:00Z");
        std::fs::write(
            scenario.path("home/.thirdshift/plan-usage.json"),
            saved.to_string(),
        )
        .unwrap();
        plan_usage(&scenario, &[]);
        assert_eq!(reads(&scenario, harness), 2);
    }
}

#[test]
fn pickup_routes_using_agy_windows_even_when_a_reset_is_missing() {
    for (remaining, expected) in [(0.56, "agy"), (0.55, "grok")] {
        let scenario = Scenario::new();
        scenario.user_config_is(
            "[harness]\nroutes = [{ harness = 'agy', max_utilization = 45 }, 'grok']\n\
             [harness.agy]\nmodel = 'Gemini 3.8 Flash (Low)'\n",
        );
        scenario.issue_is(7, "OPEN");
        scenario.issue_labelled(7, &["ready-for-agent"]);
        scenario.agent_does(OPENS_PR);
        let answer = json!({"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"window":"weekly","remaining_fraction":remaining,"reset_time":"2096-10-02T07:06:40Z"},
                {"window":"5h","remaining_fraction":1.0}
            ]},
            {"name":"Claude and GPT models","buckets":[{"window":"weekly","remaining_fraction":0,"reset_time":"2096-10-03T07:06:40Z"}]}
        ]}}}).to_string();
        let result = scenario.run_with_env(&["pickup"], &[("FAKE_AGY_PLAN_USAGE", &answer)]);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert_eq!(
            scenario
                .agy_calls()
                .iter()
                .any(|call| call["prompt"].is_string()),
            expected == "agy",
            "{}",
            result.stderr
        );
        assert_eq!(
            scenario
                .grok_calls()
                .iter()
                .any(|call| call["prompt"].is_string()),
            expected == "grok",
            "{}",
            result.stderr
        );
    }
}

fn claude_usage_test_case(scenario: &Scenario, answer: &Value, exit: u8) -> Value {
    scenario.plan_usage_is(json!({"claude": {"windows": [{"name": "five_hour", "used_percent": 12.0}], "observed_at": "2020-01-01T00:00:00Z"}}));
    scripted(
        scenario,
        "claude",
        &format!(
            "if [ \"$1\" = auth ]; then printf '%s\\n' '{{\"loggedIn\":true}}'; exit; fi\nprintf '%s\\n' '{}'\nexit {exit}\n",
            answer
        ),
    );
    plan_usage(scenario, &[])
}

#[test]
fn malformed_claude_usage_segment_keeps_saved_plan_windows() {
    let scenario = Scenario::new();
    let view = claude_usage_test_case(
        &scenario,
        &json!({
            "type": "result",
            "subtype": "success",
            "num_turns": 0,
            "result": "Current session: 76% used ·  · resets 9:00pm (UTC)"
        }),
        0,
    );
    let claude = row(&view, "claude");
    assert_eq!(
        window(claude, "five_hour")["used_percent"],
        12.0,
        "{claude:#}"
    );
    assert!(
        claude["read_error"]
            .as_str()
            .is_some_and(|error| error.contains("unrecognized claude /usage window text")),
        "{claude:#}"
    );
}

#[test]
fn slash_read_rejects_claude_model_activity() {
    let scenario = Scenario::new();
    let view = claude_usage_test_case(
        &scenario,
        &json!({"type":"result", "subtype":"success", "is_error":false, "num_turns":0, "total_cost_usd":0, "usage":{"input_tokens":0}, "modelUsage":{"claude-sonnet-test":{"inputTokens":50,"costUSD":0.02}}, "result":"Current session: 95% used"}),
        0,
    );
    let claude = row(&view, "claude");
    assert_eq!(
        window(claude, "five_hour")["used_percent"],
        12.0,
        "{claude:#}"
    );
    assert!(
        claude["read_error"]
            .as_str()
            .is_some_and(|error| error.contains("read disabled")),
        "{claude:#}"
    );
}

#[test]
fn claude_auth_refresh_survives_disabled_usage_read() {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\ndefault = 'claude'\n");
    let auth = scenario.path("auth.json");
    let attempts = scenario.path("reads.claude");
    scripted(
        &scenario,
        "claude",
        &format!(
            r#"
case "$*" in
  'auth status --json') /bin/cat '{}' ;;
  '-p /usage --output-format json --tools  --strict-mcp-config')
    echo read >> '{}'
    echo '{{"type":"result","subtype":"success","num_turns":1}}' ;;
  *) exit 2 ;;
esac
"#,
            auth.display(),
            attempts.display()
        ),
    );
    std::fs::write(&auth, r#"{"loggedIn":false}"#).unwrap();
    let first = plan_usage(&scenario, &[]);
    assert_eq!(row(&first, "claude")["account"]["signed_in"], false);
    assert_eq!(reads(&scenario, "claude"), 1);
    assert!(
        row(&first, "claude")["read_error"]
            .as_str()
            .unwrap()
            .contains("ran a model turn")
    );

    std::fs::write(&auth, r#"{"loggedIn":true}"#).unwrap();
    let mut saved = scenario.saved_plan_usage();
    saved["harnesses"]["claude"]["read_at"] = json!("2020-01-01T00:00:00Z");
    std::fs::write(
        scenario.path("home/.thirdshift/plan-usage.json"),
        saved.to_string(),
    )
    .unwrap();
    let second = plan_usage(&scenario, &[]);
    assert_eq!(reads(&scenario, "claude"), 1);
    assert_eq!(row(&second, "claude")["account"]["signed_in"], true);
}

#[test]
fn slash_usage_reads_grant_no_tools_mcp_or_credits() {
    // A /usage read is a status check, never an agent turn. If a CLI
    // version treats "/usage" as an ordinary prompt, the invocation
    // itself must deny the model tools, MCP servers and paid credits:
    // the zero-turn check runs only after the CLI has answered, so it
    // cannot undo a turn the flags allowed.
    for (harness, answer) in [
        (
            "claude",
            json!({"type":"result","subtype":"success","num_turns":0,"result":"Current session: 22% used"}),
        ),
        (
            "agy",
            json!({"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.5,"reset_time":"2096-10-02T07:06:40Z"}]}]}}}),
        ),
    ] {
        let required: &[&str] = match harness {
            "claude" => &["--tools", "--strict-mcp-config"],
            _ => &["--sandbox", "useG1Credits"],
        };
        let scenario = Scenario::new();
        scenario.user_config_is(&format!("[harness]\ndefault = '{harness}'\n"));
        let record = scenario.path(&format!("argv.{harness}"));
        scripted(
            &scenario,
            harness,
            &format!(
                "printf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = auth ]; then printf '%s\\n' '{{\"loggedIn\":true}}'; exit; fi\nprintf '%s\\n' '{}'\n",
                record.display(),
                answer
            ),
        );
        plan_usage(&scenario, &[]);
        let recorded = std::fs::read_to_string(&record).unwrap_or_default();
        for line in recorded.lines().filter(|line| line.contains("/usage")) {
            for flag in required {
                assert!(
                    line.contains(flag),
                    "{harness} /usage read must pass {flag}: {line}"
                );
            }
            assert!(
                !line.contains("--dangerously-skip-permissions"),
                "{harness} /usage read must not skip permissions: {line}"
            );
        }
    }
}

#[test]
fn slash_read_with_failed_exit_preserves_prior_windows() {
    let scenario = Scenario::new();
    let view = claude_usage_test_case(
        &scenario,
        &json!({"type":"result", "subtype":"success", "is_error":false, "num_turns":0, "result":"Current session: 95% used"}),
        1,
    );
    let claude = row(&view, "claude");
    assert_eq!(
        window(claude, "five_hour")["used_percent"],
        12.0,
        "{claude:#}"
    );
    assert!(claude["read_error"].is_string(), "{claude:#}");
}

#[test]
fn slash_read_recovers_after_executable_replacement_with_same_timestamp() {
    let scenario = Scenario::new();
    let charged = json!({"type":"result", "subtype":"success", "num_turns":1, "result":"Current session: 95% used"});
    let view = claude_usage_test_case(&scenario, &charged, 0);
    assert!(
        row(&view, "claude")["read_error"]
            .as_str()
            .unwrap()
            .contains("read disabled")
    );
    let path = scenario.path("bin/claude");
    let old = std::fs::File::open(&path).unwrap();
    let modified = old.metadata().unwrap().modified().unwrap();
    scripted(
        &scenario,
        "claude",
        "if [ \"$1\" = auth ]; then printf '%s\\n' '{\"loggedIn\":true}'; exit; fi\nprintf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"num_turns\":0,\"result\":\"Current session: 22% used\"}'\n",
    );
    std::fs::File::open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    let mut saved = scenario.saved_plan_usage();
    saved["harnesses"]["claude"]["read_at"] = json!("2020-01-01T00:00:00Z");
    std::fs::write(
        scenario.path("home/.thirdshift/plan-usage.json"),
        saved.to_string(),
    )
    .unwrap();
    let view = plan_usage(&scenario, &[]);
    let claude = row(&view, "claude");
    assert_eq!(
        window(claude, "five_hour")["used_percent"],
        22.0,
        "{claude:#}"
    );
    assert!(claude["read_error"].is_null(), "{claude:#}");
}

#[test]
fn agy_exact_decimal_usage_holds_at_its_ceiling() {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\nroutes = [{ harness = 'agy', model = 'gemini-3.8-flash-low', max_utilization = 45 }]\n");
    let answer = json!({"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.55,"reset_time":"2096-10-02T07:06:40Z"}]}]}}}).to_string();
    let result = scenario.run_with_env(
        &["plan-usage", "--json"],
        &[("FAKE_AGY_PLAN_USAGE", &answer)],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let view: Value = serde_json::from_str(&result.stdout).unwrap();
    let agy = row(&view, "agy");
    let route = agy["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|route| route["model"] == "gemini-3.8-flash-low")
        .unwrap();
    assert_eq!(route["availability"], "at_ceiling", "{agy:#}");
}

#[test]
fn muse_failed_and_empty_reads_are_visible_and_preserve_saved_limits() {
    for (answer, message) in [
        (
            json!({"error": {"code": -32081, "message": "usage denied for fixture-private-account"}}),
            "muse serve refused the usage read",
        ),
        (
            json!({"result": {"account": {"label": "fixture-account", "id": "fixture-id"}}}),
            "muse serve returned no usage object",
        ),
        (
            json!({"result": {"usage": {
                "window": null,
                "fixture-unknown-window": {"usedPercent": 80}
            }}}),
            "muse serve returned no known usage windows",
        ),
        (
            json!({"result": {"usage": {"weekly": {"usedPercent": "fixture-account"}}}}),
            "muse serve returned no usable percentage for windows (weekly)",
        ),
        (
            json!({"result": {"usage": {
                "window": {"resetsAtMs": RESET * 1000},
                "weekly": {"usedPercent": -10},
                "fixture-unknown-window": {"usedPercent": 80}
            }}}),
            "muse serve returned no usable percentage for windows (window, weekly)",
        ),
    ] {
        for saved in [false, true] {
            let scenario = scenario_with_muse_usage_reply(answer.clone());
            if saved {
                scenario.plan_usage_is(json!({"muse": {
                    "observed_at": "2026-01-01T00:00:00Z", "source": "session",
                    "windows": [{"name": "window", "used_percent": 103.0,
                        "resets_at": "2096-10-02T07:06:40Z"}],
                    "cooldown": {"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"}
                }}));
            }
            let view = local_plan_usage_with_fixture_path(&scenario);
            assert_eq!(harnesses(&view), ["muse"]);
            let muse = row(&view, "muse");
            assert_eq!(muse["read_error"], message, "{muse:#}");
            assert_eq!(muse["account"]["signed_in"], true);
            if saved {
                assert_eq!(window(muse, "window")["used_percent"], json!(103.0));
                assert_eq!(muse["cooldown"]["until"], "2096-10-02T07:06:40Z");
                assert_eq!(muse["observed_at"], "2026-01-01T00:00:00Z");
            } else {
                assert!(muse["observed_at"].is_null());
            }
            let bin = scenario.path("bin");
            let output = scenario.run_with_env(
                &["plan-usage", "--local"],
                &[("PATH", bin.to_str().unwrap())],
            );
            assert_eq!(output.code, Some(0), "{}", output.stderr);
            let error_line = format!("usage read failed: {message}");
            assert!(
                output.stdout.lines().any(|line| line.trim() == error_line),
                "{}",
                output.stdout
            );
            assert!(
                !output.stdout.contains("nothing observed yet"),
                "{}",
                output.stdout
            );
        }
    }
}

fn scenario_with_muse_usage_reply(mut answer: Value) -> Scenario {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\ndefault = \"muse\"\n");
    for other in ["claude", "codex", "agy"] {
        uninstalled(&scenario, other);
    }
    answer["jsonrpc"] = json!("2.0");
    answer["id"] = json!(1);
    scripted(
        &scenario,
        "muse",
        &format!(
            "while read -r line; do\ncase \"$line\" in\n\
             *usage/refresh*) echo '{answer}' ;;\n\
             *account/read*) echo '{{\"id\":2,\"result\":{{\"state\":\"accountLogin\",\"label\":\"fixture-private-account\",\"credentialRequired\":true}}}}' ;;\n\
             esac\ndone\n"
        ),
    );
    scenario
}

fn local_plan_usage_with_fixture_path(scenario: &Scenario) -> Value {
    let bin = scenario.path("bin");
    let output = scenario.run_with_env(
        &["plan-usage", "--local", "--json"],
        &[("PATH", bin.to_str().unwrap())],
    );
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    serde_json::from_str(&output.stdout).unwrap()
}

#[test]
fn muse_saved_read_error_hides_provider_details_without_a_refresh() {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\ndefault = \"muse\"\n");
    for harness in ["claude", "codex", "agy", "muse"] {
        uninstalled(&scenario, harness);
    }
    scenario.plan_usage_is(json!({"muse": {
        "observed_at": "2026-01-01T00:00:00Z",
        "windows": [{"name": "weekly", "used_percent": 100}],
        "read_error": "usage denied for fixture-private-account"
    }}));
    let view = local_plan_usage_with_fixture_path(&scenario);
    let muse = row(&view, "muse");
    assert_eq!(
        muse["read_error"],
        "muse serve diagnostic details unavailable"
    );
    assert_eq!(window(muse, "weekly")["used_percent"], json!(100.0));
    assert_eq!(muse["observed_at"], "2026-01-01T00:00:00Z");
}

#[test]
fn muse_records_a_read_with_only_one_usable_window() {
    let scenario = scenario_with_muse_usage_reply(json!({"result": {"usage": {
        "observedAtMs": 1_700_000_000_000_i64,
        "window": {"usedPercent": null, "resetsAtMs": RESET * 1000},
        "weekly": {"usedPercent": 0, "resetsAtMs": RESET * 1000}
    }}}));
    let view = local_plan_usage_with_fixture_path(&scenario);
    let muse = row(&view, "muse");
    assert!(muse["read_error"].is_null(), "{muse:#}");
    assert_eq!(window(muse, "weekly")["used_percent"], json!(0.0));
    assert_eq!(muse["observed_at"], "2023-11-14T22:13:20Z");
}

#[test]
fn muse_keyless_gateway_remains_available_without_login() {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\ndefault = \"muse\"\n");
    scripted(
        &scenario,
        "muse",
        r#"while read -r line; do
case "$line" in
  *usage/refresh*) echo '{"id":1,"error":{"message":"usage/refresh needs a Meta-account login on this host"}}' ;;
  *account/read*) echo '{"id":2,"result":{"state":"loggedOut","credentialRequired":false}}' ;;
esac
done"#,
    );
    let view = plan_usage(&scenario, &[]);
    let muse = row(&view, "muse");
    assert_eq!(muse["account"]["signed_in"], true, "{muse:#}");
    assert_eq!(muse["routes"][0]["availability"], "available", "{muse:#}");
}

#[test]
fn plan_usage_reads_codex_muse_and_claude_on_demand_and_reuses_them_for_a_minute() {
    let scenario = Scenario::new();
    scenario.plan_usage_is(json!({"muse": {"read_error": "previous read failed"}}));
    readable_fakes(&scenario, 30);
    uninstalled(&scenario, "agy");
    let bin = scenario.path("bin");
    let env = [("PATH", bin.to_str().unwrap())];

    let result = scenario.run_with_env(&["plan-usage", "--json"], &env);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let view: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(harnesses(&view), ["claude", "codex", "muse"], "{view:#}");
    let claude = row(&view, "claude");
    assert_eq!(claude["active"], true);
    assert_eq!(claude["account"]["plan"], "max");
    assert_eq!(claude["account"]["tier"], "default_claude_max_20x");
    assert_eq!(claude["account"]["label"], "me@example.com");
    assert_eq!(claude["account"]["organization"], "org-7");
    assert_eq!(claude["account"]["signed_in"], true);
    let codex = row(&view, "codex");
    assert_eq!(codex["source"], "codex app-server");
    assert_eq!(codex["account"]["plan"], "pro");
    assert_eq!(codex["account"]["id"], "acct-7");
    assert_eq!(codex["ordinary_usage_allowed"], true);
    assert_eq!(codex["credits"]["balance"], "28719.46");
    assert_eq!(window(codex, "primary")["used_percent"], json!(87.0));
    assert_eq!(window(codex, "primary")["duration_minutes"], json!(10080));
    let muse = row(&view, "muse");
    assert!(muse["read_error"].is_null(), "{muse:#}");
    assert_eq!(muse["source"], "muse serve");
    assert_eq!(muse["account"]["plan"], "pro");
    assert_eq!(muse["account"]["label"], "muse-me");
    assert_eq!(muse["account"]["signed_in"], true);
    assert_eq!(window(muse, "window")["used_percent"], json!(30.0));
    assert_eq!(window(muse, "window")["duration_minutes"], json!(300));
    assert_eq!(window(muse, "window")["resets_at"], "2096-10-02T07:06:40Z");
    assert_eq!(window(muse, "weekly")["used_percent"], json!(64.0));
    assert_eq!(window(muse, "weekly")["resets_at"], "2096-10-02T07:06:40Z");
    assert_eq!(muse["observed_at"], "2023-11-14T22:13:20Z");
    for cli in ["codex", "muse", "claude"] {
        assert_eq!(reads(&scenario, cli), 1, "{cli}");
    }

    // A second view within the minute reads nothing again.
    let text = scenario.run_with_env(&["plan-usage"], &env);
    assert_eq!(text.code, Some(0), "{}", text.stderr);
    assert!(
        text.stdout.starts_with("claude (active)\n"),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("  primary: 87% used"),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("  credits: 28719.46"),
        "{}",
        text.stdout
    );
    for cli in ["codex", "muse", "claude"] {
        assert_eq!(reads(&scenario, cli), 1, "{cli}");
    }

    // Once the saved reads are a minute old they run again.
    let path = scenario.path("home/.thirdshift/plan-usage.json");
    let mut saved = scenario.saved_plan_usage();
    for cli in ["codex", "muse", "claude"] {
        saved["harnesses"][cli]["read_at"] = json!("2020-01-01T00:00:00Z");
    }
    std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    let result = scenario.run_with_env(&["plan-usage", "--json"], &env);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    for cli in ["codex", "muse", "claude"] {
        assert_eq!(reads(&scenario, cli), 2, "{cli}");
    }
}

#[test]
fn muse_fresh_usage_at_or_above_100_routes_away_before_a_session_starts() {
    for used in [100, 103] {
        let scenario = Scenario::new();
        scenario.user_config_is("[harness]\nroutes = [\"muse\", \"grok\"]\n");
        readable_fakes(&scenario, used);
        scenario.agent_does(OPENS_PR);

        let result = scenario.run(&[&scenario.issue_url(7)]);

        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert!(
            result.stderr.contains("muse is in cooldown"),
            "{}",
            result.stderr
        );
        assert_eq!(
            scenario
                .grok_calls()
                .iter()
                .filter(|call| call["prompt"].is_string())
                .count(),
            1
        );
        let view = plan_usage(&scenario, &[]);
        let muse = row(&view, "muse");
        assert_eq!(window(muse, "window")["used_percent"], json!(used as f64));
        assert_eq!(muse["routes"][0]["availability"], "cooldown");
        assert_eq!(muse["cooldown"]["until"], "2096-10-02T07:06:40Z");
    }
}

fn only_muse_route() -> Scenario {
    let scenario = Scenario::new();
    scenario.user_config_is("[harness]\nroutes = [\"muse\"]\n");
    readable_fakes(&scenario, 103);
    let serve = std::fs::read_to_string(scenario.path("bin").join("muse")).unwrap();
    let started = scenario.path("muse-started");
    scripted(
        &scenario,
        "muse",
        &format!(
            "if [ \"$1\" = exec ]; then\n  touch '{}'\n  exit 1\nfi\n{serve}",
            started.display(),
        ),
    );
    scenario
}

#[test]
fn muse_only_route_checks_fresh_usage_before_starting_a_ticket_session() {
    let scenario = only_muse_route();
    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(reads(&scenario, "muse"), 1, "{}", result.stderr);
    assert!(!scenario.path("muse-started").exists(), "{}", result.stderr);
    assert_eq!(result.code, Some(75), "{}", result.stderr);
}

#[test]
fn muse_only_route_keeps_its_saved_cooldown_when_refresh_cannot_write() {
    let scenario = only_muse_route();
    scenario.plan_usage_is(json!({"muse": {
        "observed_at": "2026-01-01T00:00:00Z",
        "cooldown": {"since": "2026-01-01T00:00:00Z", "until": "2096-10-02T07:06:40Z"}
    }}));
    std::fs::create_dir(scenario.path("home/.thirdshift/plan-usage.lock")).unwrap();
    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(reads(&scenario, "muse"), 1, "{}", result.stderr);
    assert!(!scenario.path("muse-started").exists(), "{}", result.stderr);
    assert_eq!(result.code, Some(75), "{}", result.stderr);
}

#[test]
fn plan_usage_shows_configured_routes_in_order_and_omits_api_key_and_unused_harnesses() {
    let scenario = Scenario::new();
    scenario.user_config_is(
        "[harness]\ndefault = \"codex\"\n\
         routes = [\"codex\", { harness = \"agy\", model = \"gemini-3.8-flash-high\", max_utilization = 80 }, \"opencode\"]\n\
         max_utilization = 90\n\
         [security]\nharness = \"grok\"\nroutes = [\"claude\", \"kimi\"]\n",
    );
    uninstalled(&scenario, "agy");
    uninstalled(&scenario, "muse");
    // Removing a fake must not expose a Harness installed on the host.
    let bin = scenario.path("bin");
    let env = [
        ("PATH", bin.to_str().unwrap()),
        ("FAKE_CLAUDE_SIGNED_OUT", "1"),
    ];
    // Claude Code is signed out; Muse is absent and has no saved Plan usage.
    let result = scenario.run_with_env(&["plan-usage", "--json"], &env);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let view: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(
        harnesses(&view),
        ["codex", "agy", "grok", "claude"],
        "{view:#}"
    );

    let codex = row(&view, "codex");
    assert_eq!(codex["active"], true);
    let settings: Vec<&str> = codex["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|route| route["setting"].as_str().unwrap())
        .collect();
    assert_eq!(settings, ["harness.default", "harness.routes"]);
    assert_eq!(codex["routes"][1]["position"], 1);
    assert_eq!(codex["routes"][1]["active"], true);
    assert_eq!(codex["routes"][1]["max_utilization"], 90);

    let agy = row(&view, "agy");
    assert_eq!(agy["installed"], false);
    assert_eq!(agy["routes"][0]["position"], 2);
    assert_eq!(agy["routes"][0]["model"], "gemini-3.8-flash-high");
    assert_eq!(agy["routes"][0]["max_utilization"], 80);
    assert_eq!(agy["routes"][0]["availability"], "not_installed");

    assert_eq!(
        row(&view, "grok")["routes"][0]["setting"],
        "security.harness"
    );
    let claude = row(&view, "claude");
    assert_eq!(claude["routes"][0]["setting"], "security.routes");
    assert_eq!(claude["routes"][0]["availability"], "signed_out");

    let text = scenario.run_with_env(&["plan-usage"], &env);
    assert_eq!(text.code, Some(0), "{}", text.stderr);
    for expected in [
        "codex (active)\n  route: harness.default, ceiling 90%: available\n  route: harness.routes 1, ceiling 90%: available, active\n",
        "agy\n  route: harness.routes 2, gemini-3.8-flash-high, ceiling 80%: not installed\n",
        "  route: security.routes 1, ceiling 90%: signed out\n",
    ] {
        assert!(
            text.stdout.contains(expected),
            "{expected}\n---\n{}",
            text.stdout
        );
    }
    for omitted in ["opencode", "kimi", "muse"] {
        assert!(!text.stdout.contains(omitted), "{omitted}: {}", text.stdout);
    }
}

#[test]
fn plan_usage_clear_forgets_cooldowns_for_one_harness_or_all() {
    let scenario = Scenario::new();
    let cooldown = json!({"since": "2026-01-01T00:00:00Z", "until": "2099-01-01T00:00:00Z", "backoff_minutes": 120});
    let path = scenario.path("home/.thirdshift/plan-usage.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        json!({"harnesses": {
            "agy": {"observed_at": "2026-01-01T00:00:00Z", "cooldown": cooldown},
            "grok": {"observed_at": "2026-01-01T00:00:00Z", "cooldown": cooldown}
        }})
        .to_string(),
    )
    .unwrap();

    let result = scenario.run(&["plan-usage", "--clear", "agy"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        result.stdout,
        "Cleared recorded Plan usage cooldowns and revalidation for agy\n"
    );
    let kept = scenario.saved_plan_usage();
    assert!(kept["harnesses"]["agy"]["cooldown"].is_null(), "{kept:#}");
    assert_eq!(
        kept["harnesses"]["agy"]["observed_at"],
        "2026-01-01T00:00:00Z"
    );
    assert!(
        kept["harnesses"]["grok"]["cooldown"].is_object(),
        "{kept:#}"
    );

    let cleared = plan_usage(&scenario, &["--clear"]);
    assert_eq!(
        cleared,
        json!({"version": 1, "cleared": ["claude", "codex", "muse", "agy", "grok"]})
    );
    assert!(scenario.saved_plan_usage()["harnesses"]["grok"]["cooldown"].is_null());

    for args in [
        &["plan-usage", "--clear", "opencode"][..],
        &["plan-usage", "--clear", "agy", "grok"],
        &["plan-usage", "--clear", "--fleet"],
        &["plan-usage", "--fleet", "--local"],
        &["plan-usage", "--push", "--json"],
    ] {
        let refused = scenario.run(args);
        assert_eq!(refused.code, Some(2), "{args:?}: {}", refused.stdout);
    }
    let refused = scenario.run(&["plan-usage", "--clear", "kimi"]);
    assert!(
        refused.stderr.contains("not a subscription Harness"),
        "{}",
        refused.stderr
    );
}

#[test]
fn user_config_routes_and_ceilings_are_validated_and_listed_with_their_defaults() {
    let scenario = Scenario::new();
    let listed = scenario.run(&["config", "--json"]);
    assert_eq!(listed.code, Some(0), "{}", listed.stderr);
    let listed: Value = serde_json::from_str(&listed.stdout).unwrap();
    let setting = |key: &str| {
        listed["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|setting| setting["key"] == key)
            .unwrap_or_else(|| panic!("no {key}"))
            .clone()
    };
    assert_eq!(setting("harness.routes")["default"], json!([]));
    assert_eq!(setting("harness.max_utilization")["default"], json!(100));
    assert_eq!(setting("security.routes")["default"], json!([]));

    let set = scenario.run(&[
        "config",
        "harness.routes",
        r#"["claude", { harness = "agy", model = "gemini-3.8-flash-high", max_utilization = 85, allow_credits = true }]"#,
        "--json",
    ]);
    assert_eq!(set.code, Some(0), "{}", set.stderr);
    let set: Value = serde_json::from_str(&set.stdout).unwrap();
    assert_eq!(set["value"][1]["allow_credits"], true);

    for (key, value, expected) in [
        (
            "harness.max_utilization",
            "0",
            "harness.max_utilization must be a whole percentage from 1 to 100",
        ),
        ("harness.max_utilization", "101", "from 1 to 100"),
        ("harness.routes", r#"["gemini"]"#, "harness.routes entry 1"),
        (
            "security.routes",
            r#"[{ harness = "codex", allow_credits = 1 }]"#,
            "allow_credits must be true or false",
        ),
        (
            "security.routes",
            r#"[{ harness = "codex", ceiling = 80 }]"#,
            "unknown key ceiling",
        ),
    ] {
        let refused = scenario.run(&["config", key, value]);
        assert_eq!(refused.code, Some(1), "{key} {value}: {}", refused.stdout);
        assert!(
            refused.stderr.contains(expected),
            "{key} {value}: {}",
            refused.stderr
        );
    }
}

fn agy_settings(scenario: &Scenario) -> Vec<Option<String>> {
    scenario
        .agy_calls()
        .iter()
        .map(|call| {
            let argv: Vec<&str> = call["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap())
                .collect();
            argv.iter()
                .position(|arg| *arg == "--settings")
                .map(|at| argv[at + 1].to_string())
        })
        .collect()
}

#[test]
fn headless_agy_keeps_to_included_usage_unless_its_route_allows_credits() {
    let guarded = Some(r#"{"useG1Credits":false}"#.to_string());
    for (config, args, expected) in [
        ("", &["--harness", "agy"][..], guarded.clone()),
        (
            "[harness]\ndefault = \"agy\"\nroutes = [{ harness = \"agy\" }]\n",
            &[][..],
            guarded.clone(),
        ),
        (
            "[harness]\ndefault = \"agy\"\nroutes = [{ harness = \"agy\", allow_credits = true }]\n",
            &[][..],
            None,
        ),
        // A Harness named on the command stays on included usage.
        (
            "[harness]\nroutes = [{ harness = \"agy\", allow_credits = true }]\n",
            &["--harness", "agy"][..],
            guarded.clone(),
        ),
    ] {
        let scenario = Scenario::new();
        if !config.is_empty() {
            scenario.user_config_is(config);
        }
        scenario.agent_does(OPENS_PR);
        let issue = scenario.issue_url(7);
        let mut all = vec![issue.as_str()];
        all.extend(args);
        let result = scenario.run(&all);
        assert_eq!(result.code, Some(0), "{config}: {}", result.stderr);
        let settings = agy_settings(&scenario);
        assert!(!settings.is_empty(), "{config}");
        assert!(
            settings.iter().all(|setting| *setting == expected),
            "{config} {args:?}: {settings:?}"
        );
    }
}
