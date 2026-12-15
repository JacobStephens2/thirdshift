//! A Command that belongs to the machine, not a repository: its record names
//! no repository and lives in the machine's folder beside the repositories'.
use super::*;

use super::watching::{FixtureProcess, start};

const FOLDER: &str = ".thirdshift/logs/_machine/commands/process";
const NAME: &str = "process-20261215T100000-0500";

/// A Custom process record with no repository, ended with `outcome` or live
/// in `pid`. Its Command log says what it printed.
fn machine_record(home: &Path, outcome: Option<&str>, pid: Option<u32>) -> Value {
    let started = (chrono::Local::now() - chrono::Duration::minutes(30)).to_rfc3339();
    let record = json!({
        "version": 2, "kind": "Process", "repository": null, "name": NAME,
        "process_name": "fleet-check", "issue": null,
        "hostname": "fixture", "process_id": pid.unwrap_or(0),
        "process_start": pid.map_or_else(|| "gone".into(), start),
        "harness": "claude", "model": null, "effort": null,
        "started_at": started, "ended_at": outcome.map(|_| started.clone()),
        "stages": [{"name": "implement", "began_at": started, "session_log": null}],
        "session_log": null, "outcome": outcome,
        "cause": outcome.map(|_| "the fleet check failed"),
        "issue_branch": null, "pull_request": null
    });
    let folder = home.join(FOLDER);
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join(format!("{NAME}.command.json")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    fs::write(folder.join(format!("{NAME}.log")), "fleet check output\n").unwrap();
    record
}

fn thirdshift(home: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
        .args(args)
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn machine_row(status: &Value) -> &Value {
    status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == NAME)
        .unwrap_or_else(|| panic!("no machine Command in {status}"))
}

#[test]
fn status_show_and_logs_read_a_machine_command_live_and_ended_with_a_null_repository() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    let mut work = FixtureProcess(Command::new("sleep").arg("60").spawn().unwrap());
    for live in [true, false] {
        if live {
            machine_record(home, None, Some(work.0.id()));
        } else {
            machine_record(home, Some("failed"), None);
        }
        let status = api::cli(home, &["status", "--local", "--all", "--json"]);
        let row = machine_row(&status);
        assert!(row["repository"].is_null(), "{row}");
        assert_eq!(row["state"], if live { "live" } else { "ended" }, "{row}");
        let text = thirdshift(home, &["status", "--local", "--all"]);
        assert!(
            text.contains("Process fleet-check on the machine"),
            "{text}"
        );
        assert!(!text.contains("acme/widgets"), "{text}");

        let shown = api::cli(home, &["show", NAME, "--json"]);
        assert!(shown["command"]["repository"].is_null(), "{shown}");
        assert_eq!(shown["command"]["name"], NAME, "{shown}");
        let shown = thirdshift(home, &["show", NAME]);
        assert!(shown.starts_with("Process fleet-check"), "{shown}");
        assert!(shown.contains("_machine/commands/process"), "{shown}");

        assert_eq!(thirdshift(home, &["logs", NAME]), "fleet check output\n");
        let log = api::cli(home, &["logs", NAME, "--json"]);
        assert_eq!(log["contents"], "fleet check output\n", "{log}");
        let listed = api::cli(home, &["logs", "--json"]);
        let entry = listed["logs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|log| log["command"] == NAME)
            .unwrap_or_else(|| panic!("{listed}"));
        assert!(entry["repository"].is_null(), "{entry}");
        assert_eq!(entry["live"], live, "{entry}");
    }
    let _ = work.0.kill();
}

#[test]
fn the_console_groups_opens_and_filters_out_a_machine_command() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    machine_record(home, Some("failed"), None);
    record(home, 7, Some("failed"), 0);
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home);

    let inbox = console.get("/").text().unwrap();
    let needs_you = section(&inbox, "needs you");
    assert!(
        needs_you.contains("Process fleet-check on the machine"),
        "{needs_you}"
    );
    let filtered = console.get("/?repository=acme%2Fwidgets").text().unwrap();
    assert!(!filtered.contains("fleet-check"), "{filtered}");
    assert!(filtered.contains("acme/widgets"), "{filtered}");
    // Its choices name repositories only: the machine is not one.
    assert!(!inbox.contains("<option>the machine</option>"), "{inbox}");

    let command = format!("command={NAME}");
    let peek = console.get(&format!("/peek?{command}"));
    assert_eq!(peek.status(), 200);
    assert!(peek.text().unwrap().contains("fleet-check"));
    assert_eq!(console.get(&format!("/waterfall?{command}")).status(), 200);
    let tree = span_tree(&console, NAME);
    assert!(!tree["spans"].as_array().unwrap().is_empty(), "{tree}");
    let log = console.get(&format!("/log?{command}"));
    assert_eq!(log.status(), 200);
    assert!(log.text().unwrap().contains("fleet check output"));
    let logs = console.get("/logs").text().unwrap();
    assert!(logs.contains("data-repository=\"the machine\""), "{logs}");
    for (page, shown) in [
        ("/lanes", "Process fleet-check on the machine"),
        ("/stages", "Process fleet-check on the machine"),
        ("/history", "Process fleet-check on the machine"),
        ("/metrics", "<td>the machine</td>"),
    ] {
        let response = console.get(page);
        assert_eq!(response.status(), 200, "{page}");
        let html = response.text().unwrap();
        assert!(html.contains(shown), "{page}: {html}");
    }

    // A Fleet machine on an older version reads every repository as text,
    // so its plain request leaves the row out; a newer one asks for it.
    let older = api::json(console.get("/api/v1/status?all=true"));
    assert!(
        older["commands"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["repository"].is_string()),
        "{older}"
    );
    let newer = api::json(console.get("/api/v1/status?all=true&machine_commands=true"));
    assert!(machine_row(&newer)["repository"].is_null(), "{newer}");
}

#[test]
fn dismiss_and_stop_act_on_a_machine_command_by_its_id() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    machine_record(home, Some("failed"), None);
    let dismissed = api::cli(home, &["dismiss", NAME, "--json"]);
    assert_eq!(dismissed["name"], NAME, "{dismissed}");
    let activity = fs::read_to_string(home.join(".thirdshift/logs/_machine/activity.log")).unwrap();
    assert!(
        activity.contains(&format!("{NAME} dismissed from the CLI")),
        "{activity}"
    );
    let status = api::cli(home, &["status", "--local", "--all", "--json"]);
    assert_eq!(machine_row(&status)["group"], "done", "{status}");
    api::cli(home, &["dismiss", NAME, "--undo", "--json"]);
    let status = api::cli(home, &["status", "--local", "--all", "--json"]);
    assert_eq!(machine_row(&status)["group"], "needs you", "{status}");

    let mut work = FixtureProcess(Command::new("sleep").arg("60").spawn().unwrap());
    machine_record(home, None, Some(work.0.id()));
    let stopped = api::cli(home, &["stop", NAME, "--json"]);
    assert_eq!(stopped["name"], NAME, "{stopped}");
    assert_eq!(
        stopped["outcome"], "died before recording an outcome",
        "{stopped}"
    );
    let ended = work.0.wait().unwrap();
    assert!(!ended.success(), "the Command's process was not signalled");
    assert!(
        home.join(FOLDER)
            .join(format!("{NAME}.command.stop.json"))
            .is_file()
    );
}

#[test]
fn metrics_count_a_machine_command_unless_filtered_by_repository() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    machine_record(home, Some("failed"), None);
    record(home, 7, Some("failed"), 0);
    let rows = |args: &[&str]| {
        let metrics = api::cli(home, args);
        metrics["weeks"].as_array().unwrap().clone()
    };
    let every = rows(&["metrics", "--json"]);
    assert!(
        every
            .iter()
            .any(|row| row["kind"] == "Process" && row["repository"].is_null()),
        "{every:?}"
    );
    let filtered = rows(&["metrics", "--repo", "acme/widgets", "--json"]);
    assert!(!filtered.is_empty());
    assert!(
        filtered
            .iter()
            .all(|row| row["repository"] == "acme/widgets"),
        "{filtered:?}"
    );
    let text = thirdshift(home, &["metrics"]);
    assert!(text.contains("Process"), "{text}");
}

#[test]
fn a_paired_machine_shows_its_peers_machine_command_and_still_reads_its_metrics() {
    let local_home = tempfile::tempdir().unwrap();
    let remote_home = tempfile::tempdir().unwrap();
    configure(local_home.path());
    configure(remote_home.path());
    machine_record(remote_home.path(), Some("failed"), None);
    let binary = Path::new(env!("CARGO_BIN_EXE_thirdshift"));
    let remote = Console::start(binary, remote_home.path());
    let token = tokens::create(remote_home.path(), "watcher", &[]);
    let paired = fleet::add(local_home.path(), "remote", &remote.address, &token);
    assert!(paired.status.success(), "{paired:?}");

    let status = api::cli(local_home.path(), &["status", "--json"]);
    let machine = status["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|machine| machine["name"] == "remote")
        .unwrap();
    assert_eq!(machine["reachability"], "ok", "{status}");
    let row = machine_row(&status);
    assert_eq!(row["machine_name"], "remote", "{row}");
    assert!(row["repository"].is_null(), "{row}");
    let text = thirdshift(local_home.path(), &["status"]);
    assert!(
        text.contains("Process fleet-check on the machine"),
        "{text}"
    );

    let local = Console::start(binary, local_home.path());
    // The Console reads its Fleet in the background while a page watches.
    let _events = reqwest::blocking::Client::new()
        .get(format!("{}/events", local.address))
        .send()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let inbox = local.get("/").text().unwrap();
        if section(&inbox, "needs you").contains("Process fleet-check on the machine") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{inbox}");
        std::thread::sleep(Duration::from_millis(25));
    }
    // Fleet metrics count no Custom process, but must still read the peer.
    let metrics = api::cli(local_home.path(), &["metrics", "--fleet", "--json"]);
    let machines = metrics["machines"].as_array().unwrap();
    assert!(
        machines
            .iter()
            .any(|machine| machine["name"] == "remote" && machine["status"] == "ok"),
        "{metrics}"
    );
}

/// `/api/v1/status` is `status --local --json`'s twin once asked for the
/// machine's Commands, as a newer Fleet machine asks (ADR 0026, amended).
#[test]
fn api_status_is_the_twin_of_local_status_json() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    machine_record(home, Some("failed"), None);
    let cli = api::cli(home, &["status", "--local", "--all", "--json"]);
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home);
    let api = api::json(console.get("/api/v1/status?all=true&machine_commands=true"));
    let names = |s: &Value| {
        s["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&cli), names(&api));
}

#[test]
fn an_older_peer_keeps_repository_failures_collapsed_under_a_machine_command() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    let mut repository = machine_record(home, Some("failed"), None);
    let earlier = (chrono::Local::now() - chrono::Duration::hours(2)).to_rfc3339();
    repository["repository"] = json!("acme/widgets");
    repository["name"] = json!("process-20261214T100000-0500");
    repository["started_at"] = json!(earlier);
    repository["ended_at"] = json!(earlier);
    repository["stages"][0]["began_at"] = json!(earlier);
    let folder = home.join(".thirdshift/logs/acme/widgets/commands/process");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("process-20261214T100000-0500.command.json"),
        serde_json::to_vec(&repository).unwrap(),
    )
    .unwrap();
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home);
    let older = api::json(console.get("/api/v1/status?all=true"));
    let rows: Vec<&Value> = older["commands"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| {
            std::iter::once(row).chain(row["collapsed"].as_array().into_iter().flatten())
        })
        .collect();
    assert!(
        rows.iter().any(|row| row["repository"] == "acme/widgets"),
        "{older}"
    );
}

#[test]
fn the_history_api_lists_a_machine_command_like_its_cli_twin() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    configure(home);
    machine_record(home, Some("failed"), None);
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home);
    let history = api::json(console.get("/api/v1/history"));
    machine_row(&history);
}
