//! Background GitHub reads through the Console's HTTP and status seams.
use super::*;
use support::Scenario;

fn start(scenario: &Scenario) -> Console {
    start_binary(scenario, Path::new(env!("CARGO_BIN_EXE_thirdshift")))
}

fn start_binary(scenario: &Scenario, binary: &Path) -> Console {
    let mut command = Command::new(binary);
    command
        .args(["console", "--no-sign-in"])
        .env_clear()
        .env("HOME", scenario.path("home"))
        .env("XDG_CONFIG_HOME", scenario.path("home/.config"))
        .env(
            "PATH",
            format!(
                "{}:{}",
                scenario.path("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("FAKE_GH_STATE", scenario.path("gh-state.json"))
        .env("FAKE_GH_RECORD", scenario.path("gh-calls.json"))
        .env("THIRDSHIFT_GITHUB_INTERVAL_MS", "250");
    Console::start_command(command)
}

fn pr_is(scenario: &Scenario, state: &str) {
    let mut gh = scenario.gh_state();
    gh["prs"] = json!([{
        "number": 10, "url": "https://github.com/acme/widgets/pull/10",
        "head": "issue-81", "base": "main", "state": state, "isDraft": false,
        "mergedAt": if state == "MERGED" { Some(chrono::Local::now().to_rfc3339()) } else { None },
    }]);
    scenario.write_gh_state(&gh);
}

fn group(page: &str, name: &str) -> String {
    section(page, name).to_owned()
}

fn events(console: &Console) -> BufReader<reqwest::blocking::Response> {
    BufReader::new(console.get("/events"))
}

fn wait_for(console: &Console, stream: &mut impl BufRead, name: &str) {
    loop {
        assert!(sse_event(stream).contains("event: commands"));
        let subject = if name == "ready for review" {
            "acme/widgets#10"
        } else {
            "acme/widgets#81"
        };
        if group(&console.get("/").text().unwrap(), name).contains(subject) {
            return;
        }
    }
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let began = std::time::Instant::now();
    while !condition() {
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "background read did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Kill the Console and return its `gh` calls once they settle. A fake `gh`
/// it spawned before the kill can still record its call afterwards.
fn stop(console: Console, scenario: &Scenario) -> Vec<Vec<String>> {
    drop(console);
    let mut calls = scenario.gh_calls();
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let now = scenario.gh_calls();
        if now == calls {
            return calls;
        }
        calls = now;
    }
}

fn hold_first_read(scenario: &Scenario) {
    fs::create_dir(scenario.path("bin/held")).unwrap();
    fs::rename(scenario.path("bin/gh"), scenario.path("bin/held/gh")).unwrap();
    support::write_executable(
        &scenario.path("bin/gh"),
        "#!/bin/sh\nif ! test -f \"$FAKE_GH_STATE.started\"; then\n  touch \"$FAKE_GH_STATE.started\"\n  sleep 2\nfi\nexec \"$(dirname \"$0\")/held/gh\" \"$@\"\n",
    );
}

fn assert_idle_events(console: &Console, duration: Duration) {
    let response = reqwest::blocking::Client::builder()
        .timeout(duration)
        .build()
        .unwrap()
        .get(format!("{}/events", console.address))
        .send()
        .unwrap();
    let mut stream = BufReader::new(response);
    assert!(sse_event(&mut stream).contains("event: commands"));
    let began = std::time::Instant::now();
    loop {
        let mut line = String::new();
        match stream.read_line(&mut line) {
            Ok(0) => panic!("Inbox stream closed"),
            Ok(_) => assert!(
                !line.starts_with("event: commands")
                    || began.elapsed() < Duration::from_millis(500),
                "unchanged read woke the Inbox: {line}"
            ),
            Err(_) => {
                assert!(
                    began.elapsed() >= duration - Duration::from_millis(500),
                    "stream failed before idle observation"
                );
                break;
            }
        }
    }
}

#[test]
fn pull_request_titles_refresh_live_and_survive_failed_reads() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("ready for review"), 0);
    pr_is(&scenario, "OPEN");
    let mut gh = scenario.gh_state();
    gh["prs"][0]["title"] = json!("First PR title");
    scenario.write_gh_state(&gh);
    assert_eq!(scenario.run(&["status", "--json"]).code, Some(0));
    let console = start(&scenario);
    let ready = group(&console.get("/").text().unwrap(), "ready for review");
    assert!(ready.contains("First PR title"), "{ready}");
    let mut stream = events(&console);
    assert!(sse_event(&mut stream).contains("event: commands"));
    gh["prs"][0]["title"] = json!("Renamed <review> & ship");
    scenario.write_gh_state(&gh);
    loop {
        assert!(sse_event(&mut stream).contains("event: commands"));
        let ready = group(&console.get("/").text().unwrap(), "ready for review");
        if ready.contains("Renamed &#60;review&#62; &#38; ship") {
            break;
        }
    }
    drop(stream);
    stop(console, &scenario);
    scenario.gh_fails("api graphql");
    age_answer(&home, 600);
    let output = scenario.run(&["status", "--json"]);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    let status: Value = serde_json::from_str(&output.stdout).unwrap();
    assert!(status["github_failure"].is_string(), "{status}");
    assert_eq!(
        status["commands"][0]["github"]["subjects"]["https://github.com/acme/widgets/pull/10"]["facts"]
            ["title"],
        "Renamed <review> & ship"
    );
    let console = start(&scenario);
    let ready = group(&console.get("/").text().unwrap(), "ready for review");
    assert!(
        ready.contains("Renamed &#60;review&#62; &#38; ship"),
        "{ready}"
    );
    assert!(
        ready.contains("href=\"https://github.com/acme/widgets/pull/10\""),
        "{ready}"
    );
    let calls = stop(console, &scenario);
    assert!(
        calls
            .iter()
            .any(|args| args.iter().any(|arg| arg.contains("url title state"))),
        "{calls:?}"
    );
}

#[test]
fn mergeability_changes_wake_ready_rows_independently_of_ci() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("ready for review"), 0);
    pr_is(&scenario, "OPEN");
    let mut gh = scenario.gh_state();
    gh["prs"][0]["commits"] =
        json!({"nodes": [{"commit": {"statusCheckRollup": {"state": "SUCCESS"}}}]});
    scenario.write_gh_state(&gh);
    let console = start(&scenario);
    let mut stream = events(&console);
    wait_for(&console, &mut stream, "ready for review");
    for (mergeable, kept, conflict) in [
        ("MERGEABLE", "mergeable", false),
        ("CONFLICTING", "conflicting", true),
        ("UNKNOWN", "unknown", false),
        ("CONFLICTING", "conflicting", true),
        ("MERGEABLE", "mergeable", false),
    ] {
        gh["prs"][0]["mergeable"] = json!(mergeable);
        scenario.write_gh_state(&gh);
        loop {
            assert!(sse_event(&mut stream).contains("event: commands"));
            let output = scenario.run(&["status", "--json"]);
            assert_eq!(output.code, Some(0), "{}", output.stderr);
            let status: Value = serde_json::from_str(&output.stdout).unwrap();
            let row = &status["commands"][0];
            assert!(row["github_mergeable"].is_string(), "{status}");
            if row["github_mergeable"] != kept {
                continue;
            }
            let page = console.get("/").text().unwrap();
            let ready = group(&page, "ready for review");
            if ready.contains("class=\"merge-conflict\"") == conflict {
                assert!(ready.contains("data-ci=\"CI green\""), "{ready}");
                assert!(ready.contains("acme/widgets#10"), "{ready}");
                assert_eq!(row["group"], "ready for review", "{row}");
                assert_eq!(row["github_ci"], "green", "{row}");
                let output = scenario.run(&["status"]);
                assert!(output.stdout.contains("CI green"), "{}", output.stdout);
                assert_eq!(
                    output.stdout.contains("Merge conflict"),
                    conflict,
                    "{}",
                    output.stdout
                );
                break;
            }
        }
    }
    drop(stream);
    let before = stop(console, &scenario);
    let output = scenario.run(&["status", "--json"]);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    assert_eq!(
        scenario.gh_calls(),
        before,
        "status must reuse mergeability"
    );
}

#[test]
fn ready_rows_show_current_ci_and_status_reuses_it() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("ready for review"), 0);
    pr_is(&scenario, "OPEN");
    let console = start(&scenario);
    let mut stream = events(&console);
    wait_for(&console, &mut stream, "ready for review");
    assert!(group(&console.get("/").text().unwrap(), "ready for review").contains("CI unknown"));
    drop(stream);
    for (rollup, label, ci) in [
        (json!({"state": "SUCCESS"}), "CI green", "green"),
        (json!({"state": "FAILURE"}), "CI red", "red"),
        (json!({"state": "PENDING"}), "CI pending", "pending"),
        (json!({"state": "ERROR"}), "CI red", "red"),
        (json!({"state": "EXPECTED"}), "CI pending", "pending"),
        (Value::Null, "No CI checks", "no_checks"),
        (json!({"state": "UNRECOGNIZED"}), "CI unknown", "unknown"),
    ] {
        let mut stream = events(&console);
        let mut gh = scenario.gh_state();
        gh["prs"][0]["commits"] = json!({"nodes": [{"commit": {"statusCheckRollup": rollup}}]});
        scenario.write_gh_state(&gh);
        // Only a CI change occurs: it must wake an already open Inbox.
        let badge = format!("data-ci=\"{label}\"");
        loop {
            assert!(sse_event(&mut stream).contains("event: commands"));
            let page = console.get("/").text().unwrap();
            if group(&page, "ready for review").contains(&badge) {
                break;
            }
        }
        let output = scenario.run(&["status", "--json"]);
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        let status: Value = serde_json::from_str(&output.stdout).unwrap();
        assert_eq!(status["commands"][0]["github_ci"], ci, "{status}");
        let output = scenario.run(&["status"]);
        assert!(output.stdout.contains(label), "{}", output.stdout);
    }
    let before = stop(console, &scenario);
    let output = scenario.run(&["status", "--json"]);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    assert_eq!(
        scenario.gh_calls(),
        before,
        "status must reuse the kept CI answer"
    );
}

#[test]
fn ready_rows_flag_stale_green_ci_with_a_first_parent_count() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("ready for review"), 0);
    pr_is(&scenario, "OPEN");
    let [fork, head, first, side, tip, current] =
        ['a', 'b', 'c', 'd', 'e', 'f'].map(|ch| ch.to_string().repeat(40));
    let mut gh = scenario.gh_state();
    gh["prs"][0]["headRefOid"] = json!(head);
    gh["prs"][0]["baseRef"] = json!({"target": {"oid": tip}});
    gh["prs"][0]["commits"] =
        json!({"nodes": [{"commit": {"statusCheckRollup": {"state": "SUCCESS"}}}]});
    gh["comparisons"] = json!({
        (format!("repos/acme/widgets/compare/{head}...{tip}?per_page=1")):
            {"merge_base_commit": {"sha": fork}},
        (format!("repos/acme/widgets/compare/{fork}...{tip}?per_page=100&page=1")):
            {"total_commits": 3, "commits": [
                {"sha": first, "parents": [{"sha": fork}]},
                {"sha": side, "parents": [{"sha": fork}]},
                {"sha": tip, "parents": [{"sha": first}, {"sha": side}]}
            ]},
        (format!("repos/acme/widgets/compare/{current}...{tip}?per_page=1")):
            {"merge_base_commit": {"sha": tip}}
    });
    scenario.write_gh_state(&gh);

    let console = start(&scenario);
    let mut stream = events(&console);
    wait_for(&console, &mut stream, "ready for review");
    let ready = || group(&console.get("/").text().unwrap(), "ready for review");
    let note = "2 merges behind main: CI result predates them";
    wait_until(|| ready().contains(note));
    assert!(ready().contains("CI green"));
    assert_idle_events(&console, Duration::from_secs(2));

    gh["prs"][0]["headRefOid"] = json!(current);
    scenario.write_gh_state(&gh);
    wait_until(|| !ready().contains(note));
    assert!(ready().contains("CI green"));
}

#[test]
fn github_merge_wakes_open_inbox_and_status_reuses_the_answer() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("ready for review"), 0);
    let mut other = record(&home, 82, Some("ready for review"), 0);
    other["pull_request"] = json!("https://github.com/acme/widgets/pull/11");
    write_record(&home, 82, &other);
    pr_is(&scenario, "OPEN");
    let mut gh = scenario.gh_state();
    let checks = |state| json!({"nodes": [{"commit": {"statusCheckRollup": {"state": state}}}]});
    gh["prs"][0]["commits"] = checks("SUCCESS");
    gh["prs"].as_array_mut().unwrap().push(json!({
        "number": 11, "url": "https://github.com/acme/widgets/pull/11",
        "head": "issue-82", "base": "main", "state": "OPEN", "isDraft": false,
        "commits": checks("PENDING"),
    }));
    scenario.write_gh_state(&gh);
    fs::create_dir(scenario.path("bin/held")).unwrap();
    fs::rename(scenario.path("bin/gh"), scenario.path("bin/held/gh")).unwrap();
    support::write_executable(
        &scenario.path("bin/gh"),
        r#"#!/bin/sh
set -eu
case "${2:-}" in
  */compare/*)
    touch "$FAKE_GH_STATE.compare-started"
    while [ -f "$FAKE_GH_STATE" ] && [ ! -f "$FAKE_GH_STATE.compare-release" ]; do
      sleep 0.05
    done
    test -f "$FAKE_GH_STATE.compare-release"
    ;;
esac
exec "$(dirname "$0")/held/gh" "$@"
"#,
    );
    let console = start(&scenario);
    // Local records can display both PRs before the first GitHub answer.
    wait_until(|| {
        let page = console.get("/").text().unwrap();
        let ready = section(&page, "ready for review");
        ready.contains("acme/widgets#10")
            && ready.contains("acme/widgets#11")
            && ready.contains("CI green")
            && ready.contains("CI pending")
    });
    let mut stream = events(&console);
    assert!(sse_event(&mut stream).contains("event: commands"));

    let [fork, head, base] = ['a', 'b', 'c'].map(|ch| ch.to_string().repeat(40));
    gh["prs"][0]["state"] = json!("MERGED");
    gh["prs"][0]["mergedAt"] = json!(chrono::Local::now().to_rfc3339());
    gh["prs"][1]["commits"] = checks("SUCCESS");
    gh["prs"][1]["headRefOid"] = json!(head);
    gh["prs"][1]["baseRef"] = json!({"target": {"oid": base}});
    gh["comparisons"] = json!({
        (format!("repos/acme/widgets/compare/{head}...{base}?per_page=1")):
            {"merge_base_commit": {"sha": fork}},
        (format!("repos/acme/widgets/compare/{fork}...{base}?per_page=100&page=1")):
            {"total_commits": 1, "commits": [{"sha": base, "parents": [{"sha": fork}]}]},
    });
    scenario.write_gh_state(&gh);
    wait_until(|| scenario.path("gh-state.json.compare-started").exists());
    let page = loop {
        let event = next_sse_event(&mut stream)
            .expect("open Inbox did not show the merge while the Base comparison was held");
        assert!(event.contains("event: commands"), "{event}");
        let page = console.get("/").text().unwrap();
        if section(&page, "done").contains("acme/widgets#81") {
            break page;
        }
    };
    let ready = section(&page, "ready for review");
    assert!(!ready.contains("acme/widgets#10"));
    assert!(ready.contains("acme/widgets#11") && ready.contains("CI green"));
    fs::write(scenario.path("gh-state.json.compare-release"), "").unwrap();
    wait_until(|| {
        section(&console.get("/").text().unwrap(), "ready for review")
            .contains("1 merge behind main: CI result predates it")
    });
    // Stop the Console to distinguish status's reads from the background reads.
    drop(stream);
    let before = stop(console, &scenario);
    let output = scenario.run(&["status", "--json"]);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    let status: Value = serde_json::from_str(&output.stdout).unwrap();
    let merged = status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["group"] == "done")
        .expect("status did not show the merged pull request in Done");
    assert_eq!(merged["left_reason"], "pull request merged", "{status}");
    assert_eq!(
        scenario.gh_calls(),
        before,
        "status read GitHub instead of the Console's answer"
    );
}

#[test]
fn github_issue_closure_wakes_needs_you_and_status_reuses_the_answer() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("failed"), 10);
    scenario.issue_is(81, "OPEN");
    let console = start(&scenario);
    let mut stream = events(&console);
    // Local age would put this row in History; its first GitHub read must
    // still bring it into Needs you while the issue is open.
    wait_for(&console, &mut stream, "needs you");
    let closed = (chrono::Local::now() - chrono::Duration::hours(1)).to_rfc3339();
    let mut gh = scenario.gh_state();
    gh["issues"]["81"] = json!("CLOSED");
    gh["issue_closed_at"]["81"] = json!(closed);
    scenario.write_gh_state(&gh);
    wait_for(&console, &mut stream, "resolved");
    assert!(!group(&console.get("/").text().unwrap(), "needs you").contains("acme/widgets#81"));
    // Repeated issue reads keep their first label-absence timestamp, so
    // unchanged facts must leave open pages idle too.
    assert_idle_events(&console, Duration::from_secs(2));
    drop(stream);
    let before = stop(console, &scenario);
    let output = scenario.run(&["status", "--json"]);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    let status: Value = serde_json::from_str(&output.stdout).unwrap();
    let row = &status["commands"][0];
    assert_eq!(row["group"], "resolved", "{status}");
    assert_eq!(row["left_reason"], "issue closed", "{status}");
    assert_eq!(row["left_at"], closed, "{status}");
    assert_eq!(
        scenario.gh_calls(),
        before,
        "status read GitHub instead of the Console's answer"
    );
}

#[test]
fn unchanged_github_reads_leave_open_inbox_idle_and_keep_status_fresh() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("ready for review"), 0);
    pr_is(&scenario, "OPEN");
    assert_eq!(scenario.run(&["status", "--json"]).code, Some(0));
    age_answer(&home, 600);
    let config = fs::read(home.join(".thirdshift/config.toml")).unwrap();
    let console = start(&scenario);
    // No HTTP request has been made: the Console still reads for this machine.
    wait_until(|| scenario.gh_calls_of("api", "graphql").len() >= 3);
    assert_idle_events(&console, Duration::from_secs(2));
    assert!(scenario.gh_calls_of("api", "graphql").len() >= 6);
    let before = stop(console, &scenario);
    let output = scenario.run(&["status", "--json"]);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    let status: Value = serde_json::from_str(&output.stdout).unwrap();
    assert!(
        status["github_answer_age_seconds"].as_u64().unwrap() < 5,
        "{status}"
    );
    assert_eq!(scenario.gh_calls(), before);
    assert_eq!(
        fs::read(home.join(".thirdshift/config.toml")).unwrap(),
        config
    );
}

#[test]
fn inbox_remains_responsive_during_a_blocked_github_read() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("ready for review"), 0);
    pr_is(&scenario, "OPEN");
    // Hold gh at its external seam. A finite pause also bounds cleanup if an
    // assertion fails while the Console is waiting for this child.
    hold_first_read(&scenario);
    let console = start(&scenario);
    wait_until(|| scenario.path("gh-state.json.started").exists());
    let began = std::time::Instant::now();
    assert!(
        group(&console.get("/").text().unwrap(), "ready for review").contains("acme/widgets#10")
    );
    let mut stream = events(&console);
    assert!(sse_event(&mut stream).contains("event: commands"));
    assert!(
        began.elapsed() < Duration::from_secs(1),
        "GitHub blocked HTTP"
    );
    // Wait for the owned gh call before ending the fixture.
    wait_until(|| !scenario.gh_calls_of("api", "graphql").is_empty());
}

#[test]
fn history_freezes_do_not_wake_an_unchanged_inbox() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    let mut old = record(&home, 80, Some("ready for review"), 30);
    old["pull_request"] = json!("https://github.com/acme/widgets/pull/11");
    write_record(&home, 80, &old);
    record(&home, 81, Some("ready for review"), 2);
    pr_is(&scenario, "OPEN");
    let mut gh = scenario.gh_state();
    let merged = (chrono::Local::now() - chrono::Duration::days(20)).to_rfc3339();
    gh["prs"].as_array_mut().unwrap().push(json!({
        "number": 11, "url": "https://github.com/acme/widgets/pull/11",
        "head": "issue-80", "base": "main", "state": "MERGED", "isDraft": false,
        "mergedAt": merged,
    }));
    scenario.write_gh_state(&gh);
    // The first answer moves the old row to History. The Console's next
    // read must keep that row's facts without disturbing the current row.
    assert_eq!(scenario.run(&["status", "--json"]).code, Some(0));
    hold_first_read(&scenario);
    let console = start(&scenario);
    wait_until(|| scenario.path("gh-state.json.started").exists());
    // The header carries live host measurements, so compare what follows it.
    let inbox = || {
        let page = console.get("/").text().unwrap();
        page.split_once("</header>").unwrap().1.to_string()
    };
    let before = inbox();
    assert!(!before.contains("acme/widgets#80"));
    assert_idle_events(&console, Duration::from_secs(3));
    assert_eq!(inbox(), before);
    assert!(scenario.gh_calls_of("api", "graphql").len() >= 2);
}

#[test]
fn a_binary_update_interrupts_an_inflight_github_read() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("ready for review"), 0);
    fs::remove_file(scenario.path("bin/gh")).unwrap();
    support::write_executable(
        &scenario.path("bin/gh"),
        "#!/bin/sh\ntouch \"$HOME/gh-started\"\nsleep 4\nexit 1\n",
    );
    let binary = home.join("thirdshift");
    support::copy_executable(Path::new(env!("CARGO_BIN_EXE_thirdshift")), &binary);
    let console = start_binary(&scenario, &binary);
    wait_until(|| home.join("gh-started").exists());
    let replacement = home.join("replacement");
    support::write_executable(
        &replacement,
        "#!/bin/sh\nprintf 'replacement executed\\n'\n",
    );
    fs::rename(replacement, binary).unwrap();
    let restarted = console.lines.recv_timeout(Duration::from_secs(2));
    if restarted.is_err() {
        // Let the finite held child finish and be reaped even on a regression.
        let _ = console.lines.recv_timeout(Duration::from_secs(6));
    }
    assert_eq!(restarted.unwrap(), "replacement executed");
}

fn age_answer(home: &Path, seconds: u64) {
    for name in ["github-inbox.json", "github-inbox.refreshed"] {
        fs::File::options()
            .write(true)
            .open(home.join(".thirdshift/logs").join(name))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(seconds))
            .unwrap();
    }
}

#[test]
fn failure_warning_wakes_open_inbox_and_recovers() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("ready for review"), 10);
    pr_is(&scenario, "OPEN");
    assert_eq!(scenario.run(&["status", "--json"]).code, Some(0));
    age_answer(&home, 600);
    hold_first_read(&scenario);
    let console = start(&scenario);
    wait_until(|| scenario.path("gh-state.json.started").exists());
    // Start observing while the good read is blocked. Its unchanged answer
    // must stay quiet, but a later failure becoming stale must wake this page.
    let mut stream = events(&console);
    assert!(sse_event(&mut stream).contains("event: commands"));
    wait_until(|| scenario.gh_calls_of("api", "graphql").len() >= 2);
    wait_until(|| {
        fs::metadata(home.join(".thirdshift/logs/github-inbox.refreshed"))
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap()
            < Duration::from_secs(5)
    });
    let mut gh = scenario.gh_state();
    gh["failing"] = json!(["api graphql"]);
    gh["failing_stderr"] = json!("HTTP 401: Bad credentials <signed out>");
    scenario.write_gh_state(&gh);
    // A successful read may still be in flight and would overwrite an aged
    // answer. Wait for the Console to retain the failure before moving time.
    wait_until(|| {
        let output = scenario.run(&["status", "--json"]);
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        let status: Value = serde_json::from_str(&output.stdout).unwrap();
        status["github_failure"]
            .as_str()
            .is_some_and(|failure| failure.contains("HTTP 401: Bad credentials <signed out>"))
    });
    assert!(
        !console
            .get("/")
            .text()
            .unwrap()
            .contains("latest read failed")
    );
    age_answer(&home, 299);
    loop {
        assert!(sse_event(&mut stream).contains("event: commands"));
        let page = console.get("/").text().unwrap();
        if page.contains("GitHub last answered at") {
            assert!(
                page.contains("HTTP 401: Bad credentials &#60;signed out&#62;"),
                "{page}"
            );
            assert!(group(&page, "ready for review").contains("acme/widgets#10"));
            break;
        }
    }
    let output = scenario.run(&["status", "--json"]);
    let status: Value = serde_json::from_str(&output.stdout).unwrap();
    let answered =
        chrono::DateTime::parse_from_rfc3339(status["github_last_answered_at"].as_str().unwrap())
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("GitHub last answered at %Y-%m-%d %H:%M ")
            .to_string();
    let page = console.get("/").text().unwrap();
    assert!(page.contains(&answered), "{answered} not in {page}");
    gh["failing"] = json!([]);
    scenario.write_gh_state(&gh);
    pr_is(&scenario, "MERGED");
    drop(stream);
    let mut stream = events(&console);
    wait_for(&console, &mut stream, "resolved");
    assert!(
        !console
            .get("/")
            .text()
            .unwrap()
            .contains("latest read failed")
    );
}

#[test]
fn quota_deadlines_use_local_minutes_and_seasonal_zone_names_only_in_html() {
    let year = chrono::Datelike::year(&chrono::Utc::now()) + 1;
    for (date, time) in [("01-15", "08:25 EST"), ("07-15", "09:25 EDT")] {
        let reset = format!("{year}-{date}T13:25:06Z");
        let local = format!("{year}-{date} {time}");
        for (resource, description) in [("core", "REST requests"), ("graphql", "GraphQL points")] {
            let scenario = Scenario::new();
            let home = scenario.path("home");
            configure(&home);
            record(&home, 81, Some("ready for review"), 10);
            pr_is(&scenario, "OPEN");
            assert_eq!(scenario.run(&["status", "--json"]).code, Some(0));
            age_answer(&home, 600);
            let mut gh = scenario.gh_state();
            gh["rate_limits"][resource] = json!({
                "remaining": 493,
                "reset": chrono::DateTime::parse_from_rfc3339(&reset).unwrap().timestamp(),
            });
            scenario.write_gh_state(&gh);
            assert_eq!(scenario.run(&["pickup"]).code, Some(0));
            let mut command = scenario.command(&["console", "--no-sign-in"]);
            command.env("TZ", "America/New_York");
            let console = Console::start_command(command);
            let page = console.get("/?section=overview").text().unwrap();
            assert!(
                page.contains(&format!("493 {description} remaining")),
                "{page}"
            );
            assert!(
                page.contains(&format!("Inbox reads paused until {local}")),
                "missing local Inbox deadline {local}"
            );
            assert!(
                page.contains(&format!("GitHub Quota wait until {local}")),
                "missing local Quota wait deadline {local}"
            );
            assert!(raw_instants(&page).is_empty(), "{:?}", raw_instants(&page));
            let status = api::json(console.get("/api/v1/status"));
            assert!(
                status["github_quota_wait"]
                    .as_str()
                    .unwrap()
                    .contains(&reset),
                "{status}"
            );
            chrono::DateTime::parse_from_rfc3339(
                status["github_last_answered_at"].as_str().unwrap(),
            )
            .unwrap();
            let text = scenario.run(&["status"]);
            assert!(text.stdout.contains(&reset), "{}", text.stdout);
        }
    }
}

#[test]
fn console_and_status_share_both_quota_reserves_and_resume_at_reset() {
    for (resource, description) in [("graphql", "GraphQL points"), ("core", "REST requests")] {
        let scenario = Scenario::new();
        let home = scenario.path("home");
        configure(&home);
        record(&home, 81, Some("ready for review"), 10);
        pr_is(&scenario, "OPEN");
        assert_eq!(scenario.run(&["status", "--json"]).code, Some(0));
        age_answer(&home, 600);
        let mut gh = scenario.gh_state();
        gh["rate_limits"][resource] = json!({
            "remaining": 499,
            "reset": (chrono::Utc::now() + chrono::Duration::seconds(4)).timestamp(),
        });
        scenario.write_gh_state(&gh);
        let console = start(&scenario);
        wait_until(|| console.get("/").text().unwrap().contains(description));
        let page = console.get("/").text().unwrap();
        assert!(page.contains("499"));
        assert!(page.contains("until"));
        assert!(group(&page, "ready for review").contains("acme/widgets#10"));
        let before = scenario.gh_calls();
        let text = scenario.run(&["status"]);
        assert!(text.stdout.contains(description), "{}", text.stdout);
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(
            scenario.gh_calls(),
            before,
            "Console or status read before reset"
        );
        gh["rate_limits"][resource]["remaining"] = json!(5000);
        scenario.write_gh_state(&gh);
        pr_is(&scenario, "MERGED");
        let mut stream = events(&console);
        // The warning expires with the clock; the row moves only after the
        // background read resumes and observes the merged pull request.
        wait_for(&console, &mut stream, "resolved");
        assert!(!console.get("/").text().unwrap().contains(description));
        assert!(scenario.gh_calls_of("api", "graphql").len() >= 2);
        drop(stream);
        drop(console);
        assert!(!scenario.run(&["status"]).stdout.contains("Warning:"));
    }
}

#[test]
fn inbox_shows_a_pass_quota_wait_and_updates_when_the_machine_record_expires() {
    let scenario = Scenario::new();
    configure(&scenario.path("home"));
    let mut gh = scenario.gh_state();
    gh["rate_limits"]["core"] = json!({
        "remaining": 499,
        "reset": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
    });
    scenario.write_gh_state(&gh);
    assert_eq!(scenario.run(&["pickup"]).code, Some(0));
    let console = start(&scenario);
    let page = console.get("/").text().unwrap();
    assert!(page.contains("Pickup last fired"), "{page}");
    assert!(page.contains("class=\"github-quota-wait\""), "{page}");
    assert!(page.contains("GitHub Quota wait until"), "{page}");
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
        .get(format!("{}/events", console.address))
        .send()
        .unwrap();
    let mut stream = BufReader::new(response);
    assert!(sse_event(&mut stream).contains("event: commands"));
    assert_idle_events(&console, Duration::from_secs(1));
    let path = scenario.path("home/.thirdshift/github-quota.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for wait in record["waits"].as_array_mut().unwrap() {
        wait["reset_at"] = json!((chrono::Utc::now() + chrono::Duration::seconds(6)).to_rfc3339());
    }
    fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
    loop {
        let event = sse_event(&mut stream);
        assert!(event.contains("event: commands"));
        if !console
            .get("/")
            .text()
            .unwrap()
            .contains("class=\"github-quota-wait\"")
        {
            break;
        }
    }
    assert!(
        !console
            .get("/")
            .text()
            .unwrap()
            .contains("class=\"github-quota-wait\"")
    );
    drop(stream);
    drop(console);
}

#[test]
fn relearning_quota_identity_without_a_wait_keeps_the_inbox_idle() {
    let scenario = Scenario::new();
    let home = scenario.path("home");
    configure(&home);
    record(&home, 81, Some("failed"), 10);
    scenario.issue_is(81, "OPEN");
    let console = start(&scenario);
    let mut first = events(&console);
    wait_for(&console, &mut first, "needs you");
    assert_idle_events(&console, Duration::from_secs(1));
    // Keep the first subscription alive so this one does not restart the observer.
    let mut stream = events(&console);
    assert!(sse_event(&mut stream).contains("event: commands"));
    let path = scenario.path("home/.thirdshift/github-quota.json");
    assert!(path.exists());
    fs::remove_file(&path).unwrap();
    let began = std::time::Instant::now();
    loop {
        let mut line = String::new();
        match stream.read_line(&mut line) {
            Ok(0) => panic!("Inbox stream closed"),
            Ok(_) => assert!(
                !line.starts_with("event: commands"),
                "identity bookkeeping woke the Inbox: {line}"
            ),
            Err(_) => {
                assert!(began.elapsed() >= Duration::from_secs(2));
                break;
            }
        }
    }
    assert!(path.exists(), "the quota identity was not relearned");
    assert!(scenario.gh_calls_of("api", "user").len() >= 2);
    drop(stream);
    drop(first);
    drop(console);
}
