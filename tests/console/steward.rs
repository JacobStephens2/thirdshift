use super::*;

#[test]
fn a_steward_tick_reads_two_peers_and_dismisses_only_on_the_owner() {
    let caller = support::Scenario::new();
    caller.user_config_is("[steward]\nowners = [\"acme\"]\n");
    caller.use_forwarding_triage_sandbox();
    let home = caller.path("home");
    fs::create_dir_all(home.join(".thirdshift/fleet")).unwrap();
    fs::write(home.join(".thirdshift/fleet/fleet.md"), "# Fleet\n").unwrap();

    let peers = ["east", "west"].map(|name| {
        let peer = support::Scenario::new();
        peer.user_config_is("[console]\nport = 0\n");
        peer.issue_is(7, "OPEN");
        let mut fixture = record(&peer.path("home"), 7, Some("failed"), 0);
        fixture["name"] = json!("acme/widgets#7");
        write_record(&peer.path("home"), 7, &fixture);
        let console = Console::start_command(peer.command(&["console", "--no-sign-in"]));
        let token = tokens::create(
            &peer.path("home"),
            "steward-origin",
            &["--scopes", "read,act"],
        );
        assert!(
            super::fleet::add(&home, name, &console.address, &token)
                .status
                .success()
        );
        (peer, console, token)
    });
    let checked = caller.run(&["steward", "--check", "--json"]);
    assert_eq!(checked.code, Some(0), "{}", checked.stderr);
    let check: Value = serde_json::from_str(&checked.stdout).unwrap();
    let machines = check["machines"]
        .as_array()
        .expect("paired machines in the Fleet check");
    assert_eq!(machines.len(), 2);
    let row = machines[0]["facts"]["needs_you"]["facts"]["rows"][0]["selector"]
        .as_str()
        .unwrap_or_else(|| panic!("no Needs you selector in {check:#}"));
    assert_eq!(machines[0]["name"], "east");
    assert_eq!(machines[1]["name"], "west");
    let west = machines[1]["facts"]["needs_you"]["facts"]["rows"][0]["selector"]
        .as_str()
        .unwrap();
    assert_eq!(
        west.rsplit_once("::").unwrap().1,
        row.rsplit_once("::").unwrap().1
    );
    let output = json!({"note": "Checked the Fleet.", "open": "# Open\n", "fleet": null,
        "actions": [
            {"do": "retry", "machine": "east", "row": row, "reason": "Try again."},
            {"do": "dismiss", "machine": "east", "row": row, "reason": "Resolved."}
        ], "questions": []});
    caller.agent_does(&format!(
        "cat check.json\ncat > steward-tick.json <<'JSON'\n{output}\nJSON\n"
    ));
    let tick = caller.run(&["steward"]);
    assert_eq!(tick.code, Some(0), "{}\n{}", tick.stdout, tick.stderr);
    assert!(
        tick.stdout.contains("scope: run"),
        "{}\n{}",
        tick.stdout,
        tick.stderr
    );
    assert!(
        tick.stderr
            .contains("1 done, 0 skipped, 0 failed, 1 proposal"),
        "{}",
        tick.stderr
    );
    let kept: Vec<_> = fs::read_dir(home.join(".thirdshift/logs/_machine/commands/steward"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| fs::read(path).unwrap())
        .collect();

    for (index, (peer, console, token)) in peers.iter().enumerate() {
        let status = api::json(console.get("/api/v1/status?all=true"));
        let row = status["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["repository"] == "acme/widgets")
            .unwrap();
        assert_eq!(row["dismissal"].is_object(), index == 0, "{row}");
        assert!(!check.to_string().contains(token));
        assert!(!tick.stdout.contains(token) && !tick.stderr.contains(token));
        assert!(
            kept.iter()
                .all(|file| !String::from_utf8_lossy(file).contains(token))
        );
        if index == 0 {
            let activity =
                fs::read_to_string(peer.path("home/.thirdshift/logs/acme/widgets/activity.log"))
                    .unwrap();
            assert!(
                activity.contains("the steward in steward-") && activity.contains(" from "),
                "{activity}"
            );
            assert!(!activity.contains(token));
        }
    }
}

#[test]
fn openapi_describes_steward_actions_as_json_requests() {
    let caller = support::Scenario::new();
    let document = caller.run(&["console", "openapi"]);
    assert_eq!(document.code, Some(0), "{}", document.stderr);
    let document: Value = serde_json::from_str(&document.stdout).unwrap();
    let body = &document["paths"]["/api/v1/steward/action"]["post"]["requestBody"]["content"];
    assert!(body["application/json"].is_object(), "{body}");
    let operation = &document["paths"]["/api/v1/steward/action"]["post"];
    assert_eq!(operation["security"], json!([{"ConsoleBearer": []}]));
    assert_eq!(operation["x-cli-twins"], json!([]));
}

#[test]
fn a_peer_retry_limit_question_names_its_owning_machine() {
    let caller = support::Scenario::new();
    caller.user_config_is("[steward]\nowners = [\"acme\"]\n");
    caller.use_forwarding_triage_sandbox();
    let home = caller.path("home");
    fs::create_dir_all(home.join(".thirdshift/fleet")).unwrap();
    fs::write(home.join(".thirdshift/fleet/fleet.md"), "# Fleet\n").unwrap();

    let peer = support::Scenario::new();
    peer.user_config_is("[console]\nport = 0\n");
    peer.issue_is(7, "OPEN");
    let peer_home = peer.path("home");
    record(&peer_home, 7, Some("failed"), 0);
    let fleet = peer_home.join(".thirdshift/fleet");
    fs::create_dir_all(&fleet).unwrap();
    let now = chrono::Local::now();
    fs::write(
        fleet.join("retries.json"),
        json!({"acme/widgets#7": [
            (now - chrono::Duration::hours(2)).to_rfc3339(),
            (now - chrono::Duration::hours(1)).to_rfc3339()
        ]})
        .to_string(),
    )
    .unwrap();
    let console = Console::start_command(peer.command(&["console", "--no-sign-in"]));
    let token = tokens::create(&peer_home, "steward-origin", &["--scopes", "read,run"]);
    assert!(
        super::fleet::add(&home, "east", &console.address, &token)
            .status
            .success()
    );

    let checked = caller.run(&["steward", "--check", "--json"]);
    assert_eq!(checked.code, Some(0), "{}", checked.stderr);
    let check: Value = serde_json::from_str(&checked.stdout).unwrap();
    let row = check["machines"][0]["facts"]["needs_you"]["facts"]["rows"][0]["selector"]
        .as_str()
        .unwrap();
    let output = json!({"note":"Checked the Fleet.", "open":"# Open\n", "fleet":null,
        "actions":[{"do":"rerun", "row":row, "harness":"claude", "machine":"east", "reason":"Retry on Claude."}],
        "questions":[]});
    caller.agent_does(&format!(
        "cat > steward-tick.json <<'JSON'\n{output}\nJSON\n"
    ));
    let tick = caller.run(&["steward"]);
    assert_eq!(tick.code, Some(0), "{}\n{}", tick.stdout, tick.stderr);
    let stored: Value = serde_json::from_slice(
        &fs::read(home.join(".thirdshift/logs/_machine/steward-questions.json")).unwrap(),
    )
    .unwrap();
    let question = stored["questions"][0]["question"].as_str().unwrap();
    assert!(question.contains("east"), "{question}");
    assert!(stored["questions"][0]["command"].is_null(), "{stored}");
}

#[test]
fn a_refused_peer_dismissal_has_no_unqualified_local_command() {
    let caller = support::Scenario::new();
    caller.user_config_is("[steward]\nowners = [\"acme\"]\n");
    caller.use_forwarding_triage_sandbox();
    let home = caller.path("home");
    let fleet = home.join(".thirdshift/fleet");
    fs::create_dir_all(&fleet).unwrap();
    fs::write(fleet.join("fleet.md"), "# Fleet\n").unwrap();
    let peer = support::Scenario::new();
    peer.user_config_is("[console]\nport = 0\n");
    peer.issue_is(7, "OPEN");
    peer.issue_labelled(7, &["agent-failed"]);
    let peer_home = peer.path("home");
    let mut fixture = record(&peer_home, 7, Some("failed"), 0);
    fixture["name"] = json!("acme/widgets#7");
    write_record(&peer_home, 7, &fixture);
    let console = Console::start_command(peer.command(&["console", "--no-sign-in"]));
    let token = tokens::create(&peer_home, "origin", &["--scopes", "read,act"]);
    assert!(
        super::fleet::add(&home, "east", &console.address, &token)
            .status
            .success()
    );
    let check = caller.run(&["steward", "--check", "--json"]);
    assert_eq!(check.code, Some(0), "{}", check.stderr);
    let document: Value = serde_json::from_str(&check.stdout).unwrap();
    let row = document["machines"][0]["facts"]["needs_you"]["facts"]["rows"][0]["selector"]
        .as_str()
        .unwrap();
    let output = json!({"note":"Checked east.", "open":"# Open", "fleet":null,
        "actions":[{"do":"dismiss", "machine":"east", "row":row, "reason":"Resolved."}],
        "questions":[]});
    caller.agent_does(&format!(
        "cat > steward-tick.json <<'JSON'\n{output}\nJSON\n"
    ));
    let tick = caller.run(&["steward"]);
    assert_eq!(tick.code, Some(0), "{}", tick.stderr);
    assert!(
        tick.stdout.contains("still has agent-failed"),
        "{}\n{}",
        tick.stdout,
        tick.stderr
    );
    let stored: Value = serde_json::from_slice(
        &fs::read(home.join(".thirdshift/logs/_machine/steward-questions.json")).unwrap(),
    )
    .unwrap();
    assert!(
        !stored["proposals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|proposal| {
                proposal.as_str().is_some_and(|command| {
                    command.starts_with("thirdshift dismiss ")
                        && command.contains(row)
                        && !command.contains("--machine east")
                })
            }),
        "{stored}"
    );
    assert!(
        stored["proposals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|proposal| {
                proposal.as_str().is_some_and(|command| {
                    command.contains(row) && command.ends_with("--machine east")
                })
            }),
        "{stored}"
    );
}

#[test]
fn a_paired_tick_leaves_waiting_triage_for_the_day_shift() {
    let caller = support::Scenario::new();
    caller.user_config_is("[steward]\nowners = [\"acme\"]\n");
    caller.use_forwarding_triage_sandbox();
    let home = caller.path("home");
    let fleet = home.join(".thirdshift/fleet");
    fs::create_dir_all(&fleet).unwrap();
    fs::write(fleet.join("fleet.md"), "# Fleet\n").unwrap();

    let peer = support::Scenario::new();
    peer.user_config_is("[console]\nport = 0\n");
    peer.issue_is(7, "OPEN");
    peer.issue_labelled(7, &["needs-triage"]);
    let peer_home = peer.path("home");
    let mut fixture = record(&peer_home, 7, Some("interrupted"), 0);
    fixture["name"] = json!("acme/widgets#7");
    write_record(&peer_home, 7, &fixture);
    fs::write(
        peer_home.join(".thirdshift/logs/acme/widgets/commands/issue/7-fixture.command.stop.json"),
        r#"{"who":"jacob","requeue":false}"#,
    )
    .unwrap();
    let console = Console::start_command(peer.command(&["console", "--no-sign-in"]));
    let token = tokens::create(&peer_home, "origin", &["--scopes", "read,act"]);
    assert!(
        super::fleet::add(&home, "east", &console.address, &token)
            .status
            .success()
    );
    let owner_row = || api::json(console.get("/api/v1/status?all=true"))["commands"][0].clone();
    let before = owner_row();
    assert_eq!(before["group"], "needs you", "{before}");
    assert_eq!(before["needs_you_kind"], "triage", "{before}");

    let check = caller.run(&["steward", "--check", "--json"]);
    assert_eq!(check.code, Some(0), "{}", check.stderr);
    let check: Value = serde_json::from_str(&check.stdout).unwrap();
    let row = check["machines"][0]["facts"]["needs_you"]["facts"]["rows"][0]["selector"]
        .as_str()
        .unwrap();
    let output = json!({"note":"Checked east.", "open":"# Open\n", "fleet":null,
        "actions":[{"do":"dismiss", "machine":"east", "row":row, "reason":"Resolved."}],
        "questions":[]});
    caller.agent_does(&format!(
        "cat > steward-tick.json <<'JSON'\n{output}\nJSON\n"
    ));

    let tick = caller.run(&["steward"]);

    assert_eq!(tick.code, Some(0), "{}\n{}", tick.stdout, tick.stderr);
    assert_eq!(
        owner_row()["group"],
        "needs you",
        "{}\n{}",
        tick.stdout,
        tick.stderr
    );
    assert!(
        tick.stderr
            .contains("0 done, 0 skipped, 0 failed, 1 proposal"),
        "{}\n{}",
        tick.stdout,
        tick.stderr
    );
    assert!(
        tick.stdout.contains("still has needs-triage"),
        "{}\n{}",
        tick.stdout,
        tick.stderr
    );

    let dismissed = reqwest::blocking::Client::new()
        .post(format!("{}/api/v1/dismiss", console.address))
        .bearer_auth(token)
        .form(&[("command", "acme/widgets#7")])
        .send()
        .unwrap();
    assert_eq!(dismissed.status(), 200, "{}", dismissed.text().unwrap());
    let after = owner_row();
    assert_eq!(after["group"], "done", "{after}");
    assert_eq!(after["dismissal"]["kind"], "Triage", "{after}");
    assert_eq!(after["dismissal"]["source"], "Console", "{after}");
}

#[test]
fn a_peer_check_reads_recent_activity_after_its_clock_moves_back() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let log = home
        .path()
        .join(".thirdshift/logs/acme/widgets/activity.log");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    let now = chrono::Utc::now().naive_utc();
    let activity = "Ticket run #42 merged after the clock went back";
    fs::write(
        &log,
        format!(
            "{} {activity}\n",
            (now - chrono::TimeDelta::seconds(10)).format("%Y-%m-%d %H:%M:%S")
        ),
    )
    .unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_thirdshift"));
    let mut command = Console::command(binary, home.path(), true);
    command.env("TZ", "UTC");
    let console = Console::start_command(command);
    let since = (now + chrono::TimeDelta::minutes(30)).format("%Y-%m-%dT%H:%M:%S");
    let document =
        api::json(console.get(&format!("/api/v1/steward/check?machine=true&since={since}")));
    assert_eq!(document["activity"]["facts"][0]["text"], activity);
}

#[test]
fn a_steward_tick_keeps_a_peers_activity_until_a_read_completes() {
    use std::time::{Duration, Instant};

    let caller = support::Scenario::new();
    caller.user_config_is("[steward]\nowners = [\"acme\"]\n");
    caller.use_forwarding_triage_sandbox();
    let home = caller.path("home");
    fs::create_dir_all(home.join(".thirdshift/fleet")).unwrap();
    fs::write(home.join(".thirdshift/fleet/fleet.md"), "# Fleet\n").unwrap();
    caller.agent_does(
        r##"note='Checked the Fleet.'
for machine in local peer; do
    if grep -q "$machine Activity before completion" check.json; then
        note="$note Saw $machine Activity before completion."
    fi
done
cat > steward-tick.json <<JSON
{"note":"$note","open":"# Open","fleet":null,"actions":[],"questions":[]}
JSON
"##,
    );
    let peer = support::Scenario::new();
    peer.user_config_is("[console]\nport = 0\n");
    let console = Console::start_command(peer.command(&["console", "--no-sign-in"]));
    let peer_home = peer.path("home");
    let pair = || {
        let token = tokens::create(&peer_home, "origin", &["--scopes", "read"]);
        assert!(
            super::fleet::add(&home, "west", &console.address, &token)
                .status
                .success()
        );
    };
    pair();

    let fleet = home.join(".thirdshift/fleet");
    let completion = fleet.join("last-tick-ended");
    let legacy = json!({"west": {
        "address": console.address,
        "through": "2000-01-02T00:00:00"
    }, "absent": {
        "address": "http://absent.example.test",
        "through": "2000-01-01T00:00:00"
    }});
    let legacy_file = fleet.join("machine-activity.json");
    fs::write(&legacy_file, legacy.to_string()).unwrap();
    fs::write(fleet.join("last-tick"), "2000-01-02 00:00:00\n").unwrap();
    let local_log = home.join(".thirdshift/logs/acme/widgets/activity.log");
    let log = peer_home.join(".thirdshift/logs/acme/widgets/activity.log");
    for (log, event) in [(&local_log, "local"), (&log, "peer")] {
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(
            log,
            format!(
                "2000-01-02 00:00:01 Ticket run #41 merged: {event} Activity before completion\n"
            ),
        )
        .unwrap();
    }
    fs::create_dir(&completion).unwrap();
    let failed = caller.run(&["steward"]);
    assert_ne!(failed.code, Some(0), "{}", failed.stderr);
    assert!(
        failed.stderr.contains("last-tick-ended"),
        "{}",
        failed.stderr
    );
    for event in ["local", "peer"] {
        assert!(
            failed
                .stdout
                .contains(&format!("{event} Activity before completion")),
            "{}",
            failed.stdout
        );
    }
    fs::remove_dir(&completion).unwrap();

    let first = caller.run(&["steward"]);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    for event in ["local", "peer"] {
        assert!(
            first
                .stdout
                .contains(&format!("{event} Activity before completion")),
            "the retry did not reread {event} Activity: {}",
            first.stdout
        );
    }
    let next = caller.run(&["steward", "--check", "--json"]);
    assert_eq!(next.code, Some(0), "{}", next.stderr);
    let facts: Value = serde_json::from_str(&next.stdout).unwrap();
    assert_eq!(facts["activity"]["facts"], json!([]));
    assert_eq!(
        facts["machines"][0]["facts"]["activity"]["facts"],
        json!([])
    );
    assert_eq!(fs::read_to_string(legacy_file).unwrap(), legacy.to_string());
    let saved: Value = serde_json::from_slice(&fs::read(completion).unwrap()).unwrap();
    assert_eq!(
        saved["machine_activity"]["west"]["address"],
        legacy["west"]["address"]
    );
    assert_eq!(saved["machine_activity"]["absent"], legacy["absent"]);

    let activity_at = chrono::Local::now().naive_local();
    assert_eq!(
        peer.run(&["console", "token", "revoke", "origin"]).code,
        Some(0)
    );
    fs::write(
        &log,
        format!(
            "{} Ticket run #42 merged while unreachable\n",
            activity_at.format("%Y-%m-%d %H:%M:%S")
        ),
    )
    .unwrap();

    // Include older and unreachable Consoles alongside the refused token.
    let older = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    older.set_nonblocking(true).unwrap();
    let unavailable = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let config = home.join(".thirdshift/config.toml");
    let settings = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!(
            r#"{settings}
[[console.fleet]]
name = "older"
address = "http://{}"
[[console.fleet]]
name = "offline"
address = "http://{}"
"#,
            older.local_addr().unwrap(),
            unavailable.local_addr().unwrap()
        ),
    )
    .unwrap();
    let credentials = home.join(".thirdshift/credentials.toml");
    let saved = fs::read_to_string(&credentials).unwrap();
    fs::write(
        &credentials,
        format!("{saved}\nolder = 'fake-older-token'\noffline = 'fake-offline-token'\n"),
    )
    .unwrap();
    let check = std::thread::scope(|scope| {
        let observed = scope.spawn(|| caller.run(&["steward", "--check"]));
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut stream = loop {
            match older.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "Fleet check never reached the old Console"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        use std::io::Write as _;
        let body = r#"{"version":1,"now":"old"}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        observed.join().unwrap()
    });
    assert_eq!(check.code, Some(1), "{}", check.stderr);
    for (machine, reason) in [
        ("west", "refused the token"),
        ("older", "needs an update"),
        ("offline", "unreachable"),
    ] {
        assert!(check.stderr.contains(machine), "{}", check.stderr);
        assert!(check.stdout.contains(reason), "{}", check.stdout);
    }
    fs::write(config, settings).unwrap();
    fs::write(credentials, saved).unwrap();

    let missed = caller.run(&["steward"]);
    assert_eq!(missed.code, Some(0), "{}", missed.stderr);
    assert!(missed.stderr.contains("west unread"), "{}", missed.stderr);
    let deadline = Instant::now() + Duration::from_secs(10);
    while chrono::Local::now().naive_local() < activity_at + chrono::TimeDelta::seconds(1) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    pair();
    let unread_activity = peer_home.join(".thirdshift/logs/acme/broken/activity.log");
    fs::create_dir_all(&unread_activity).unwrap();
    let incomplete = caller.run(&["steward"]);
    assert_eq!(incomplete.code, Some(0), "{}", incomplete.stderr);
    assert!(
        incomplete.stderr.contains("west Activity log"),
        "{}",
        incomplete.stderr
    );
    fs::remove_dir(unread_activity).unwrap();

    let recovered = caller.run(&["steward", "--check", "--json"]);
    assert_eq!(recovered.code, Some(0), "{}", recovered.stderr);
    let facts: Value = serde_json::from_str(&recovered.stdout).unwrap();
    assert_eq!(
        facts["machines"][0]["facts"]["activity"]["facts"][0]["text"],
        "Ticket run #42 merged while unreachable"
    );
    assert_eq!(caller.run(&["steward"]).code, Some(0));
    let next = caller.run(&["steward", "--check", "--json"]);
    let facts: Value = serde_json::from_str(&next.stdout).unwrap();
    assert_eq!(
        facts["machines"][0]["facts"]["activity"]["facts"],
        json!([])
    );
}

/// A `gh` that answers the fleet check's two reads with fixed JSON.
const GH: &str = r#"#!/bin/sh
case "$2" in
rate_limit) echo '{"resources":{"core":{"remaining":4321,"limit":5000,"reset":4102444800},"graphql":{"remaining":4999,"limit":5000,"reset":4102444800}}}' ;;
search/issues) echo '{"total_count":1,"incomplete_results":false,"items":[{"number":7,"title":"Widgets fail","html_url":"https://github.com/acme/widgets/issues/7","repository_url":"https://api.github.com/repos/acme/widgets","labels":[{"name":"agent-failed"}]}]}' ;;
*) exit 1 ;;
esac
"#;

#[test]
fn the_steward_check_api_answers_the_cli_json() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let config = home.path().join(".thirdshift/config.toml");
    let settings = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!("{settings}\n[steward]\nowners = [\"acme\"]\n"),
    )
    .unwrap();
    let bin = home.path().join("console-fixture-bin");
    fs::create_dir_all(&bin).unwrap();
    support::write_executable(&bin.join("gh"), GH);
    fs::create_dir_all(home.path().join(".thirdshift/fleet")).unwrap();
    fs::write(
        home.path().join(".thirdshift/fleet/last-tick"),
        "2000-01-01 09:00:03\n",
    )
    .unwrap();
    fs::write(
        home.path().join(".thirdshift/fleet/last-tick-ended"),
        r#"{"at":"2000-01-01T09:00:05Z","suspended_seconds":0,"started":"2000-01-01T09:00:03","activity_after":"2000-01-01T09:00:01"}"#,
    )
    .unwrap();
    let widgets = home.path().join(".thirdshift/logs/acme/widgets");
    fs::create_dir_all(&widgets).unwrap();
    fs::write(
        widgets.join("triage.failure-limit"),
        r#"{"count":3,"limit":3,"last_seen_at":"2000-01-01T09:00:02Z"}"#,
    )
    .unwrap();
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home.path());
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let output = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
        .args(["steward", "--check", "--json"])
        .env("HOME", home.path())
        .env("PATH", std::env::join_paths(paths).unwrap())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("other.example.test unread"), "{stderr}");
    let mut cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    // The CLI reports the link-only entry. The local API only reads its owner.
    let machines = cli.as_object_mut().unwrap().remove("machines").unwrap();
    let machines = machines.as_array().unwrap();
    assert_eq!(machines.len(), 1, "{machines:?}");
    assert_eq!(machines[0]["name"], "other.example.test");
    assert_eq!(machines[0]["state"], "unread");
    let mut observed = api::json(console.get("/api/v1/steward/check"));
    assert_eq!(observed["version"], 1);
    assert_eq!(
        observed["since"],
        json!({"at": "2000-01-01 09:00:01", "last_tick": true})
    );
    assert_eq!(observed["quota"]["facts"]["rest"]["remaining"], 4321);
    assert_eq!(observed["agent_failed"]["facts"][0]["number"], 7);
    assert_eq!(
        observed["failure_limit_skips"]["facts"],
        json!([{
            "repository": "acme/widgets", "kind": "Triage run", "count": 3, "limit": 3,
            "last_seen_at": "2000-01-01T09:00:02Z"
        }])
    );
    for document in [&mut cli, &mut observed] {
        document.as_object_mut().unwrap().remove("now");
        assert_eq!(document["resources"]["state"], "read");
        assert!(document["resources"]["facts"]["available_disk_mb"].is_number());
        document.as_object_mut().unwrap().remove("resources");
    }
    assert_eq!(observed, cli);
}

/// A steward tick's record, as `thirdshift steward` writes it in the
/// machine's folder: no repository, its one `steward` stage and Session trace.
#[test]
fn the_console_shows_a_steward_tick_on_the_machine() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    let name = "steward-20261215T100000-0500";
    let folder = home.join(".thirdshift/logs/_machine/commands/steward");
    fs::create_dir_all(&folder).unwrap();
    let started = (chrono::Local::now() - chrono::Duration::minutes(5)).to_rfc3339();
    let trace = folder.join(format!("{name}~fixture-steward.logs.jsonl"));
    fs::write(&trace, "").unwrap();
    let record = serde_json::json!({
        "version": 2, "kind": "Steward tick", "repository": null, "name": name,
        "issue": null, "hostname": "fixture", "process_id": 0, "process_start": "gone",
        "harness": "claude", "model": null, "effort": null,
        "started_at": started, "ended_at": started,
        "stages": [{"name": "steward", "began_at": started, "session_log": trace}],
        "session_log": trace, "outcome": "failed",
        "cause": "the steward session's steward-tick.json is not valid tick output",
        "issue_branch": null, "pull_request": null
    });
    fs::write(
        folder.join(format!("{name}.command.json")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    fs::write(
        folder.join(format!("{name}.log")),
        "Steward tick starting\n",
    )
    .unwrap();
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home);

    let inbox = console.get("/").text().unwrap();
    let needs_you = section(&inbox, "needs you");
    assert!(
        needs_you.contains(&format!("{name} on the machine")),
        "{needs_you}"
    );
    assert!(
        needs_you.contains("<span class=\"command-kind\">Steward tick</span>"),
        "{needs_you}"
    );
    let peek = console.get(&format!("/peek?command={name}"));
    assert_eq!(peek.status(), 200);
    assert!(peek.text().unwrap().contains("not valid tick output"));
    let log = console.get(&format!("/log?command={name}"));
    assert_eq!(log.status(), 200);
    assert!(log.text().unwrap().contains("Steward tick starting"));
}

/// An open Steward question is a Needs you row on the Console, with its
/// text and proposed command escaped as the session wrote them.
#[test]
fn the_console_shows_an_open_steward_question_escaped() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    let machine = home.join(".thirdshift/logs/_machine");
    fs::create_dir_all(&machine).unwrap();
    let asked = (chrono::Local::now() - chrono::Duration::hours(2)).to_rfc3339();
    let questions = serde_json::json!({"questions": [{
        "id": "pause-sandbox-crons",
        "question": "Pause <script>alert(1)</script> & the crons?\nThey failed twice.",
        "command": "crontab -l | grep -v '<sandbox>' | crontab -",
        "asked_at": asked,
    }]});
    fs::write(
        machine.join("steward-questions.json"),
        serde_json::to_vec(&questions).unwrap(),
    )
    .unwrap();
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home);

    let inbox = console.get("/").text().unwrap();
    let needs_you = section(&inbox, "needs you");
    for part in [
        "data-state=\"Question\"",
        "data-command=\"steward-question:pause-sandbox-crons\"",
        "<span class=\"issue-title\">pause-sandbox-crons</span>",
        "Pause &#60;script&#62;alert(1)&#60;/script&#62; &#38; the crons?",
        "They failed twice.",
        "<code>crontab -l | grep -v &#39;&#60;sandbox&#62;&#39; | crontab -</code>",
        "Copy proposed command",
        ">Dismiss</button>",
    ] {
        assert!(needs_you.contains(part), "{part:?} in:\n{needs_you}");
    }
    assert!(!inbox.contains("<script>alert(1)"), "{inbox}");
    assert!(
        !needs_you.contains("Command logs and Session traces"),
        "{needs_you}"
    );
}

/// The Console API lists an open Steward question for a Fleet machine that
/// asks for machine rows, and dismisses it as the CLI does.
#[test]
fn the_api_lists_and_dismisses_a_steward_question() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    let machine = home.join(".thirdshift/logs/_machine");
    fs::create_dir_all(&machine).unwrap();
    let questions = serde_json::json!({"questions": [{
        "id": "pause-sandbox-crons", "question": "Pause the sandbox crons?",
        "command": "crontab -l", "asked_at": chrono::Local::now().to_rfc3339(),
    }], "proposals": []});
    fs::write(
        machine.join("steward-questions.json"),
        serde_json::to_vec(&questions).unwrap(),
    )
    .unwrap();
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home);
    let question = |path: &str| {
        api::json(console.get(path))["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["source"] == "steward_question")
            .cloned()
    };

    // An older Fleet machine, which can't read machine rows, isn't sent it.
    assert_eq!(question("/api/v1/status?all=true"), None);
    let row = question("/api/v1/status?all=true&machine_commands=true").unwrap();
    assert_eq!(row["group"], "needs you", "{row}");
    assert_eq!(row["question"]["command"], "crontab -l", "{row}");

    let token = super::tokens::create(home, "laptop", &["--scopes", "read,act"]);
    let dismissed = reqwest::blocking::Client::new()
        .post(format!("{}/api/v1/dismiss", console.address))
        .bearer_auth(token)
        .form(&[("command", "steward-question:pause-sandbox-crons")])
        .send()
        .unwrap();
    assert_eq!(dismissed.status(), 200);
    let row = question("/api/v1/status?all=true&machine_commands=true").unwrap();
    assert_eq!(row["group"], "resolved", "{row}");
    assert!(!row["dismissal"].is_null(), "{row}");
}

/// A steward three hourly ticks behind waits in this machine's Needs you,
/// in the page and the API, with no logs to open; Cron jobs says when a
/// steward entry's schedule can't be read.
#[test]
fn the_console_shows_a_steward_that_has_missed_three_ticks() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    let fleet = home.join(".thirdshift/fleet");
    fs::create_dir_all(&fleet).unwrap();
    let last_tick = (chrono::Local::now() - chrono::Duration::minutes(3 * 60 + 5))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    fs::write(fleet.join("last-tick"), format!("{last_tick}\n")).unwrap();
    let machine = home.join(".thirdshift/logs/_machine");
    fs::create_dir_all(&machine).unwrap();
    let day_ago = (chrono::Local::now() - chrono::Duration::days(1)).to_rfc3339();
    fs::write(
        machine.join("steward-entries.json"),
        serde_json::json!({
            "entries": ["0 * * * * thirdshift steward"],
            "seen": {"at": day_ago, "suspended_seconds": 0}
        })
        .to_string(),
    )
    .unwrap();
    let booted = (chrono::Local::now() - chrono::Duration::days(2)).to_rfc3339();
    let mut command = Console::command(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home, true);
    command
        .env("THIRDSHIFT_TEST_BOOTED_AT", booted)
        .env("THIRDSHIFT_TEST_SUSPENDED_SECONDS", "0");
    let console = Console::start_command(command);
    // `steward --check` is no tick, so its schedule needs no reading.
    fs::write(
        home.join("crontab"),
        "0 * * * * thirdshift steward\n@reboot thirdshift steward --check\n",
    )
    .unwrap();
    support::write_executable(
        &home.join("console-fixture-bin/crontab"),
        "#!/bin/sh\n[ \"$1\" = -l ] || exit 99\ncat \"$HOME/crontab\"\n",
    );

    let inbox = console.get("/").text().unwrap();
    let needs_you = section(&inbox, "needs you");
    let row = needs_you
        .split("<li class=\"command")
        .find(|row| row.contains("data-state=\"Missed ticks\""))
        .unwrap_or_else(|| panic!("no Missed ticks row: {needs_you}"));
    assert!(
        row.contains(&format!(
            "No steward tick has completed since {last_tick} · schedule 0 * * * *"
        )),
        "{row}"
    );
    assert!(
        row.contains("<span class=\"command-kind\">Steward tick</span>"),
        "{row}"
    );
    assert!(!row.contains("Command logs and Session traces"), "{row}");
    assert!(!row.contains("Dismiss"), "{row}");
    let status = api::json(console.get("/api/v1/status?machine_commands=true"));
    let missed: Vec<_> = status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["needs_you_kind"] == "missed")
        .collect();
    assert_eq!(missed.len(), 1, "{status:#}");
    assert_eq!(missed[0]["last_tick"], last_tick.as_str());

    fs::write(home.join("crontab"), "@reboot thirdshift steward\n").unwrap();
    let inbox = console.get("/").text().unwrap();
    assert!(!inbox.contains("Missed ticks"), "{inbox}");
    let cronjobs = console.get("/cronjobs").text().unwrap();
    assert!(
        cronjobs.contains(
            "@reboot</bdi>: thirdshift can&#39;t read this schedule (it runs only when the machine starts)"
        ),
        "{cronjobs}"
    );
}
