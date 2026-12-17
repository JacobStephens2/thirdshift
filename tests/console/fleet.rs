use super::*;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::Output;

#[test]
fn cli_config_selects_the_owning_machine_and_keeps_access_settings_refused() {
    let caller = tempfile::tempdir().unwrap();
    let owner = tempfile::tempdir().unwrap();
    configure(caller.path());
    configure(owner.path());
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), owner.path());
    let token = tokens::create(owner.path(), "caller", &["--scopes", "admin"]);
    assert!(
        add(caller.path(), "owner", &console.address, &token)
            .status
            .success()
    );
    let changed = api::cli(
        caller.path(),
        &[
            "config",
            "spec.parallel",
            "5",
            "--machine",
            "owner",
            "--json",
        ],
    );
    assert_eq!(changed["value"], 5);
    assert_eq!(
        api::cli(owner.path(), &["config", "spec.parallel", "--json"])["value"],
        5
    );
    assert_eq!(
        api::cli(caller.path(), &["config", "spec.parallel", "--json"])["value"],
        3
    );
    let refused = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
        .env("HOME", caller.path())
        .args([
            "config",
            "console.allowed_emails",
            "['intruder@example.test']",
            "--machine",
            "owner",
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("access"),
        "{refused:?}"
    );
    let log = api::cli(owner.path(), &["console", "log", "--json"]);
    assert!(
        log.as_array()
            .unwrap()
            .iter()
            .any(|e| e["email"] == "caller" && e["event"] == "api-call")
    );
}

pub(super) fn add(home: &Path, name: &str, address: &str, token: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
        .args(["console", "fleet", "add", name, address])
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = writeln!(child.stdin.take().unwrap(), "{token}");
    child.wait_with_output().unwrap()
}

#[test]
fn cli_remote_dismiss_and_undo_use_only_the_owning_machine() {
    let caller = tempfile::tempdir().unwrap();
    let owner = tempfile::tempdir().unwrap();
    configure(caller.path());
    configure(owner.path());
    let mut fixture = record(owner.path(), 7, Some("failed"), 0);
    fixture["name"] = json!("acme/widgets#7");
    write_record(owner.path(), 7, &fixture);
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), owner.path());
    let token = tokens::create(owner.path(), "caller", &["--scopes", "read,act"]);
    assert!(
        add(caller.path(), "owner", &console.address, &token)
            .status
            .success()
    );
    let before = api::cli(caller.path(), &["console", "log", "--json"]);
    let dismissed = api::cli(
        caller.path(),
        &["dismiss", "widgets#7", "--machine", "owner", "--json"],
    );
    assert_eq!(dismissed["dismissal"]["who"], "token caller");
    let undone = api::cli(
        caller.path(),
        &[
            "dismiss",
            "widgets#7",
            "--machine",
            "owner",
            "--undo",
            "--json",
        ],
    );
    assert_eq!(undone["undone"], true);
    for (options, expected) in [
        (
            vec!["dismiss", "widgets#7", "--machine", "owner"],
            "dismissed acme/widgets#7 from Needs you\n",
        ),
        (
            vec!["dismiss", "widgets#7", "--machine", "owner", "--undo"],
            "took back the dismissal of acme/widgets#7\n",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
            .args(options)
            .env("HOME", caller.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    }
    assert_eq!(
        api::cli(caller.path(), &["console", "log", "--json"]),
        before
    );
    assert!(
        !caller
            .path()
            .join(".thirdshift/logs/acme/widgets/activity.log")
            .exists()
    );
    let activity = fs::read_to_string(
        owner
            .path()
            .join(".thirdshift/logs/acme/widgets/activity.log"),
    )
    .unwrap();
    assert!(activity.contains("by token caller"), "{activity}");
}

#[test]
fn remote_other_account_rows_have_no_controls_and_refuse_forced_actions() {
    let caller = tempfile::tempdir().unwrap();
    configure(caller.path());
    let machine = other_accounts::Machine::new();
    machine.setting("conductor");
    record(&machine.home("conductor"), 7, Some("failed"), 0);
    let owner = Console::start_command({
        let mut command = machine.command();
        command.args(["console", "--no-sign-in"]);
        command
    });
    let token = tokens::create(
        &machine.home("serving"),
        "caller",
        &["--scopes", "read,act"],
    );
    assert!(
        add(caller.path(), "owner", &owner.address, &token)
            .status
            .success()
    );
    let console = Console::start_command({
        let mut command = Command::new(env!("CARGO_BIN_EXE_thirdshift"));
        command
            .args(["console", "--no-sign-in"])
            .env("HOME", caller.path())
            .env("THIRDSHIFT_FLEET_INTERVAL_MS", "100");
        command
    });
    let _events = console.get("/events");
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let html = console.get("/").text().unwrap();
        if let Some(row) = html
            .split("<li class=\"command")
            .find(|row| row.contains("account-tag"))
        {
            assert!(row.contains("conductor"));
            assert!(
                !row.contains(">Dismiss</button>") && !row.contains(">Stop</button>"),
                "{row}"
            );
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{html}");
        std::thread::sleep(Duration::from_millis(25));
    }
    let refused = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
        .args(["dismiss", "widgets#7", "--machine", "owner", "--json"])
        .env("HOME", caller.path())
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("read-only"),
        "{refused:?}"
    );
}

fn stand_in() -> (std::net::TcpListener, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    (listener, address)
}

fn inbox_request(listener: &std::net::TcpListener, all: bool) -> std::net::TcpStream {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(
                    line,
                    format!("GET /api/v1/status?all={all}&machine_commands=true HTTP/1.1\r\n")
                );
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                return stream;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "Inbox request never arrived"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("{error}"),
        }
    }
}

fn reply(stream: &mut std::net::TcpStream, code: u16, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {code} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn status_merges_paired_inboxes_without_regrouping_their_rows() {
    let local_home = tempfile::tempdir().unwrap();
    let remote_home = tempfile::tempdir().unwrap();
    configure(local_home.path());
    configure(remote_home.path());
    let mut local_record = record(local_home.path(), 71, Some("failed"), 0);
    local_record["issue"] = Value::Null;
    write_record(local_home.path(), 71, &local_record);
    let mut remote_record = record(remote_home.path(), 72, Some("merged"), 0);
    remote_record["issue"] = Value::Null;
    write_record(remote_home.path(), 72, &remote_record);
    let binary = Path::new(env!("CARGO_BIN_EXE_thirdshift"));
    let remote = Console::start(binary, remote_home.path());
    let _local = Console::start(binary, local_home.path());
    let token = tokens::create(remote_home.path(), "watcher", &[]);
    let paired = add(local_home.path(), "remote", &remote.address, &token);
    assert!(paired.status.success(), "{paired:?}");
    let status = api::cli(local_home.path(), &["status", "--json"]);
    let rows = status["commands"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{status}");
    assert_eq!(status["version"], 2);
    let local = rows
        .iter()
        .find(|row| row["machine_name"] == status["hostname"])
        .unwrap();
    assert_eq!(local["group"], "needs you");
    let other = rows
        .iter()
        .find(|row| row["machine_name"] == "remote")
        .unwrap();
    assert_eq!(
        other["machine"],
        api::json(remote.get("/api/v1/whoami"))["hostname"]
    );
    assert_eq!(other["group"], "done");
    let machines = status["machines"].as_array().unwrap();
    assert_eq!(machines.len(), 2, "{status}");
    for machine in machines {
        assert_eq!(machine["reachability"], "ok");
        assert!(
            chrono::DateTime::parse_from_rfc3339(machine["fetched_at"].as_str().unwrap()).is_ok()
        );
        assert!(machine["error"].is_null());
    }
}

#[test]
fn status_groups_ready_pull_requests_in_text_and_keeps_json_commands() {
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_thirdshift"));
    for home in [&local, &remote] {
        configure(home.path());
    }
    let urls = [
        "https://github.com/Acme/Widgets/pull/116/",
        "https://github.com/acme/widgets/pull/116",
    ];
    for (home, number, url) in [(&local, 71, urls[0]), (&remote, 72, urls[1])] {
        let mut ready = record(home.path(), number, Some("ready for review"), 0);
        ready["pull_request"] = json!(url);
        write_record(home.path(), number, &ready);
        let ci = if number == 71 { "green" } else { "red" };
        fs::write(
            home.path().join(".thirdshift/logs/github-inbox.json"),
            json!({"version": 1, "subjects": {(url): {"state": "Open", "ci": ci, "title": "Keep search filters in the URL"}}}).to_string(),
        ).unwrap();
    }
    let remote_console = Console::start(binary, remote.path());
    let token = tokens::create(remote.path(), "watcher", &[]);
    assert!(
        add(local.path(), "remote", &remote_console.address, &token)
            .status
            .success()
    );

    let text = |args: &[&str]| {
        let output = Command::new(binary)
            .arg("status")
            .args(args)
            .env("HOME", local.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    for (args, expected_members) in [
        (&[][..], 2),
        (&["--local"][..], 1),
        (&["--machine", "remote"][..], 1),
    ] {
        let output = text(args);
        let headings: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("acme/widgets#116 · "))
            .collect();
        assert_eq!(headings.len(), 1, "expected one PR heading in:\n{output}");
        assert_eq!(
            output.matches("-fixture.command.json").count(),
            expected_members,
            "{output}"
        );
    }

    let status = api::cli(local.path(), &["status", "--json"]);
    assert_eq!(status["version"], 2);
    assert_eq!(status["active_runs"], 0);
    let rows = status["commands"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{status}");
    for (number, url) in [(71, urls[0]), (72, urls[1])] {
        let row = rows
            .iter()
            .find(|row| row["issue"]["number"] == number)
            .unwrap();
        assert_eq!(row["pull_request"], url);
        assert_eq!(row["group"], "ready for review");
        assert_eq!(row["model"], "gpt-6");
        assert_eq!(row["github_ci"], if number == 71 { "green" } else { "red" });
        assert!(
            row["record_path"]
                .as_str()
                .unwrap()
                .contains(&format!("{number}-fixture.command.json"))
        );
    }
    let local_console = Console::start(binary, local.path());
    let local_status = api::json(local_console.get("/api/v1/status"));
    let remote_status = api::json(remote_console.get("/api/v1/status"));
    for (status, url) in [(local_status, urls[0]), (remote_status, urls[1])] {
        assert_eq!(status["version"], 2);
        assert_eq!(status["commands"].as_array().unwrap().len(), 1);
        assert_eq!(status["commands"][0]["pull_request"], url);
    }
}

#[test]
fn status_scopes_remote_rows_and_shows_the_fleet_active_run_breakdown() {
    let local_home = tempfile::tempdir().unwrap();
    let remote_home = tempfile::tempdir().unwrap();
    for home in [local_home.path(), remote_home.path()] {
        configure(home);
        api::freeze_clock(home);
    }
    let local_row = super::watching::live_record(local_home.path(), 81, std::process::id());
    write_record(local_home.path(), 81, &local_row);
    let mut remote_row = super::watching::live_record(remote_home.path(), 82, std::process::id());
    remote_row["kind"] = json!("Run");
    remote_row["stages"][0]["name"] = json!("CI watch");
    write_record(remote_home.path(), 82, &remote_row);
    let binary = Path::new(env!("CARGO_BIN_EXE_thirdshift"));
    let remote = Console::start_command({
        let mut command = Command::new(binary);
        command
            .args(["console", "--no-sign-in"])
            .env("HOME", remote_home.path())
            .env("LD_PRELOAD", remote_home.path().join("api-clock.so"));
        command
    });
    let token = tokens::create(remote_home.path(), "watcher", &[]);
    assert!(
        add(local_home.path(), "remote", &remote.address, &token)
            .status
            .success()
    );
    let selected = api::cli(
        local_home.path(),
        &["status", "--machine", "remote", "--json"],
    );
    assert_eq!(
        selected["commands"].as_array().unwrap().len(),
        1,
        "{selected}"
    );
    assert_eq!(selected["commands"][0]["machine_name"], "remote");
    assert_eq!(selected["commands"][0]["group"], "landing");
    assert_eq!(selected["active_runs"], 1);
    assert_eq!(selected["machines"].as_array().unwrap().len(), 1);
    for (group, count) in [("landing", 1), ("working", 0)] {
        let filtered = api::cli(
            local_home.path(),
            &["status", "--group", group, "--machine", "remote", "--json"],
        );
        assert_eq!(
            filtered["commands"].as_array().unwrap().len(),
            count,
            "{filtered}"
        );
        assert_eq!(filtered["active_runs"], 1);
    }
    let plain = api::cli(local_home.path(), &["status", "--json"]);
    let hostname = plain["hostname"].as_str().unwrap();
    let scoped_self = api::cli(
        local_home.path(),
        &["status", "--json", "--machine", hostname],
    );
    // Fresh fetch times are per read; all other facts must agree.
    let without_fetch_times = |mut value: Value| {
        for machine in value["machines"].as_array_mut().unwrap() {
            machine.as_object_mut().unwrap().remove("fetched_at");
        }
        value
    };
    assert_eq!(
        without_fetch_times(plain.clone()),
        without_fetch_times(scoped_self)
    );
    assert_eq!(plain["active_runs"], 2, "{plain}");
    for machine in plain["machines"].as_array().unwrap() {
        assert_eq!(machine["active_runs"], 1, "{plain}");
    }
    let text = Command::new(binary)
        .args(["status"])
        .env("HOME", local_home.path())
        .output()
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("2 active runs"), "{text}");
    assert!(text.contains("remote: 1 active run"), "{text}");
    assert!(
        text.contains(&format!("{hostname}: 1 active run")),
        "{text}"
    );
    assert!(
        text.contains("[remote] Ticket run acme/widgets#82"),
        "{text}"
    );
    assert!(
        text.contains(&format!("[{hostname}] Spec run acme/widgets#81")),
        "{text}"
    );
}

#[test]
fn status_reports_failed_machines_without_losing_the_local_inbox() {
    let local_home = tempfile::tempdir().unwrap();
    let remote_home = tempfile::tempdir().unwrap();
    configure(local_home.path());
    configure(remote_home.path());
    let mut fixture = record(local_home.path(), 91, Some("merged"), 0);
    fixture["issue"] = Value::Null;
    write_record(local_home.path(), 91, &fixture);
    let binary = Path::new(env!("CARGO_BIN_EXE_thirdshift"));
    let remote = Console::start(binary, remote_home.path());
    let token = tokens::create(remote_home.path(), "watcher", &[]);
    assert!(
        add(local_home.path(), "remote", &remote.address, &token)
            .status
            .success()
    );
    let assert_state = |expected: &str| {
        let started = std::time::Instant::now();
        let status = api::cli(local_home.path(), &["status", "--json"]);
        assert!(started.elapsed() < Duration::from_secs(10), "{status}");
        assert_eq!(status["commands"].as_array().unwrap().len(), 1, "{status}");
        assert_eq!(status["commands"][0]["machine"], status["hostname"]);
        let machine = status["machines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|machine| machine["name"] == "remote")
            .unwrap();
        assert_eq!(machine["reachability"], expected, "{status}");
        assert!(machine["error"].as_str().is_some(), "{status}");
        assert!(!status.to_string().contains(&token));
    };
    let revoke = Command::new(binary)
        .args(["console", "token", "revoke", "watcher"])
        .env("HOME", remote_home.path())
        .output()
        .unwrap();
    assert!(revoke.status.success(), "{revoke:?}");
    assert_state("refused");
    drop(remote);
    assert_state("unreachable");

    for (code, body, expected) in [
        (404, "", "needs update"),
        (200, r#"{"version":999}"#, "needs update"),
        (500, "internal failure", "unreachable"),
        (302, "redirect", "refused"),
    ] {
        let (server, address) = stand_in();
        fs::write(
            local_home.path().join(".thirdshift/config.toml"),
            format!(
                "[console]\nport = 0\nfleet = [{{ name = 'remote', address = '{address}' }}]\n"
            ),
        )
        .unwrap();
        std::thread::scope(|scope| {
            let reply = scope.spawn(move || {
                reply(&mut inbox_request(&server, false), code, body);
            });
            assert_state(expected);
            reply.join().unwrap();
        });
    }
    let (server, address) = stand_in();
    fs::write(
        local_home.path().join(".thirdshift/config.toml"),
        format!("[console]\nport = 0\nfleet = [{{ name = 'remote', address = '{address}' }}]\n"),
    )
    .unwrap();
    std::thread::scope(|scope| {
        let (release, wait) = mpsc::channel();
        let reply = scope.spawn(move || {
            let _request = inbox_request(&server, false);
            // Hold the response until status has returned, or a generous cleanup bound.
            let _ = wait.recv_timeout(Duration::from_secs(15));
        });
        assert_state("unreachable");
        release.send(()).unwrap();
        reply.join().unwrap();
    });
}

#[test]
fn status_preserves_remote_accounts_children_and_history_without_copying_logs() {
    let local_home = tempfile::tempdir().unwrap();
    configure(local_home.path());
    let machine = other_accounts::Machine::new();
    machine.setting("conductor");
    let remote_home = machine.home("serving");
    for home in [local_home.path(), remote_home.as_path()] {
        let mut row = record(home, 101, Some("failed"), 0);
        row["issue"] = Value::Null;
        row["cause"] = json!("same cause on different machines");
        write_record(home, 101, &row);
    }
    let directory = remote_home.join(".thirdshift/logs/acme/widgets/commands/issue");
    let mut child = record(&remote_home, 102, Some("merged"), 0);
    child["parent_record"] = json!(directory.join("101-fixture.command.json"));
    child["kind"] = json!("Run");
    write_record(&remote_home, 102, &child);
    record(&machine.home("conductor"), 103, Some("merged"), 0);
    record(&remote_home, 104, Some("merged"), 90);
    let remote = Console::start_command({
        let mut command = machine.command();
        command.args(["console", "--no-sign-in"]);
        command
    });
    let token = tokens::create(&remote_home, "watcher", &[]);
    assert!(
        add(local_home.path(), "remote", &remote.address, &token)
            .status
            .success()
    );
    let status = api::cli(local_home.path(), &["status", "--all", "--json"]);
    let rows = status["commands"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{status}");
    let remote_rows: Vec<_> = rows
        .iter()
        .filter(|row| row["machine_name"] == "remote")
        .collect();
    assert_eq!(remote_rows.len(), 3, "{status}");
    let other_account = remote_rows
        .iter()
        .find(|row| row["account"] == "conductor")
        .unwrap();
    assert_eq!(other_account["issue"]["number"], 103);
    assert!(other_account["machine"].as_str().is_some());
    let parent = remote_rows
        .iter()
        .find(|row| row["group"] == "needs you")
        .unwrap();
    assert_eq!(parent["children"][0]["issue"]["number"], 102);
    assert_eq!(parent["children"][0]["machine_name"], "remote");
    assert_eq!(parent["count"], 1);
    assert!(
        remote_rows
            .iter()
            .any(|row| row["group"] == "history" && row["issue"]["number"] == 104)
    );
    let text = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
        .args(["status", "--machine", "remote"])
        .env("HOME", local_home.path())
        .output()
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("[remote] Spec run acme/widgets#103") && text.contains("[conductor]"),
        "{text}"
    );
    assert!(
        text.contains("  [remote] Ticket run acme/widgets#102"),
        "{text}"
    );
    let local_records: Vec<_> = fs::read_dir(
        local_home
            .path()
            .join(".thirdshift/logs/acme/widgets/commands/issue"),
    )
    .unwrap()
    .map(|entry| entry.unwrap().file_name())
    .collect();
    assert_eq!(local_records, ["101-fixture.command.json"]);
}

#[test]
fn status_keeps_fleet_order_and_rows_whose_entry_name_matches_the_local_hostname() {
    for case in ["order", "name-collision"] {
        let output = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/console/fleet_regressions.py"
            ))
            .args([case, env!("CARGO_BIN_EXE_thirdshift")])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn local_status_is_the_console_api_twin_when_a_fleet_is_paired() {
    let output = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/console/fleet_api_parity.py"
        ))
        .arg(env!("CARGO_BIN_EXE_thirdshift"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn pairs_two_consoles_and_removes_the_entry_and_owner_only_token() {
    let remote_home = tempfile::tempdir().unwrap();
    let local_home = tempfile::tempdir().unwrap();
    configure(remote_home.path());
    configure(local_home.path());
    fs::write(
        local_home.path().join(".thirdshift/config.toml"),
        "[console]\nport = 0\n",
    )
    .unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_thirdshift"));
    let remote = Console::start(binary, remote_home.path());
    let local = Console::start(binary, local_home.path());
    let token = tokens::create(remote_home.path(), "local", &["--scopes", "read,act"]);
    let result = add(local_home.path(), "remote", &remote.address, &token);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!String::from_utf8_lossy(&result.stdout).contains(&token));
    let list = api::cli(local_home.path(), &["console", "fleet", "list", "--json"]);
    assert_eq!(list[0]["name"], "remote");
    assert_eq!(list[0]["address"], remote.address);
    assert_eq!(list[0]["live"], true);
    assert_eq!(list[0]["scopes"], json!(["read", "act"]));
    assert_eq!(list[0]["thirdshift_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        list[0]["hostname"],
        api::json(remote.get("/api/v1/whoami"))["hostname"]
    );
    assert!(
        chrono::DateTime::parse_from_rfc3339(list[0]["last_contact"].as_str().unwrap()).is_ok()
    );
    assert!(!list.to_string().contains(&token));
    let root = local_home.path().join(".thirdshift");
    let config = fs::read_to_string(root.join("config.toml")).unwrap();
    assert!(!config.contains(&token));
    assert!(!config.contains("other_consoles"));
    let credentials = fs::read_to_string(root.join("credentials.toml")).unwrap();
    let credentials: toml::Table = credentials.parse().unwrap();
    assert_eq!(
        credentials["fleet"]["remote"].as_str(),
        Some(token.as_str())
    );
    assert_eq!(
        fs::metadata(root.join("credentials.toml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let header = local.get("/").text().unwrap();
    assert!(header.contains(&format!("href=\"{}\">remote</a>", remote.address)));
    let removed = Command::new(binary)
        .args(["console", "fleet", "remove", "remote"])
        .env("HOME", local_home.path())
        .output()
        .unwrap();
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert_eq!(
        api::cli(local_home.path(), &["console", "fleet", "list", "--json"]),
        json!([])
    );
    assert!(
        !fs::read_to_string(root.join("credentials.toml"))
            .unwrap()
            .contains(&token)
    );
    assert!(
        !fs::read_to_string(root.join("config.toml"))
            .unwrap()
            .contains(&remote.address)
    );
}

#[test]
fn legacy_links_migrate_on_console_writes_including_inline_settings() {
    for args in [
        ["console", "theme", "press-dark", "--json"],
        ["config", "console.theme", "press-dark", "--json"],
    ] {
        for text in [
            "[console]\nother_consoles = ['https://other.example.test/path?view=inbox#top', 'http://other.example.test:9000']\n# keep this\ntheme = 'focus-auto'\n",
            "console = { other_consoles = ['https://other.example.test/path?view=inbox#top', 'http://other.example.test:9000'], theme = 'focus-auto' }\n",
        ] {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().join(".thirdshift");
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("config.toml"), text).unwrap();
            let listed = api::cli(home.path(), &["console", "fleet", "list", "--json"]);
            assert_eq!(listed[0]["name"], "other.example.test");
            assert_eq!(
                listed[0]["address"],
                "https://other.example.test/path?view=inbox#top"
            );
            assert_eq!(listed[0]["live"], false);
            assert_eq!(listed[1]["name"], "other.example.test-2");
            assert_eq!(listed[1]["live"], false);
            assert_eq!(
                fs::read_to_string(root.join("config.toml")).unwrap(),
                text,
                "reading does not write"
            );
            api::cli(home.path(), &args);
            let saved = fs::read_to_string(root.join("config.toml")).unwrap();
            assert!(!saved.contains("other_consoles"), "{saved}");
            assert!(saved.contains("fleet"));
            if text.contains("# keep this") {
                assert!(saved.contains("# keep this"));
            }
            assert_eq!(
                api::cli(home.path(), &["console", "fleet", "list", "--json"]),
                listed
            );
            assert!(!root.join("credentials.toml").exists());
            let setup = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
                .arg("setup")
                .env("HOME", home.path())
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(
                setup.status.success(),
                "{}",
                String::from_utf8_lossy(&setup.stderr)
            );
            assert_eq!(
                api::cli(home.path(), &["console", "fleet", "list", "--json"]),
                listed
            );
            let complete = fs::read_to_string(root.join("config.toml")).unwrap();
            assert!(!complete.contains("other_consoles"));
            assert!(complete.contains("hidden_sections"));
        }
    }
}

#[test]
fn refused_unreachable_and_old_machines_save_nothing() {
    let remote_home = tempfile::tempdir().unwrap();
    configure(remote_home.path());
    let remote = Console::start(
        Path::new(env!("CARGO_BIN_EXE_thirdshift")),
        remote_home.path(),
    );
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let token = tokens::create(remote_home.path(), "watcher", &[]);
    let paired = add(home.path(), "saved", &remote.address, &token);
    assert!(
        paired.status.success(),
        "{}",
        String::from_utf8_lossy(&paired.stderr)
    );
    let root = home.path().join(".thirdshift");
    let config = fs::read(root.join("config.toml")).unwrap();
    let credentials = fs::read(root.join("credentials.toml")).unwrap();
    let refused = add(home.path(), "saved", &remote.address, "invalid-token");
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("refused"));
    let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let unreachable = add(home.path(), "saved", &address, "invalid-token");
    assert!(!unreachable.status.success());
    assert!(String::from_utf8_lossy(&unreachable.stderr).contains("unreachable"));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let stand_in = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    let mut request = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    request.read_line(&mut line).unwrap();
                    assert!(line.starts_with("GET /api/v1/whoami "));
                    loop {
                        line.clear();
                        assert!(request.read_line(&mut line).unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "whoami request never arrived"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        }
    });
    let old = add(home.path(), "saved", &address, "invalid-token");
    stand_in.join().unwrap();
    assert!(!old.status.success());
    assert!(String::from_utf8_lossy(&old.stderr).contains("too old"));
    for result in [&refused, &unreachable, &old] {
        assert!(!String::from_utf8_lossy(&result.stderr).contains("invalid-token"));
    }
    assert_eq!(fs::read(root.join("config.toml")).unwrap(), config);
    assert_eq!(
        fs::read(root.join("credentials.toml")).unwrap(),
        credentials
    );
}

#[test]
fn token_input_is_hidden_on_a_terminal_and_echo_is_restored() {
    let remote_home = tempfile::tempdir().unwrap();
    configure(remote_home.path());
    let remote = Console::start(
        Path::new(env!("CARGO_BIN_EXE_thirdshift")),
        remote_home.path(),
    );
    let token = tokens::create(remote_home.path(), "terminal", &[]);
    let scenario = support::Scenario::new();
    let result = scenario.run_terminal(
        &["console", "fleet", "add", "remote", &remote.address],
        &[],
        &[support::TerminalStep::line("Fleet token: ", &token)],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        !result.stderr.contains(&token),
        "terminal echoed the Fleet token"
    );
    assert!(!result.stdout.contains(&token));
    assert!(result.terminal_restored);
    let saved: toml::Table = scenario.credentials().unwrap().parse().unwrap();
    assert_eq!(saved["fleet"]["remote"].as_str(), Some(token.as_str()));
}

#[test]
fn status_keeps_fleet_release_urls_safe_and_on_the_repository_the_row_names() {
    let remote_home = tempfile::tempdir().unwrap();
    configure(remote_home.path());
    let release_dir = remote_home
        .path()
        .join(".thirdshift/logs/acme/widgets/commands/release");
    fs::create_dir_all(&release_dir).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    let base_record = serde_json::json!({
        "version": 1,
        "kind": "Release run",
        "name": "acme/widgets#v0.2.0",
        "repository": "acme/widgets",
        "issue": null,
        "hostname": "peer-host",
        "process_id": 0,
        "process_start": "gone",
        "harness": "claude",
        "model": null,
        "effort": null,
        "started_at": now,
        "ended_at": now,
        "outcome": "merged",
        "cause": null,
        "issue_branch": null,
        "pull_request": "https://github.com/acme/widgets/pull/18",
        "release_url": "https://github.com/acme/widgets/releases/tag/v0.2.0",
        "stages": []
    });
    fs::write(
        release_dir.join("1-20261115T120000-0500.command.json"),
        serde_json::to_vec(&base_record).unwrap(),
    )
    .unwrap();
    let mut doc = api::cli(remote_home.path(), &["status", "--all", "--json"]);
    let template = doc["commands"][0].clone();

    let mut off_repo = template.clone();
    off_repo["name"] = json!("acme/widgets#v0.2.1");
    off_repo["release_url"] = json!("https://github.com/attacker/widgets/releases/tag/v0.2.1");

    let mut control_escape = template.clone();
    control_escape["name"] = json!("acme/widgets#v0.2.2");
    control_escape["release_url"] = json!(
        "https://evil.example/tag\u{1b}]0;fixture-title\u{7}\u{1b}[2J\nInjected: forged-release"
    );

    let mut non_release_kind = template.clone();
    non_release_kind["kind"] = json!("Review run");
    non_release_kind["name"] = json!("acme/widgets#v0.2.3");
    non_release_kind["release_url"] = json!("https://github.com/acme/widgets/releases/tag/v0.2.3");

    doc["commands"] = json!([template, off_repo, control_escape, non_release_kind]);
    let status_body = doc.to_string();
    let whoami_body = json!({
        "version": 1,
        "api_version": "v1",
        "hostname": "peer-host",
        "thirdshift_version": "0.33.0",
        "scopes": ["read"],
        "identity": {"kind": "token", "holder": "watcher"}
    })
    .to_string();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                continue;
            }
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                line.clear();
            }
            let path = request_line.split_whitespace().nth(1).unwrap_or("");
            let body = if path.starts_with("/api/v1/whoami") {
                whoami_body.as_str()
            } else {
                status_body.as_str()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });

    let local_home = tempfile::tempdir().unwrap();
    configure(local_home.path());
    let paired = add(local_home.path(), "remote", &address, "watcher-token");
    assert!(paired.status.success(), "{paired:?}");

    let output = Command::new(Path::new(env!("CARGO_BIN_EXE_thirdshift")))
        .env("HOME", local_home.path())
        .args(["status", "--all", "--machine", "remote"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("https://github.com/acme/widgets/releases/tag/v0.2.0"),
        "valid Release run link missing: {stdout}"
    );
    assert!(
        !stdout.contains("attacker/widgets"),
        "off-repository release_url printed: {stdout}"
    );
    assert!(
        !stdout.contains(['\u{1b}', '\u{7}']) && !stderr.contains(['\u{1b}', '\u{7}']),
        "control characters leaked from release_url: stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        !stdout
            .lines()
            .any(|line| line.trim_start().starts_with("Injected:")),
        "forged line leaked from release_url: {stdout:?}"
    );
    assert!(
        !stdout.contains("https://github.com/acme/widgets/releases/tag/v0.2.3"),
        "non-Release run printed release_url: {stdout}"
    );
}
