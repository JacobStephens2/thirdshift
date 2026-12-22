//! `thirdshift steward --check`: the binary against the fake `gh` and a
//! fixture log directory.

mod support;

use std::fs;

use serde_json::{Value, json};
use support::Scenario;

const CONFIG: &str = "[steward]\nowners = [\"acme\"]\nignore = ['known flake']\n";
const LAST_TICK: &str = "home/.thirdshift/fleet/last-tick";
const ACTIVITY: &str = "home/.thirdshift/logs/acme/widgets/activity.log";
const RECORDS: &str = "home/.thirdshift/logs/acme/widgets/commands/issue";

fn configured() -> Scenario {
    let scenario = Scenario::new();
    scenario.user_config_is(CONFIG);
    scenario
}

fn write(scenario: &Scenario, relative: &str, text: &str) {
    let path = scenario.path(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A Ticket run's Command record for issue `number`, ended now with
/// `outcome`, or live in this test process when `outcome` is `None`.
fn record(scenario: &Scenario, number: u32, title: &str, outcome: Option<&str>) {
    let now = chrono::Local::now();
    let mut record = json!({
        "version": 1, "kind": "Run", "repository": "acme/widgets",
        "issue": {"number": number, "url": scenario.issue_url(number), "title": title},
        "hostname": "factory", "process_id": 0, "process_start": "gone",
        "harness": "claude", "model": null, "effort": null,
        "started_at": (now - chrono::Duration::minutes(5)).to_rfc3339(),
        "ended_at": outcome.map(|_| now.to_rfc3339()),
        "stages": [], "session_log": null,
        "outcome": outcome, "cause": outcome.map(|_| "tests failed"),
        "issue_branch": null, "pull_request": null
    });
    if outcome.is_none() {
        let stat = fs::read_to_string(format!("/proc/{}/stat", std::process::id())).unwrap();
        let ticks = stat
            .rsplit_once(") ")
            .unwrap()
            .1
            .split_whitespace()
            .nth(19)
            .unwrap()
            .to_owned();
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
        record["process_id"] = json!(std::process::id());
        record["process_start"] = json!(format!("{}:{ticks}", boot.trim()));
    }
    write(
        scenario,
        &format!("{RECORDS}/{number}-fixture.command.json"),
        &record.to_string(),
    );
}

/// The fleet the section tests read: failed issues, a tick's Activity log,
/// a failed Ticket run waiting in Needs you and a live one.
fn fleet(scenario: &Scenario) {
    scenario.issue_is(8, "OPEN");
    scenario.issue_is(9, "OPEN");
    scenario.issue_is(10, "CLOSED");
    scenario.issue_is(11, "OPEN");
    scenario.issue_labelled(8, &["agent-failed", "bug"]);
    scenario.issue_labelled(9, &["agent-failed"]);
    scenario.issue_titled(9, "known flake in the widget tests");
    scenario.issue_labelled(10, &["agent-failed"]);
    scenario.issue_titled(8, "Widgets fail to render");
    write(scenario, LAST_TICK, "2026-12-15 09:00:00\n");
    write(
        scenario,
        ACTIVITY,
        "2026-12-15 08:59:59 Ticket run #1 failed: before the last tick\n\
         2026-12-15 09:00:01 Ticket run #8 failed: unique lost failure\n\
         2026-12-15 09:00:02 Pickup run skipped: no Ready issue\n\
         2026-12-15 09:00:03 Triage run #12 started: Triage Pass\n\
         2026-12-15 09:00:04 Ticket run #9 failed: known flake again\n\
         2026-12-15 09:00:05 Ticket run #3 merged\n",
    );
    record(scenario, 8, "Widgets fail to render", Some("failed"));
    record(scenario, 12, "Polish the gadgets", None);
}

#[test]
fn a_check_prints_every_section_and_json_gives_the_same_facts() {
    let scenario = configured();
    fleet(&scenario);

    let text = scenario.run(&["steward", "--check"]);
    assert_eq!(text.code, Some(0), "{}\n{}", text.stdout, text.stderr);
    let out = &text.stdout;
    for heading in [
        "## GitHub quota",
        "## Open agent-failed issues",
        "## Activity log",
        "## Running Commands",
        "## Needs you",
    ] {
        assert!(out.contains(heading), "{heading} missing: {out}");
    }
    assert!(
        out.contains("since the last tick at 2026-12-15 09:00:00"),
        "{out}"
    );
    assert!(out.contains("REST 4999 left"), "{out}");
    assert!(
        out.contains("acme/widgets#8 Widgets fail to render [agent-failed,bug]"),
        "{out}"
    );
    assert!(
        !out.contains("acme/widgets#10 "),
        "closed issue listed: {out}"
    );
    assert!(
        out.contains("acme/widgets: 2026-12-15 09:00:01 Ticket run #8 failed: unique lost failure"),
        "{out}"
    );
    assert!(out.contains("Ticket run #3 merged"), "{out}");
    assert!(!out.contains("before the last tick"), "{out}");
    assert!(out.contains("Polish the gadgets"), "running Command: {out}");
    let needs_you = out.split("## Needs you").nth(1).unwrap();
    assert!(needs_you.contains("Widgets fail to render"), "{out}");
    assert!(!needs_you.contains("Polish the gadgets"), "{out}");

    let json = scenario.run(&["steward", "--check", "--json"]);
    assert_eq!(json.code, Some(0), "{}", json.stderr);
    let check: Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(
        check["since"],
        json!({"at": "2026-12-15 09:00:00", "last_tick": true})
    );
    assert_eq!(check["quota"]["state"], "read");
    assert_eq!(check["quota"]["facts"]["rest"]["remaining"], 4999);
    assert_eq!(check["quota"]["facts"]["graphql"]["remaining"], 4999);
    let issues: Vec<_> = check["agent_failed"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| (issue["repository"].clone(), issue["number"].clone()))
        .collect();
    assert_eq!(issues, [(json!("acme/widgets"), json!(8))]);
    let activity: Vec<_> = check["activity"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        activity,
        [
            "Ticket run #8 failed: unique lost failure",
            "Ticket run #3 merged"
        ]
    );
    let rows = |section: &str| -> &Value {
        match section {
            "needs_you" => &check[section]["facts"]["rows"],
            _ => &check[section]["facts"],
        }
    };
    let lines = |section: &str| -> Vec<String> {
        rows(section)
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["line"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(lines("running").len(), 1);
    assert!(lines("running")[0].contains("Polish the gadgets"));
    assert_eq!(lines("needs_you").len(), 1);
    assert!(lines("needs_you")[0].contains("Widgets fail to render"));
    for row in ["running", "needs_you"] {
        let selector = rows(row)[0]["selector"].as_str().unwrap();
        assert!(out.contains(selector) || row == "running", "{out}");
        assert!(selector.ends_with(".command.json"), "{selector}");
    }
    // The ignored issue, its Activity log line and the two routine lines.
    assert_eq!(check["left_out"], 4);
    assert!(out.contains("Left out 4 lines"), "{out}");
}

#[test]
fn needs_you_says_how_old_its_github_answer_is_and_whether_the_last_read_failed() {
    let scenario = configured();
    fleet(&scenario);
    let check = || -> (String, Value) {
        let text = scenario.run(&["steward", "--check"]);
        assert_eq!(text.code, Some(0), "{}", text.stderr);
        let json = scenario.run(&["steward", "--check", "--json"]);
        let check: Value = serde_json::from_str(&json.stdout).unwrap();
        let needs_you = text.stdout.split("## Needs you\n").nth(1).unwrap();
        (
            needs_you.to_owned(),
            check["needs_you"]["facts"]["github_answer"].clone(),
        )
    };

    let (text, answer) = check();
    assert!(!text.contains("GitHub answer"), "{text}");
    assert_eq!(answer["age_seconds"], Value::Null, "{answer}");

    let read = scenario.run(&["status", "--json"]);
    assert_eq!(read.code, Some(0), "{}", read.stderr);
    let calls = scenario.gh_calls().len();
    let (text, answer) = check();
    assert!(text.starts_with("From the GitHub answer kept "), "{text}");
    assert!(!text.contains("stale"), "{text}");
    assert_eq!(answer["stale"], false, "{answer}");
    assert!(answer["last_answered_at"].is_string(), "{answer}");
    // The check reads quota and issues, never the Inbox's answer.
    assert!(
        scenario.gh_calls()[calls..]
            .iter()
            .all(|call| !call.iter().any(|arg| arg == "graphql")),
        "{:?}",
        scenario.gh_calls()
    );

    age_cache_file(&scenario, 2 * 60 * 60);
    let mut gh = scenario.gh_state();
    gh["failing"] = json!(["api graphql"]);
    gh["failing_stderr"] = "HTTP 401: Bad credentials".into();
    scenario.write_gh_state(&gh);
    let read = scenario.run(&["status", "--json"]);
    assert_eq!(read.code, Some(0), "{}", read.stderr);
    let (text, answer) = check();
    assert!(
        text.starts_with("From the GitHub answer kept 2 hr 0 min ago, which is stale."),
        "{text}"
    );
    assert!(
        text.contains("The last GitHub read failed: ") && text.contains("Bad credentials"),
        "{text}"
    );
    assert_eq!(answer["stale"], true, "{answer}");
    assert!(answer["age_seconds"].as_u64().unwrap() >= 2 * 60 * 60);
    assert!(
        answer["failure"]
            .as_str()
            .unwrap()
            .contains("Bad credentials"),
        "{answer}"
    );
}

/// Make the Inbox's kept GitHub answer `seconds` old.
fn age_cache_file(scenario: &Scenario, seconds: u64) {
    let cache = scenario.path("home/.thirdshift/logs/github-inbox.json");
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds);
    for path in [cache.clone(), cache.with_extension("refreshed")] {
        if let Ok(file) = fs::File::options().write(true).open(path) {
            file.set_modified(then).unwrap();
        }
    }
}

#[test]
fn the_fleet_check_reports_a_configured_machine_without_a_token() {
    let scenario = Scenario::new();
    scenario.user_config_is(&format!(
        "{CONFIG}\n[[console.fleet]]\nname = 'west'\naddress = 'http://127.0.0.1:1'\n"
    ));

    let result = scenario.run(&["steward", "--check", "--json"]);
    let check: Value = serde_json::from_str(&result.stdout).unwrap();
    assert!(
        check["machines"].as_array().is_some_and(|machines| {
            machines
                .iter()
                .any(|machine| machine["name"] == "west" && machine["state"] == "unread")
        }),
        "{check:#}"
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
}

#[test]
fn a_check_never_moves_the_last_tick() {
    let scenario = configured();
    write(&scenario, LAST_TICK, "2026-12-15 09:00:00\n");
    for args in [
        &["steward", "--check"][..],
        &["steward", "--check", "--json"],
    ] {
        let result = scenario.run(args);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
    }
    scenario.gh_fails("api rate_limit");
    let failed = scenario.run(&["steward", "--check"]);
    assert_ne!(failed.code, Some(0));
    assert_eq!(
        fs::read_to_string(scenario.path(LAST_TICK)).unwrap(),
        "2026-12-15 09:00:00\n"
    );

    let fresh = configured();
    let result = fresh.run(&["steward", "--check", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let check: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(check["since"]["last_tick"], false, "{check}");
    assert_eq!(check["activity"], json!({"state": "read", "facts": []}));
    assert_eq!(check["running"], json!({"state": "read", "facts": []}));
    assert!(
        !fresh.path(LAST_TICK).exists(),
        "a check wrote the last tick"
    );
}

#[test]
fn a_check_keeps_a_failure_followed_by_many_activity_lines() {
    let scenario = configured();
    write(&scenario, LAST_TICK, "2026-12-15 09:00:00\n");
    let mut activity = String::from("2026-12-15 09:00:01 Ticket run #1 failed: first event\n");
    for number in 2..42 {
        activity.push_str(&format!(
            "2026-12-15 09:00:{number:02} Ticket run #{number} merged\n"
        ));
    }
    write(&scenario, ACTIVITY, &activity);

    let result = scenario.run(&["steward", "--check", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let check: Value = serde_json::from_str(&result.stdout).unwrap();
    let lines = check["activity"]["facts"].as_array().unwrap();
    assert_eq!(lines.len(), 41);
    assert_eq!(lines[0]["text"], "Ticket run #1 failed: first event");
}

#[test]
fn an_unread_section_is_reported_while_the_others_print_and_the_check_fails() {
    let scenario = configured();
    fleet(&scenario);
    scenario.gh_fails("api search/issues");

    let text = scenario.run(&["steward", "--check"]);
    assert_eq!(text.code, Some(1), "{}", text.stdout);
    let issues = text
        .stdout
        .split("## Open agent-failed issues\n")
        .nth(1)
        .unwrap();
    assert!(issues.starts_with("unread: "), "{}", text.stdout);
    assert!(
        text.stdout.contains("unique lost failure"),
        "{}",
        text.stdout
    );
    assert!(text.stdout.contains("REST 4999 left"), "{}", text.stdout);
    assert!(
        text.stderr
            .contains("fleet check incomplete: agent-failed issues unread"),
        "{}",
        text.stderr
    );

    let json = scenario.run(&["steward", "--check", "--json"]);
    assert_eq!(json.code, Some(1));
    let check: Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(check["agent_failed"]["state"], "unread");
    assert!(
        check["agent_failed"]["reason"]
            .as_str()
            .unwrap()
            .contains("search/issues")
    );
    assert_eq!(check["activity"]["state"], "read");
    assert_eq!(check["quota"]["state"], "read");
    assert_eq!(check["needs_you"]["state"], "read");
}

#[cfg(unix)]
#[test]
fn a_record_path_status_json_cannot_encode_still_lists_by_its_encoded_selector() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let scenario = configured();
    fleet(&scenario);
    let original = scenario.path(&format!("{RECORDS}/8-fixture.command.json"));
    let renamed = original.with_file_name(OsStr::from_bytes(b"8-\xff.command.json"));
    fs::rename(&original, &renamed).unwrap();

    let json = scenario.run(&["steward", "--check", "--json"]);
    assert_eq!(json.code, Some(0), "{}\n{}", json.stdout, json.stderr);
    let check: Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(check["running"]["state"], "read", "{check:#}");
    assert_eq!(check["needs_you"]["state"], "read", "{check:#}");
    let rows = check["needs_you"]["facts"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{check:#}");
    assert!(
        rows[0]["line"]
            .as_str()
            .unwrap()
            .contains("Widgets fail to render"),
        "{check:#}"
    );
    let selector = rows[0]["selector"].as_str().unwrap();
    assert!(selector.starts_with("path-bytes:"), "{selector}");

    let shown = scenario.run(&["show", selector]);
    assert_eq!(shown.code, Some(0), "{}", shown.stderr);
    assert!(
        shown.stdout.contains("Widgets fail to render"),
        "{}",
        shown.stdout
    );
}

/// A Pickup reservation of issue 7 by a retired host, over a day old, that
/// two Pickup runs have found blocking their work.
fn blocking_reservation(scenario: &Scenario) {
    scenario.issue_is(7, "OPEN");
    scenario.issue_labelled(7, &["ready-for-agent"]);
    let started = (chrono::Utc::now() - chrono::Duration::hours(25)).to_rfc3339();
    let tree = scenario.launch_git(&["mktree"]);
    let message = format!(
        "thirdshift Pickup reservation for test\n\nHost: retired-host\nLaunch: /old/checkout\nProcess: 1\nStarted: {started}"
    );
    let sha = scenario.launch_git(&["commit-tree", tree.trim(), "-m", &message]);
    scenario.launch_git(&[
        "push",
        "-q",
        "origin",
        &format!("{}:refs/heads/thirdshift/pickup/7", sha.trim()),
    ]);
    for _ in 0..2 {
        let pickup = scenario.run(&["pickup"]);
        assert_eq!(pickup.code, Some(0), "{}", pickup.stderr);
    }
}

#[test]
fn needs_you_and_running_list_every_kind_of_row_as_status_does() {
    let scenario = configured();
    blocking_reservation(&scenario);
    // Live, and silent for half an hour.
    record(&scenario, 20, "Quiet work", None);
    let path = scenario.path(&format!("{RECORDS}/20-fixture.command.json"));
    let mut quiet: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let began = (chrono::Local::now() - chrono::Duration::minutes(30)).to_rfc3339();
    quiet["started_at"] = json!(began);
    quiet["stages"] = json!([{"name": "implement", "began_at": began, "session_log": null}]);
    fs::write(&path, quiet.to_string()).unwrap();
    // Two failures with one cause collapse into one row.
    record(&scenario, 21, "First failure", Some("failed"));
    record(&scenario, 22, "Second failure", Some("failed"));
    let hour_ago = chrono::Local::now() - chrono::Duration::hours(1);
    write(
        &scenario,
        ACTIVITY,
        &format!(
            "{at} Run #23 started: commands/issue/23-{stamp}.log, on claude\n\
             {at} Run #23 ended: failed: legacy boom\n",
            at = hour_ago.format("%Y-%m-%d %H:%M:%S"),
            stamp = hour_ago.format("%Y%m%dT%H%M%S%z"),
        ),
    );
    write(
        &scenario,
        "home/.thirdshift/logs/_machine/steward-questions.json",
        &json!({"questions": [{
            "id": "pause-crons", "question": "Pause the crons?", "command": null,
            "asked_at": (chrono::Local::now() - chrono::Duration::hours(2)).to_rfc3339(),
        }]})
        .to_string(),
    );

    let json = scenario.run(&["steward", "--check", "--json"]);
    assert_eq!(json.code, Some(0), "{}\n{}", json.stdout, json.stderr);
    let check: Value = serde_json::from_str(&json.stdout).unwrap();
    let listed = |rows: &Value| -> Vec<(String, String)> {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["selector"].as_str().unwrap().to_owned(),
                    row["line"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let needs_you = listed(&check["needs_you"]["facts"]["rows"]);
    let running = listed(&check["running"]["facts"]);

    let status = scenario.run(&["status", "--local", "--json"]);
    assert_eq!(status.code, Some(0), "{}", status.stderr);
    let status: Value = serde_json::from_str(&status.stdout).unwrap();
    let selectors = |group: &str| -> Vec<String> {
        status["commands"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["group"] == group || (group == "live" && row["state"] == "live"))
            .map(|row| {
                row["selector"].as_str().map_or_else(
                    || {
                        let path = row["record_path"].as_str().or(row["command_log"].as_str());
                        match (path, row["name"].as_str().filter(|name| !name.is_empty())) {
                            (Some(path), Some(name)) => format!("{path}::{name}"),
                            (Some(path), None) => path.to_owned(),
                            (None, _) => String::new(),
                        }
                    },
                    str::to_owned,
                )
            })
            .collect()
    };
    let listed_selectors = |rows: &[(String, String)]| {
        rows.iter()
            .map(|(selector, _)| selector.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        listed_selectors(&needs_you),
        selectors("needs you"),
        "{check:#}"
    );
    assert_eq!(listed_selectors(&running), selectors("live"), "{check:#}");

    let lines: Vec<_> = needs_you.iter().map(|(_, line)| line.as_str()).collect();
    assert_eq!(lines.len(), 5, "{lines:#?}");
    assert!(lines[0].contains("Quiet work · Silent · "), "{lines:#?}");
    assert!(
        lines[1].contains("Second failure · Failed · "),
        "{lines:#?}"
    );
    assert!(
        !lines.iter().any(|line| line.contains("First failure")),
        "{lines:#?}"
    );
    assert!(
        lines[2].starts_with("acme/widgets#23 Ticket run · "),
        "{lines:#?}"
    );
    assert!(lines[2].ends_with(" · failed: legacy boom"), "{lines:#?}");
    assert!(
        lines[3].starts_with("acme/widgets · Reservation · refs/heads/thirdshift/pickup/7"),
        "{lines:#?}"
    );
    assert_eq!(lines[4], "Steward question · Question · pause-crons");
    assert_eq!(needs_you[4].0, "steward-question:pause-crons");
    assert_eq!(running.len(), 1, "{running:#?}");
    assert_eq!(running[0], needs_you[0]);
}

#[test]
fn an_unreadable_activity_log_directory_leaves_the_activity_section_unread() {
    use std::os::unix::fs::PermissionsExt as _;
    let scenario = configured();
    fleet(&scenario);
    let logs = scenario.path("home/.thirdshift/logs");
    for directory in [logs.clone(), logs.join("acme"), logs.join("acme/widgets")] {
        let saved = fs::metadata(&directory).unwrap().permissions();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(&directory).is_ok();
        let result = (!readable).then(|| scenario.run(&["steward", "--check", "--json"]));
        fs::set_permissions(&directory, saved).unwrap();
        let Some(result) = result else {
            eprintln!("directory permissions are not enforced for this account");
            return;
        };
        assert_eq!(result.code, Some(1), "{directory:?}: {}", result.stderr);
        let check: Value = serde_json::from_str(&result.stdout).unwrap();
        assert_eq!(
            check["activity"]["state"], "unread",
            "{directory:?}: {check}"
        );
        assert_eq!(
            check["agent_failed"]["state"], "read",
            "{directory:?}: {check}"
        );
        assert!(result.stderr.contains("Activity log"), "{}", result.stderr);
    }
    assert_eq!(
        fs::read_to_string(scenario.path(LAST_TICK)).unwrap(),
        "2026-12-15 09:00:00\n"
    );
}

#[test]
fn an_unreadable_last_tick_leaves_the_activity_section_unread() {
    let scenario = configured();
    write(&scenario, LAST_TICK, "yesterday\n");
    let result = scenario.run(&["steward", "--check"]);
    assert_eq!(result.code, Some(1));
    let activity = result.stdout.split("## Activity log\n").nth(1).unwrap();
    assert!(activity.starts_with("unread: "), "{}", result.stdout);
    assert!(activity.contains("last-tick"), "{}", result.stdout);
}

#[test]
fn a_check_keeps_other_sections_when_completion_cannot_be_read() {
    let scenario = configured();
    write(
        &scenario,
        "home/.thirdshift/fleet/last-tick-ended",
        "not JSON\n",
    );

    let result = scenario.run(&["steward", "--check", "--json"]);

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    let check: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(check["version"], 1);
    assert_eq!(check["activity"]["state"], "unread");
    assert_eq!(check["quota"]["state"], "read");
    assert_eq!(check["running"]["state"], "read");
}

#[test]
fn a_standalone_check_uses_the_mirror_when_the_completion_cannot_be_decoded() {
    let scenario = configured();
    write(&scenario, "home/.thirdshift/fleet/last-tick-ended", "{\n");
    write(&scenario, LAST_TICK, "2000-01-02 00:00:00\n");
    write(
        &scenario,
        ACTIVITY,
        "2000-01-02 00:00:01 Ticket run #41 merged\n",
    );

    let result = scenario.run(&["steward", "--check", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let check: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(
        check["since"],
        json!({"at": "2000-01-02 00:00:00", "last_tick": true})
    );
    assert_eq!(
        check["activity"]["facts"][0]["text"],
        "Ticket run #41 merged"
    );
}

#[test]
fn with_no_fleet_configuration_the_check_says_what_to_configure() {
    let scenario = Scenario::new();
    let result = scenario.run(&["steward", "--check"]);
    assert_eq!(result.code, Some(1));
    assert_eq!(result.stdout, "");
    for needed in ["[steward]", "owners = ", "config.toml", "ignore"] {
        assert!(
            result.stderr.contains(needed),
            "{needed}: {}",
            result.stderr
        );
    }
    assert!(!result.stderr.contains("fleet.conf"), "{}", result.stderr);
    assert!(scenario.gh_calls().is_empty(), "{:?}", scenario.gh_calls());

    write(
        &scenario,
        "home/.thirdshift/fleet/fleet.conf",
        "OWNERS=(acme)\n",
    );
    let result = scenario.run(&["steward", "--check", "--json"]);
    assert_eq!(result.code, Some(1));
    assert!(result.stderr.contains("fleet.conf"), "{}", result.stderr);
    assert!(
        result.stderr.contains("OWNERS and IGNORE"),
        "{}",
        result.stderr
    );

    let set = scenario.run(&["config", "steward.owners", r#"["acme"]"#]);
    assert_eq!(set.code, Some(0), "{}", set.stderr);
    let result = scenario.run(&["steward", "--check"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(result.stdout.contains("## Needs you"), "{}", result.stdout);
}

#[test]
fn steward_with_flags_it_cannot_combine_prints_its_usage() {
    // A bare `steward` is a steward tick, tested in tests/steward_tick.rs.
    let scenario = configured();
    for args in [
        &["steward", "--json"][..],
        &["steward", "--check", "--tick"],
        &["steward", "--check", "harness", "claude"],
    ] {
        let result = scenario.run(args);
        assert_ne!(result.code, Some(0), "{args:?}");
        assert!(
            result.stderr.contains(
                "usage: thirdshift steward [harness <name>] [model <model>] \
                 [effort <level>] | steward --check [--json]"
            ),
            "{args:?}: {}",
            result.stderr
        );
    }
}

#[test]
fn every_open_agent_failed_issue_is_listed_across_search_pages() {
    let scenario = configured();
    let mut gh = scenario.gh_state();
    for number in 100..351 {
        gh["issues"][number.to_string()] = json!("OPEN");
        gh["labels"][number.to_string()] = json!(["agent-failed"]);
    }
    scenario.write_gh_state(&gh);
    let result = scenario.run(&["steward", "--check", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let check: Value = serde_json::from_str(&result.stdout).unwrap();
    let numbers: Vec<_> = check["agent_failed"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| issue["number"].as_u64().unwrap())
        .collect();
    assert_eq!(numbers, (100..351).collect::<Vec<_>>());
    let searches = scenario.gh_calls_of("api", "search/issues");
    assert_eq!(searches.len(), 3, "{searches:?}");
}

#[test]
fn an_issue_title_cannot_forge_or_erase_check_lines() {
    // An issue's author chooses its title. A line break, carriage return
    // or terminal escape in it must not start a forged section or rewrite
    // the steward's terminal, as `status` already guards Ready titles.
    let scenario = configured();
    scenario.issue_is(8, "OPEN");
    scenario.issue_labelled(8, &["agent-failed"]);
    scenario.issue_titled(
        8,
        "Widgets\r\x1b[2K\x1b]52;c;aGFybWxlc3M=\x07\n## Running Commands\nnone",
    );

    let text = scenario.run(&["steward", "--check"]);
    let out = &text.stdout;
    assert!(
        !out.chars()
            .any(|character| character.is_control() && character != '\n'),
        "a control character reached the terminal: {out:?}"
    );
    assert!(
        out.lines()
            .filter(|line| *line == "## Running Commands")
            .count()
            == 1,
        "the title forged a section: {out:?}"
    );
}

/// The check's Failure limit skips, as JSON.
fn failure_limit_skips(scenario: &Scenario) -> (Value, Vec<Value>) {
    let result = scenario.run(&["steward", "--check", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let check: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(check["failure_limit_skips"]["state"], "read", "{check}");
    let skips = check["failure_limit_skips"]["facts"]
        .as_array()
        .unwrap()
        .clone();
    (check, skips)
}

fn last_seen(skip: &Value) -> chrono::DateTime<chrono::FixedOffset> {
    chrono::DateTime::parse_from_rfc3339(skip["last_seen_at"].as_str().unwrap()).unwrap()
}

#[test]
fn a_failure_limit_skip_shows_once_per_kind_past_the_checkpoint_until_a_pass_gets_through() {
    let scenario = Scenario::new();
    scenario.user_config_is(&format!("{CONFIG}[pickup]\nfailure_limit = 2\n"));
    for number in [4, 5] {
        scenario.issue_is(number, "OPEN");
        scenario.issue_labelled(number, &["agent-failed"]);
    }
    let passes = |at_limit: bool| {
        for pass in ["pickup", "triage"] {
            let result = scenario.run(&[pass]);
            assert_eq!(result.code, Some(0), "{pass}: {}", result.stderr);
            assert_eq!(
                result.stderr.contains("at the Failure limit"),
                at_limit,
                "{pass}: {}",
                result.stderr
            );
        }
    };

    passes(true);
    let (_, first) = failure_limit_skips(&scenario);
    let kinds: Vec<_> = first.iter().map(|skip| &skip["kind"]).collect();
    assert_eq!(kinds, ["Pickup run", "Triage run"], "{first:?}");
    for skip in &first {
        assert_eq!(skip["repository"], "acme/widgets");
        assert_eq!(skip["count"], 2);
        assert_eq!(skip["limit"], 2);
    }

    // The next tick's Activity window starts after these skips, and the
    // Activity log keeps each repeated skip only once.
    let checkpoint = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    write(&scenario, LAST_TICK, &format!("{checkpoint}\n"));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    passes(true);
    let (check, again) = failure_limit_skips(&scenario);
    let window = check["activity"]["facts"].as_array().unwrap();
    assert!(
        window
            .iter()
            .all(|line| !line["text"].as_str().unwrap().contains("Failure limit")),
        "{check}"
    );
    assert_eq!(again.len(), 2, "{again:?}");
    for (before, after) in first.iter().zip(&again) {
        assert_eq!(before["kind"], after["kind"]);
        assert!(last_seen(after) > last_seen(before), "{before} {after}");
    }
    let text = scenario.run(&["steward", "--check"]);
    assert_eq!(text.code, Some(0), "{}", text.stderr);
    let section = text
        .stdout
        .split("## Failure limit skips\n")
        .nth(1)
        .unwrap();
    for kind in ["Pickup run", "Triage run"] {
        assert!(
            section.contains(&format!(
                "acme/widgets: {kind} skipped at the Failure limit, 2 open agent-failed \
                 issues, pickup.failure_limit is 2, last seen "
            )),
            "{}",
            text.stdout
        );
    }

    // The Day shift takes #5 over: each idle Pass now gets through the gate.
    scenario.issue_labelled(5, &[]);
    passes(false);
    let (_, cleared) = failure_limit_skips(&scenario);
    assert!(cleared.is_empty(), "{cleared:?}");
    let text = scenario.run(&["steward", "--check"]);
    assert!(
        text.stdout.contains("## Failure limit skips\nnone\n"),
        "{}",
        text.stdout
    );
}
