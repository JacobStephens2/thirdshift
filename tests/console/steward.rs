use super::*;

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
        "2026-12-15 09:00:00\n",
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
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut observed = api::json(console.get("/api/v1/steward/check"));
    assert_eq!(observed["quota"]["facts"]["rest"]["remaining"], 4321);
    assert_eq!(observed["agent_failed"]["facts"][0]["number"], 7);
    for document in [&mut cli, &mut observed] {
        document.as_object_mut().unwrap().remove("now");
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
