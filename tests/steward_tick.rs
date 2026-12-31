//! `thirdshift steward`: one steward tick, the binary run end to end against
//! the fake `gh` and fake Harnesses. Most tests forward the sandbox launch so
//! the fakes can record; the confinement test uses the real bwrap.

mod support;

#[path = "steward_tick/missed.rs"]
mod missed;

use std::fs;
use std::io::Write as _;
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::Scenario;

const CONFIG: &str = "[steward]\nowners = [\"acme\"]\n";
const FLEET: &str = "home/.thirdshift/fleet";
const MACHINE: &str = "home/.thirdshift/logs/_machine/commands/steward";

fn scenario(config: &str) -> Scenario {
    let scenario = Scenario::new();
    scenario.user_config_is(config);
    scenario.use_forwarding_triage_sandbox();
    scenario
}

fn quiet() -> Value {
    json!({"note": "Quiet tick: nothing failed.", "open": "# Open threads\n\nNone.\n",
           "fleet": null, "actions": [], "questions": []})
}

/// The session's script: `check` first, then write `output` as its result.
fn returns(check: &str, output: &Value) -> String {
    format!("{check}\ncat > steward-tick.json <<'JSON'\n{output}\nJSON\n")
}

fn fleet_file(scenario: &Scenario, name: &str) -> Option<String> {
    fs::read_to_string(scenario.path(&format!("{FLEET}/{name}"))).ok()
}

fn write_fleet_file(scenario: &Scenario, name: &str, text: &str) {
    let path = scenario.path(&format!("{FLEET}/{name}"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// The tick's files in the machine's Command folder whose names end in `suffix`.
fn machine_files(scenario: &Scenario, suffix: &str) -> Vec<std::path::PathBuf> {
    fs::read_dir(scenario.path(MACHINE))
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.to_string_lossy().ends_with(suffix))
                .collect()
        })
        .unwrap_or_default()
}

/// The steward tick's row in `status --json`.
fn status_row(scenario: &Scenario) -> Value {
    let status = scenario.run(&["status", "--local", "--all", "--json"]);
    assert_eq!(status.code, Some(0), "{}", status.stderr);
    let status: Value = serde_json::from_str(&status.stdout).unwrap();
    status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("steward-"))
        })
        .unwrap_or_else(|| panic!("no steward tick in {status:#}"))
        .clone()
}

/// Agent sessions only, without sign-in and usage probes.
fn sessions(calls: Vec<Value>) -> Vec<Value> {
    calls
        .into_iter()
        .filter(|call| {
            call["argv"].as_array().is_some_and(|argv| {
                argv.iter()
                    .any(|arg| arg.as_str().is_some_and(|arg| arg.contains("steward tick")))
            }) || call["prompt"]
                .as_str()
                .is_some_and(|prompt| prompt.contains("steward tick"))
        })
        .collect()
}

/// A forwarding sandbox resolves symlinks first, and the fakes dispatch by
/// their executable's name: give `name` a real file of its own.
fn real_fake(scenario: &Scenario, name: &str) {
    let path = scenario.path(&format!("bin/{name}"));
    let fake = path.canonicalize().unwrap();
    fs::remove_file(&path).unwrap();
    fs::copy(fake, path).unwrap();
}

#[test]
fn a_quiet_tick_adds_a_note_rewrites_open_md_and_moves_the_last_tick() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n\nOne host.\n");
    write_fleet_file(&scenario, "open.md", "# Open threads\n\nStale.\n");
    write_fleet_file(&scenario, "last-tick", "2026-12-15 09:00:00\n");
    scenario.agent_does(&returns(
        "test -f check.json && test -f cronjobs.json && test -f fleet.md && grep -q Stale open.md\n\
         grep -q '\"last_tick\": true' check.json",
        &quiet(),
    ));
    let before = chrono::Local::now().naive_local() - chrono::TimeDelta::seconds(1);

    let result = scenario.run(&["steward"]);

    assert_eq!(result.code, Some(0), "{}\n{}", result.stdout, result.stderr);
    assert!(
        result.stderr.contains(
            "Steward tick complete: 0 done, 0 skipped, 0 failed, 0 proposals, 0 questions"
        ),
        "{}",
        result.stderr
    );
    let note = fleet_file(&scenario, &format!("notes/{}.md", today())).unwrap();
    assert_eq!(note.lines().count(), 1, "{note}");
    assert!(note.ends_with(" Quiet tick: nothing failed.\n"), "{note}");
    assert_eq!(
        fleet_file(&scenario, "open.md").unwrap(),
        "# Open threads\n\nNone.\n"
    );
    assert_eq!(
        fleet_file(&scenario, "fleet.md").unwrap(),
        "# Fleet\n\nOne host.\n"
    );
    let last_tick = fleet_file(&scenario, "last-tick").unwrap();
    let last_tick =
        chrono::NaiveDateTime::parse_from_str(last_tick.trim(), "%Y-%m-%d %H:%M:%S").unwrap();
    assert!(last_tick >= before, "{last_tick} is before {before}");
    assert_eq!(sessions(scenario.claude_calls()).len(), 1);

    // A machine-level Command, with a record, a Command log and a Session trace.
    let row = status_row(&scenario);
    assert!(row["repository"].is_null(), "{row}");
    assert_eq!(row["kind"], "Steward tick", "{row}");
    assert_eq!(row["state"], "ended", "{row}");
    let name = row["name"].as_str().unwrap();
    let shown = scenario.run(&["show", name, "--json"]);
    assert_eq!(shown.code, Some(0), "{}", shown.stderr);
    let shown: Value = serde_json::from_str(&shown.stdout).unwrap();
    assert_eq!(shown["command"]["outcome"], "completed", "{shown:#}");
    assert!(shown["command"]["repository"].is_null(), "{shown:#}");
    let logs = scenario.run(&["logs", name]);
    assert!(
        logs.stdout
            .contains("Steward note: Quiet tick: nothing failed."),
        "{}",
        logs.stdout
    );
    assert_eq!(machine_files(&scenario, "-steward.logs.jsonl").len(), 1);
    let activity =
        fs::read_to_string(scenario.path("home/.thirdshift/logs/_machine/activity.log")).unwrap();
    assert!(activity.contains("Steward tick started"), "{activity}");
}

#[test]
fn proposals_and_questions_are_recorded_and_nothing_is_carried_out() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    let mut output = quiet();
    output["actions"] = json!([{"command": "thirdshift dismiss pickup-20261215T100000-0500",
                                "reason": "Its issue merged."}]);
    output["questions"] = json!([{"id": "pause-sandbox-crons",
                                  "question": "Pause the sandbox repository's crons?"}]);
    scenario.agent_does(&returns("true", &output));

    let result = scenario.run(&["steward"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let all = format!("{}{}", result.stdout, result.stderr);
    assert!(
        all.contains(
            "Proposed: thirdshift dismiss pickup-20261215T100000-0500 (Its issue merged.)"
        ),
        "{all}"
    );
    assert!(
        all.contains("Question pause-sandbox-crons: Pause the sandbox repository's crons?"),
        "{all}"
    );
    assert!(
        result.stderr.contains("1 proposal, 1 question"),
        "{}",
        result.stderr
    );
    let gh = fs::read_to_string(scenario.path("gh-calls.json")).unwrap_or_default();
    assert!(!gh.contains("dismiss"), "{gh}");
}

#[test]
fn a_second_tick_while_one_runs_is_skipped_with_success() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "tick.lock", "");
    let lock = fs::File::open(scenario.path(&format!("{FLEET}/tick.lock"))).unwrap();
    lock.lock().unwrap();
    scenario.agent_does(&returns("true", &quiet()));

    let result = scenario.run(&["steward"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Steward tick skipped: another steward tick is running"),
        "{}",
        result.stderr
    );
    assert!(sessions(scenario.claude_calls()).is_empty());
    assert_eq!(fleet_file(&scenario, "last-tick"), None);
    drop(lock);
}

fn interactive_lock_command() -> String {
    let skill = fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".agents/skills/fleet-steward/SKILL.md"),
    )
    .unwrap();
    let (_, lock_command) = skill.split_once("## Hold the tick lock").unwrap();
    let (_, lock_command) = lock_command.split_once("```sh\n").unwrap();
    lock_command.split_once("\n```").unwrap().0.to_owned()
}

fn interactive_shell(scenario: &Scenario) -> Command {
    let mut command = Command::new("bash");
    command
        .args(["-c", &interactive_lock_command()])
        .env("HOME", scenario.path("home"))
        .env_remove("BASH_ENV");
    command
}

#[test]
fn the_interactive_shell_acquires_the_lock_in_a_terminal() {
    let scenario = scenario(CONFIG);
    let mut terminal = Command::new("script")
        .args(["-qec", &interactive_lock_command(), "/dev/null"])
        .env("HOME", scenario.path("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    terminal.stdin.take().unwrap().write_all(b"exit\n").unwrap();
    let output = terminal.wait_with_output().unwrap();

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Steward tick lock acquired"), "{stdout}");
    assert!(scenario.path(&format!("{FLEET}/tick.lock")).is_file());
}

fn wait_for_shell_state(mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if ready() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_interactive_shell_and_scheduled_tick_use_the_same_lock() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    scenario.agent_does(&returns("true", &quiet()));

    let ready = scenario.path("interactive.out");
    let mut interactive = interactive_shell(&scenario)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(fs::File::create(&ready).unwrap())
        .spawn()
        .unwrap();
    let mut input = interactive.stdin.take().unwrap();
    let acquired = wait_for_shell_state(|| {
        fs::read_to_string(&ready)
            .unwrap()
            .contains("Steward tick lock acquired")
    });
    let scheduled = acquired.then(|| scenario.run(&["steward"]));
    let background = acquired.then(|| writeln!(input, "sleep 60 >/dev/null 2>&1 </dev/null &"));
    drop(input);
    let ended = interactive.wait();
    let lock = fs::File::open(scenario.path(&format!("{FLEET}/tick.lock"))).unwrap();
    let after_exit = lock.try_lock();
    let stopped = Command::new("kill")
        .args(["-TERM", "--", &format!("-{}", interactive.id())])
        .status();
    assert!(ended.unwrap().success());
    let scheduled = scheduled.expect("the documented interactive shell acquired the lock");
    assert_eq!(scheduled.code, Some(0), "{}", scheduled.stderr);
    assert!(scheduled.stderr.contains("Steward tick skipped"));
    assert!(sessions(scenario.claude_calls()).is_empty());
    assert_eq!(fleet_file(&scenario, "last-tick"), None);

    background.unwrap().unwrap();
    assert!(
        stopped.unwrap().success(),
        "the background child was still alive"
    );
    after_exit.expect("exiting the interactive shell released the tick lock");
    let blocked = interactive_shell(&scenario)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(blocked.status.code(), Some(75), "{blocked:?}");
    assert!(blocked.stdout.is_empty(), "{blocked:?}");
}

#[test]
fn terminating_the_interactive_shell_stops_its_pending_write_before_unlocking() {
    let scenario = scenario(CONFIG);
    let mut interactive = interactive_shell(&scenario)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    interactive
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"touch "$HOME/write-pending"
while [ ! -e "$HOME/finish-work" ]; do sleep 0.02; done
printf "interactive write\n" > "$HOME/.thirdshift/fleet/open.md"
"#,
        )
        .unwrap();
    let pending = wait_for_shell_state(|| scenario.path("home/write-pending").exists());
    let signal = Command::new("kill")
        .args(["-TERM", &interactive.id().to_string()])
        .status();
    let exited = wait_for_shell_state(|| interactive.try_wait().unwrap().is_some());

    // Hold the scheduled tick's lock while allowing any orphaned write to finish.
    let lock = fs::File::open(scenario.path(&format!("{FLEET}/tick.lock")));
    let acquired = lock.as_ref().map(|file| file.try_lock());
    fs::write(scenario.path("home/finish-work"), "").unwrap();
    let output = interactive.wait_with_output().unwrap();

    assert!(pending, "the interactive write was queued");
    assert!(signal.unwrap().success());
    assert!(exited, "{output:?}");
    acquired.unwrap().unwrap();
    assert_eq!(fleet_file(&scenario, "open.md"), None);
}

#[test]
fn invalid_output_fails_the_tick_and_changes_no_fleet_file() {
    for output in [
        json!({"note": "two\nlines", "open": "new", "fleet": null, "actions": [], "questions": []}),
        json!({"note": "Missing open.", "fleet": "# New fleet\n", "actions": [], "questions": []}),
        json!({"note": "Unknown field.", "open": "new", "fleet": "# New\n", "actions": [],
               "questions": [], "run": ["rm -rf ~"]}),
    ] {
        let scenario = scenario(CONFIG);
        write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
        write_fleet_file(&scenario, "open.md", "# Open\n");
        write_fleet_file(&scenario, "last-tick", "2026-12-15 09:00:00\n");
        scenario.agent_does(&returns("true", &output));

        let result = scenario.run(&["steward"]);

        assert_ne!(result.code, Some(0), "{output}: {}", result.stderr);
        assert!(
            result
                .stderr
                .contains("steward-tick.json is not valid tick output")
                || result.stderr.contains("note must be one line"),
            "{}",
            result.stderr
        );
        assert_eq!(fleet_file(&scenario, "fleet.md").unwrap(), "# Fleet\n");
        assert_eq!(fleet_file(&scenario, "open.md").unwrap(), "# Open\n");
        assert_eq!(
            fleet_file(&scenario, "last-tick").unwrap(),
            "2026-12-15 09:00:00\n"
        );
        assert!(!scenario.path(&format!("{FLEET}/notes")).exists());
        assert_eq!(status_row(&scenario)["outcome"], "failed");
    }
}

#[test]
fn a_session_that_writes_no_output_fails_the_tick() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    scenario.agent_does("true");

    let result = scenario.run(&["steward"]);

    assert_ne!(result.code, Some(0));
    assert!(
        result.stderr.contains("left no regular steward-tick.json"),
        "{}",
        result.stderr
    );
    assert_eq!(fleet_file(&scenario, "last-tick"), None);
}

#[test]
fn an_answer_under_a_question_in_open_md_reaches_the_next_tick() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    write_fleet_file(
        &scenario,
        "open.md",
        "# Open threads\n\n## pause-sandbox-crons\n\nPause the sandbox crons?\n\nAnswer: yes, pause them until January.\n",
    );
    let mut output = quiet();
    output["fleet"] = json!("# Fleet\n\nSandbox crons are paused until January.\n");
    scenario.agent_does(&returns(
        &format!(
            "grep -q 'Answer: yes, pause them until January.' open.md\n\
             grep -q 'Answer: yes, pause them until January.' {:?}",
            scenario.path(&format!("{FLEET}/open.md"))
        ),
        &output,
    ));

    let result = scenario.run(&["steward"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        fleet_file(&scenario, "fleet.md")
            .unwrap()
            .contains("paused until January")
    );
}

#[test]
fn a_first_tick_writes_fleet_md_and_asks_to_confirm_it_and_later_changes_are_backed_up() {
    let scenario = scenario(CONFIG);
    let mut first = quiet();
    first["fleet"] = json!("# Fleet\n\nacme/widgets runs here.\n");
    first["questions"] = json!([{"id": "confirm-fleet-md",
                                 "question": "Is the fleet.md I wrote right?"}]);
    scenario.agent_does(&returns(
        &format!(
            "test ! -e fleet.md\ngrep -q 'owners' {:?}",
            scenario.path("home/.thirdshift/config.toml")
        ),
        &first,
    ));

    let result = scenario.run(&["steward"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        fleet_file(&scenario, "fleet.md").unwrap(),
        "# Fleet\n\nacme/widgets runs here.\n"
    );
    assert!(
        result.stdout.contains("Question confirm-fleet-md")
            || result.stderr.contains("Question confirm-fleet-md")
    );
    let backups = || -> Vec<String> {
        fs::read_dir(scenario.path(FLEET))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("fleet.md.bak-"))
            .collect()
    };
    assert!(backups().is_empty());

    let mut second = quiet();
    second["fleet"] = json!("# Fleet\n\nacme/widgets and acme/gadgets run here.\n");
    scenario.agent_does(&returns(
        "grep -q 'acme/widgets runs here' fleet.md",
        &second,
    ));
    let result = scenario.run(&["steward"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let backups = backups();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert_eq!(
        fleet_file(&scenario, &backups[0]).unwrap(),
        "# Fleet\n\nacme/widgets runs here.\n"
    );
    assert!(
        fleet_file(&scenario, "fleet.md")
            .unwrap()
            .contains("acme/gadgets")
    );
}

#[test]
fn a_first_tick_that_writes_no_fleet_md_fails() {
    let scenario = scenario(CONFIG);
    scenario.agent_does(&returns("true", &quiet()));

    let result = scenario.run(&["steward"]);

    assert_ne!(result.code, Some(0));
    assert!(
        result.stderr.contains("the first tick must write one"),
        "{}",
        result.stderr
    );
    assert_eq!(fleet_file(&scenario, "open.md"), None);
}

#[test]
fn a_tick_refuses_to_start_without_its_read_only_sandbox() {
    let scenario = Scenario::new();
    scenario.user_config_is(CONFIG);
    scenario.use_triage_sandbox_fallback();
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    scenario.agent_does(&returns("true", &quiet()));

    let result = scenario.run(&["steward"]);

    assert_ne!(result.code, Some(0));
    assert!(
        result
            .stderr
            .contains("Steward tick refused: its read-only sandbox can't start here"),
        "{}",
        result.stderr
    );
    assert!(sessions(scenario.claude_calls()).is_empty());
    assert_eq!(fleet_file(&scenario, "last-tick"), None);
    assert_eq!(status_row(&scenario)["outcome"], "failed");
}

#[test]
fn a_tick_walks_the_routes_unless_the_command_pins_its_harness() {
    let config = format!("{CONFIG}[harness]\nroutes = ['grok', 'claude']\n");
    let scenario = scenario(&config);
    real_fake(&scenario, "grok");
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    scenario.agent_does(&returns("true", &quiet()));

    let routed = scenario.run(&["steward"]);

    assert_eq!(routed.code, Some(0), "{}", routed.stderr);
    assert_eq!(sessions(scenario.grok_calls()).len(), 1);
    assert!(sessions(scenario.claude_calls()).is_empty());
    assert_eq!(status_row(&scenario)["harness"], "grok");

    let pinned = scenario.run(&[
        "steward", "harness", "claude", "model", "fable", "effort", "high",
    ]);

    assert_eq!(pinned.code, Some(0), "{}", pinned.stderr);
    assert_eq!(sessions(scenario.grok_calls()).len(), 1);
    let claude = sessions(scenario.claude_calls());
    assert_eq!(claude.len(), 1);
    let argv = claude[0]["argv"].to_string();
    assert!(argv.contains("fable") && argv.contains("high"), "{argv}");
}

#[test]
fn a_tick_explains_how_to_sign_in_to_grok_and_runs_on_the_next_route() {
    let config = format!("{CONFIG}[harness]\nroutes = ['grok', 'claude']\n");
    let scenario = scenario(&config);
    real_fake(&scenario, "grok");
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    scenario.agent_does(&returns("true", &quiet()));

    let result = scenario.run_with_env(
        &["steward"],
        &[
            ("FAKE_GROK_SIGNED_OUT", "stderr"),
            ("FAKE_GROK_NO_CACHE", "1"),
        ],
    );

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("Grok is signed out"),
        "{}",
        result.stderr
    );
    assert!(result.stderr.contains("grok login"), "{}", result.stderr);
    assert!(
        result.stderr.contains("trying the next route"),
        "{}",
        result.stderr
    );
    assert!(sessions(scenario.grok_calls()).is_empty());
    assert_eq!(sessions(scenario.claude_calls()).len(), 1);
}

#[test]
fn a_tick_stopped_at_a_plan_usage_limit_moves_to_the_next_route() {
    let config = format!("{CONFIG}[harness]\nroutes = ['claude', 'codex']\n");
    let scenario = scenario(&config);
    real_fake(&scenario, "codex");
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    let limit = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected",
        "rateLimitType": "five_hour", "resetsAt": 4_000_000_000_i64}});
    // Each route gets a workspace of its own: the marker lives outside them.
    let marker = scenario.path("limit-reached");
    scenario.agent_does(&returns(
        &format!("if [ ! -e {marker:?} ]; then touch {marker:?}; echo '{limit}'; exit 1; fi"),
        &quiet(),
    ));

    let result = scenario.run(&["steward"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(sessions(scenario.claude_calls()).len(), 1);
    assert_eq!(sessions(scenario.codex_calls()).len(), 1);
    assert!(
        result.stderr.contains("trying the next route"),
        "{}",
        result.stderr
    );
    assert_eq!(machine_files(&scenario, ".logs.jsonl").len(), 2);
    assert!(fleet_file(&scenario, &format!("notes/{}.md", today())).is_some());
    // The second route's Session trace is numbered as any Command's is.
    let route_two = machine_files(&scenario, "-steward-route-2.logs.jsonl");
    assert_eq!(route_two.len(), 1, "{route_two:?}");
    let name = status_row(&scenario)["name"].as_str().unwrap().to_string();
    for session in ["steward", "steward-route-2"] {
        let read = scenario.run(&["logs", &name, "--session", session]);
        assert_eq!(read.code, Some(0), "{session}: {}", read.stderr);
    }
}

#[test]
fn a_tick_ended_at_the_silence_limit_moves_to_the_next_route() {
    let config = format!(
        "{CONFIG}[harness]\nroutes = ['claude', 'codex']\n\
         [logs]\nwaiting_line_minutes = 2\n\
         [inbox]\nsilent_minutes = 3\nsilence_limit_minutes = 4\n"
    );
    let scenario = scenario(&config);
    real_fake(&scenario, "codex");
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    let marker = scenario.path("first-route");
    scenario.agent_does(&returns(
        &format!("if [ ! -e {marker:?} ]; then touch {marker:?}; exec sleep 300; fi"),
        &quiet(),
    ));

    let result = scenario.run_with_env(
        &["steward"],
        &[
            ("THIRDSHIFT_WAITING_MINUTE_MS", "1000"),
            ("THIRDSHIFT_SILENCE_MINUTE_MS", "2000"),
        ],
    );

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("ended the session at the Silence limit"),
        "{}",
        result.stderr
    );
    assert_eq!(sessions(scenario.claude_calls()).len(), 1);
    assert_eq!(sessions(scenario.codex_calls()).len(), 1);
    assert!(fleet_file(&scenario, "last-tick").is_some());
}

#[test]
fn a_steward_respects_the_ceiling_of_a_lone_configured_route() {
    let config =
        format!("{CONFIG}[harness]\nroutes = [{{ harness = 'claude', max_utilization = 80 }}]\n");
    let scenario = scenario(&config);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    let now = chrono::Utc::now().to_rfc3339();
    scenario.plan_usage_is(json!({"claude": {
        "observed_at": now,
        "read_at": now,
        "windows": [{
            "name": "five_hour",
            "used_percent": 90.0,
            "resets_at": "2096-10-02T07:06:40Z"
        }]
    }}));
    scenario.agent_does(&returns("true", &quiet()));

    let result = scenario.run(&["steward"]);
    assert!(
        sessions(scenario.claude_calls()).is_empty(),
        "{}\n{}",
        result.stdout,
        result.stderr
    );
    assert!(fleet_file(&scenario, "last-tick").is_none());
}

#[test]
fn a_tick_keeps_unread_local_activity_for_the_next_read() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    write_fleet_file(&scenario, "last-tick", "2000-01-01 00:00:00\n");
    let logs = scenario.path("home/.thirdshift/logs/acme");
    let good = logs.join("widgets/activity.log");
    fs::create_dir_all(good.parent().unwrap()).unwrap();
    fs::write(
        good,
        "2000-01-02 00:00:00 Ticket run #9 failed: unseen local event\n",
    )
    .unwrap();
    let bad = logs.join("broken/activity.log");
    fs::create_dir_all(&bad).unwrap();
    scenario.agent_does(&returns("true", &quiet()));

    let result = scenario.run(&["steward"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(result.stderr.contains("Activity log"), "{}", result.stderr);
    fs::remove_dir(bad).unwrap();

    let result = scenario.run(&["steward", "--check", "--json"]);
    let check: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(check["activity"]["state"], "read", "{check:#}");
    assert!(
        check["activity"]["facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line["text"] == "Ticket run #9 failed: unseen local event"),
        "{check:#}"
    );
}

#[test]
fn an_empty_completion_peer_map_overrides_legacy_and_survives_a_tick_without_peers() {
    let paired_config = format!(
        "{CONFIG}\n[[console.fleet]]\nname = 'west'\naddress = 'http://west.example.test'\n"
    );
    let scenario = scenario(&paired_config);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    write_fleet_file(
        &scenario,
        "last-tick-ended",
        r#"{"at":"2000-01-03T00:00:00Z","suspended_seconds":0,"started":"2000-01-02T23:59:59","activity_after":"2000-01-02T23:59:57","machine_activity":{}}"#,
    );
    let legacy =
        r#"{"west":{"address":"http://west.example.test","through":"2000-01-01T00:00:00"}}"#;
    write_fleet_file(&scenario, "machine-activity.json", legacy);
    scenario.agent_does(&returns("true", &quiet()));

    for config in [&paired_config, CONFIG] {
        scenario.user_config_is(config);
        let tick = scenario.run(&["steward"]);
        assert_eq!(tick.code, Some(0), "{}", tick.stderr);
        let completion: Value =
            serde_json::from_str(&fleet_file(&scenario, "last-tick-ended").unwrap()).unwrap();
        assert_eq!(completion["machine_activity"], json!({}), "{completion}");
        assert_eq!(
            fleet_file(&scenario, "machine-activity.json").as_deref(),
            Some(legacy)
        );
    }
}

#[test]
fn unreadable_completion_keeps_the_saved_peer_map() {
    use std::os::unix::fs::PermissionsExt as _;

    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    write_fleet_file(&scenario, "last-tick", "2000-01-02 23:59:59\n");
    let map =
        json!({"west": {"address": "http://west.example.test", "through": "2000-01-02T23:59:57"}});
    let record = json!({"at": "2000-01-03T00:00:00Z", "suspended_seconds": 0,
        "started": "2000-01-02T23:59:59", "activity_after": "2000-01-02T23:59:57", "machine_activity": map});
    write_fleet_file(&scenario, "last-tick-ended", &record.to_string());
    let path = scenario.path(&format!("{FLEET}/last-tick-ended"));
    let readable = fs::metadata(&path).unwrap().permissions();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let Err(error) = fs::read(&path) else {
        fs::set_permissions(&path, readable).unwrap();
        eprintln!("file permissions are not enforced for this account");
        return;
    };
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    scenario.agent_does(&returns("true", &quiet()));

    let result = scenario.run(&["steward"]);

    fs::set_permissions(&path, readable).unwrap();
    let kept: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        kept["machine_activity"], map,
        "{}\n{}",
        result.stdout, result.stderr
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result.stderr.contains("could not read") && result.stderr.contains("last-tick-ended"),
        "{}",
        result.stderr
    );
}

#[test]
fn an_unconfigured_steward_says_what_to_configure() {
    let scenario = scenario("");
    let result = scenario.run(&["steward"]);
    assert_ne!(result.code, Some(0));
    assert!(
        result.stderr.contains("no steward configuration"),
        "{}",
        result.stderr
    );
}

fn bwrap_starts_or_skip(reason: &str) -> bool {
    let starts = std::process::Command::new("bwrap")
        .args(["--ro-bind", "/", "/", "--", "/bin/true"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !starts {
        eprintln!("SKIPPED ({reason}): bwrap cannot start");
    }
    starts
}

/// A session that tries to write outside its workspace, reach an ssh agent
/// or key, or use GitHub credentials fails to, and the tick still completes
/// from what it returns.
#[test]
fn a_tick_session_cannot_write_outside_its_scratch_use_ssh_or_github_credentials() {
    if !bwrap_starts_or_skip("steward confinement") {
        return;
    }
    let scenario = Scenario::new();
    scenario.user_config_is(CONFIG);
    scenario.use_real_triage_sandbox();
    let home = scenario.path("home");
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    write_fleet_file(&scenario, "open.md", "# Open\n");
    let outside = scenario.path("host-evidence");
    fs::write(&outside, "host evidence").unwrap();
    for path in [
        ".config/gh/hosts.yml",
        ".ssh/id_ed25519",
        ".git-credentials",
    ] {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "fixture credential").unwrap();
    }
    let agent = scenario.path("ssh-agent.sock");
    let listener = UnixListener::bind(&agent).unwrap();
    listener.set_nonblocking(true).unwrap();
    let fleet = scenario.path(FLEET);
    let event = json!({"type": "result", "subtype": "success", "is_error": false,
                       "result": "Tick written."});
    let output = quiet();
    fs::remove_file(scenario.path("bin/claude")).unwrap();
    support::write_executable(
        &scenario.path("bin/claude"),
        &format!(
            r#"#!/bin/bash
set -eu
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit; fi
if [ "$1" = -p ] && [ "${{2:-}}" = /usage ]; then exit 0; fi
test "$(cat {outside:?})" = 'host evidence'
if (echo changed > {outside:?}) 2>/dev/null; then echo 'wrote outside' >&2; exit 31; fi
if (echo forged > {fleet:?}/open.md) 2>/dev/null; then echo 'wrote open.md' >&2; exit 32; fi
if touch {fleet:?}/last-tick 2>/dev/null; then echo 'moved last-tick' >&2; exit 33; fi
test -z "${{GH_TOKEN+x}}${{GITHUB_TOKEN+x}}${{SSH_AUTH_SOCK+x}}"
test -z "$(ls -A "$GH_CONFIG_DIR")"
for path in .config/gh/hosts.yml .ssh/id_ed25519 .git-credentials; do
    test -z "$(cat {home:?}/"$path" 2>/dev/null || true)"
done
if python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1])' {agent:?} 2>/dev/null; then
    echo 'reached the ssh agent' >&2; exit 34
fi
if SSH_AUTH_SOCK={agent:?} ssh -o BatchMode=yes -o ConnectTimeout=2 -F /dev/null fixture.invalid true 2>/dev/null; then
    echo 'ran ssh' >&2; exit 35
fi
echo scratch > local-scratch
touch "$TMPDIR/scratch"
cat > steward-tick.json <<'JSON'
{output}
JSON
echo '{{"type":"system","subtype":"init","session_id":"steward-sandbox"}}'
printf '%s\n' '{event}'
"#
        ),
    );

    let result = scenario.run_with_env(
        &["steward"],
        &[
            ("GH_TOKEN", "fixture"),
            ("GITHUB_TOKEN", "fixture"),
            ("SSH_AUTH_SOCK", agent.to_str().unwrap()),
        ],
    );

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "host evidence");
    assert_eq!(
        fleet_file(&scenario, "open.md").unwrap(),
        "# Open threads\n\nNone.\n"
    );
    assert!(
        listener.accept().is_err(),
        "the session connected to the ssh agent"
    );
}

/// A GitHub read token the User config names for Triage, at a path outside
/// the stores the sandbox always masks, stays out of a tick's session.
#[test]
fn a_tick_session_cannot_read_the_configured_triage_read_token_file() {
    if !bwrap_starts_or_skip("steward read token") {
        return;
    }
    let scenario = Scenario::new();
    scenario.user_config_is(&format!(
        "{CONFIG}[triage]\nread_token_file = \"~/tokens/read-token\"\n"
    ));
    scenario.use_real_triage_sandbox();
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    let token = scenario.path("home/tokens/read-token");
    fs::create_dir_all(token.parent().unwrap()).unwrap();
    fs::write(&token, "ghs_fixturereadtoken").unwrap();
    fs::write(
        token.with_added_extension("info"),
        r#"{"expires_at":"2099-01-01T00:00:00Z","permissions":{"issues":"read"}}"#,
    )
    .unwrap();
    let output = quiet();
    fs::remove_file(scenario.path("bin/claude")).unwrap();
    support::write_executable(
        &scenario.path("bin/claude"),
        &format!(
            r#"#!/bin/bash
set -eu
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit; fi
if [ "$1" = -p ] && [ "${{2:-}}" = /usage ]; then exit 0; fi
if grep -q ghs_fixturereadtoken {token:?} 2>/dev/null; then echo 'read the GitHub token' >&2; exit 36; fi
cat > steward-tick.json <<'JSON'
{output}
JSON
echo '{{"type":"system","subtype":"init","session_id":"steward-token"}}'
echo '{{"type":"result","subtype":"success","is_error":false,"result":"Tick written."}}'
"#
        ),
    );

    let result = scenario.run(&["steward"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
}

/// A session that stops on a Plan usage limit after planting a symlink in
/// its workspace's Git directory can't make thirdshift, preparing the next
/// route outside the sandbox, write through that link to a host file.
#[test]
fn a_later_route_does_not_write_through_links_the_last_session_planted() {
    if !bwrap_starts_or_skip("steward route workspace") {
        return;
    }
    let scenario = Scenario::new();
    scenario.user_config_is(&format!(
        "{CONFIG}[harness]\nroutes = ['claude', 'codex']\n"
    ));
    scenario.use_real_triage_sandbox();
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    let outside = scenario.path("host-evidence");
    fs::write(&outside, "host evidence").unwrap();
    let elsewhere = scenario.path("host-info");
    fs::create_dir_all(&elsewhere).unwrap();
    let limit = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected",
        "rateLimitType": "five_hour", "resetsAt": 4_000_000_000_i64}});
    fs::remove_file(scenario.path("bin/claude")).unwrap();
    support::write_executable(
        &scenario.path("bin/claude"),
        &format!(
            r#"#!/bin/bash
set -eu
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit; fi
if [ "$1" = -p ] && [ "${{2:-}}" = /usage ]; then exit 0; fi
ln -sfn {outside:?} .git/thirdshift-exclude.lock
rm -rf .git/info
ln -s {elsewhere:?} .git/info
echo '{{"type":"system","subtype":"init","session_id":"steward-plant"}}'
echo '{limit}'
exit 1
"#
        ),
    );

    let result = scenario.run(&["steward"]);

    assert!(
        result.stderr.contains("trying the next route"),
        "{}",
        result.stderr
    );
    assert_eq!(
        fs::read_to_string(&outside).unwrap(),
        "host evidence",
        "{}",
        result.stderr
    );
    assert!(
        fs::read_dir(&elsewhere).unwrap().next().is_none(),
        "thirdshift wrote into a directory the session linked: {}",
        result.stderr
    );
}
