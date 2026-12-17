mod support;

use std::fs::{self, File, FileTimes};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use support::{HeldRun, Scenario};

const LOGS: &str = "home/.thirdshift/logs/acme/widgets/commands/issue";
const SHORT_WAITING_LINES: &[(&str, &str)] = &[("THIRDSHIFT_WAITING_MINUTE_MS", "700")];
const WORKING_LINE: &str = "implement: still working: ";

struct LiveRun {
    // The Scenario stops the held Command before its output pipes are dropped.
    scenario: Scenario,
    _held: HeldRun,
    path: PathBuf,
    record: Value,
}

impl LiveRun {
    fn new() -> Self {
        Self::with_child("", &[])
    }

    fn with_child(child: &str, env: &[(&str, &str)]) -> Self {
        Self::start(Scenario::new(), child, env)
    }

    fn start(scenario: Scenario, child: &str, env: &[(&str, &str)]) -> Self {
        // Polling for release would create CPU activity in the Harness tree.
        scenario.agent_does(&format!(
            "{child}\ntouch '{}'\nexec sleep 3600\n",
            scenario.path("started").display()
        ));
        let held = scenario.run_until(&[&scenario.issue_url(7)], env, "started");
        let path = fs::read_dir(scenario.path(LOGS))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().ends_with(".command.json"))
            .unwrap();
        let record = scenario.command_record(LOGS);
        let run = Self {
            scenario,
            _held: held,
            path,
            record,
        };
        // The recorder appends the startup event to the Session trace before
        // writing this line. Wait for both before callers change log ages.
        let log = run.command_log();
        let deadline = Instant::now() + support::WAIT_BOUND;
        loop {
            let contents = fs::read_to_string(&log).unwrap();
            if contents.contains("implement: session started\n") {
                return run;
            }
            assert!(
                Instant::now() < deadline,
                "missing Harness startup in {contents}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn stage_age(&mut self, minutes: i64) {
        self.named_stage_age("implement", minutes);
    }

    fn named_stage_age(&mut self, stage: &str, minutes: i64) {
        let began = (chrono::Local::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
        self.record["started_at"] = began.clone().into();
        self.record["stages"] = json!([{
            "name": stage, "began_at": began,
            "session_log": self.record["session_log"]
        }]);
        fs::write(&self.path, serde_json::to_vec(&self.record).unwrap()).unwrap();
    }

    fn log_ages(&self, command: u64, session: u64) {
        self.age_logs(
            Duration::from_secs(command * 60),
            Duration::from_secs(session * 60),
        );
    }

    fn age_logs(&self, command: Duration, session: Duration) {
        for (path, age) in [(self.command_log(), command), (self.session_log(), session)] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(FileTimes::new().set_modified(SystemTime::now() - age))
                .unwrap();
        }
    }

    fn command_log(&self) -> PathBuf {
        self.path.with_extension("").with_extension("log")
    }

    fn session_log(&self) -> PathBuf {
        PathBuf::from(self.record["session_log"].as_str().unwrap())
    }

    fn working_lines(&self) -> usize {
        fs::read_to_string(self.command_log())
            .unwrap()
            .matches(WORKING_LINE)
            .count()
    }

    fn suspended(&mut self, minutes: u64) {
        self.record["stages"][0]["suspended_seconds"] = json!(minutes * 60);
        fs::write(&self.path, serde_json::to_vec(&self.record).unwrap()).unwrap();
    }

    fn status(&self) -> Value {
        let result = self.scenario.run(&["status", "--json"]);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        let status: Value = serde_json::from_str(&result.stdout).unwrap();
        status["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|command| command["state"] == "live")
            .unwrap()
            .clone()
    }

    fn history(&self, number: u32, duration: Option<i64>, minutes_ago: i64, repo: &str) {
        self.named_history("implement", number, duration, minutes_ago, repo);
    }

    fn named_history(
        &self,
        stage: &str,
        number: u32,
        duration: Option<i64>,
        minutes_ago: i64,
        repo: &str,
    ) {
        let mut record = self.record.clone();
        let ended = chrono::Local::now() - chrono::Duration::minutes(minutes_ago);
        let began = ended - chrono::Duration::minutes(duration.unwrap_or(1));
        record["started_at"] = began.to_rfc3339().into();
        record["ended_at"] = ended.to_rfc3339().into();
        record["outcome"] = "ready for review".into();
        record["repository"] = repo.into();
        record["issue"]["number"] = number.into();
        record["session_log"] = Value::Null;
        record["stages"] = duration.map_or(json!([]), |_| {
            json!([{
                "name": stage, "began_at": began.to_rfc3339(), "session_log": null
            }])
        });
        let folder = self
            .scenario
            .path(&format!("home/.thirdshift/logs/{repo}/commands/issue"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join(format!("{number}-fixture.command.json")),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn a_quiet_cpu_busy_harness_child_keeps_a_ticket_run_out_of_silent() {
    let mut run = LiveRun::with_child("yes >/dev/null &", SHORT_WAITING_LINES);
    // Advance the age status sees without making the fake Harness burn CPU for ten minutes.
    run.stage_age(12);
    run.log_ages(12, 12);
    let log = run.command_log();
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline
        && fs::read_to_string(&log)
            .unwrap()
            .matches("implement: still working: yes (pid ")
            .count()
            < 2
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    let status = run.status();
    assert_eq!(
        status["health"]["state"], "ok",
        "quiet Ticket run with a CPU-busy child should be working"
    );
    assert!(
        fs::read_to_string(log)
            .unwrap()
            .matches("implement: still working: yes (pid ")
            .count()
            >= 2,
        "expected repeated working lines naming the busy child"
    );
}

#[test]
fn a_quiet_sleeping_harness_child_stays_silent() {
    let mut run = LiveRun::with_child("", SHORT_WAITING_LINES);
    run.stage_age(12);
    assert_eq!(run.status()["health"]["state"], "ok");
    // Age the logs after the first status read. Leave nine seconds for
    // multiple producer checks before the logs reach the real Silent threshold.
    let age = Duration::from_secs(591);
    run.age_logs(age, age);
    let deadline = Instant::now() + support::WAIT_BOUND;
    let mut status = run.status();
    while status["health"]["state"] == "ok" && run.working_lines() == 0 && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(100));
        status = run.status();
    }
    let log = fs::read_to_string(run.command_log()).unwrap();
    assert!(!log.contains(WORKING_LINE), "{log}");
    assert_eq!(status["health"]["state"], "silent", "{}", status["health"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_busy_ticket_run_stays_working_after_an_initial_log_burst() {
    let scenario = Scenario::new();
    scenario.user_config_is("[logs]\nwaiting_line_minutes = 2\n[inbox]\nsilent_minutes = 3\n");
    let library = scenario.path("status-clock.so");
    support::clock::compile(&library);
    let offset = scenario.path("status-clock-offset");
    let run = LiveRun::start(
        scenario,
        "yes >/dev/null &",
        &[("THIRDSHIFT_WAITING_MINUTE_MS", "2500")],
    );
    writeln!(
        File::options()
            .append(true)
            .open(run.session_log())
            .unwrap()
    )
    .unwrap();
    let initial_growth = run.session_log().metadata().unwrap().modified().unwrap();
    // Wait past the first producer check, with time left before its old
    // second check. Advance the reader just past the original log's expiry.
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline && run.working_lines() == 0 {
        std::thread::sleep(Duration::from_millis(100));
    }
    let advance = 182_u64.saturating_sub(initial_growth.elapsed().unwrap().as_secs());
    fs::write(&offset, advance.to_string()).unwrap();
    let result = run.scenario.run_with_env(
        &["status", "--json"],
        &[
            ("LD_PRELOAD", library.to_str().unwrap()),
            ("THIRDSHIFT_REVIEW_CLOCK_OFFSET", offset.to_str().unwrap()),
        ],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let status: Value = serde_json::from_str(&result.stdout).unwrap();
    let command = status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["state"] == "live")
        .unwrap();
    assert_eq!(command["health"]["state"], "ok", "{}", command["health"]);
    assert!(run.working_lines() > 0);
}

#[test]
fn a_working_line_names_a_busy_child_that_exits_between_lines() {
    let run = LiveRun::with_child(
        "sleep 6.2; yes >/dev/null & worker=$!; sleep 2.6; kill \"$worker\"; wait \"$worker\" || :",
        &[("THIRDSHIFT_WAITING_MINUTE_MS", "1100")],
    );
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline && run.working_lines() == 0 {
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = fs::read_to_string(run.command_log()).unwrap();
    assert!(log.contains("implement: still working: yes (pid "), "{log}");
}

#[test]
fn status_explains_suspended_stage_time_without_changing_its_wall_clock_age() {
    let mut run = LiveRun::new();
    run.stage_age(606);
    run.log_ages(0, 0);
    for suspended in [None, Some(0), Some(34800)] {
        if let Some(seconds) = suspended {
            run.record["stages"][0]["suspended_seconds"] = seconds.into();
        }
        fs::write(&run.path, serde_json::to_vec(&run.record).unwrap()).unwrap();
        let output = run.scenario.run(&["status"]);
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        assert!(
            output.stdout.contains("implement · 10 hr"),
            "{}",
            output.stdout
        );
        let stage = &run.status()["stage"];
        assert!(stage["age_seconds"].as_i64().unwrap() >= 36360, "{stage}");
        if suspended == Some(34800) {
            assert!(
                output.stdout.contains(" · 9 hr 40 min suspended"),
                "{}",
                output.stdout
            );
            assert_eq!(stage["suspended_seconds"], 34800);
        } else {
            assert!(!output.stdout.contains("suspended"), "{}", output.stdout);
            assert!(stage.get("suspended_seconds").is_none(), "{stage}");
        }
    }
}

#[test]
fn silent_requires_both_logs_and_escalates_in_status_and_show() {
    let mut run = LiveRun::new();
    run.stage_age(60);
    for ages in [(45, 0), (0, 45), (9, 9)] {
        run.log_ages(ages.0, ages.1);
        assert_eq!(run.status()["health"]["state"], "ok");
    }
    for (minutes, step, words) in [(14, 1, "silent 14 min"), (45, 2, "silent 45 min · past 30")] {
        run.log_ages(minutes, minutes);
        let status = run.status();
        assert_eq!(status["health"]["state"], "silent");
        assert_eq!(status["health"]["step"], step);
        for args in [vec!["status"], vec!["show", "widgets#7"]] {
            let output = run.scenario.run(&args);
            assert_eq!(output.code, Some(0), "{}", output.stderr);
            assert!(output.stdout.contains(words), "{}", output.stdout);
        }
    }
    run.scenario
        .user_config_is("[inbox]\nsilent_minutes = 20\n");
    run.log_ages(14, 14);
    assert_eq!(run.status()["health"]["state"], "ok");
}

#[test]
fn silent_watches_only_session_trace_records() {
    use std::io::Write;

    let mut run = LiveRun::new();
    run.stage_age(60);
    run.log_ages(20, 20);
    let session = PathBuf::from(run.record["session_log"].as_str().unwrap());
    let records = session.clone();
    let event =
        support::session_trace::records(r#"{"type":"assistant","message":{"content":"Working"}}"#);
    fs::write(&records, &event).unwrap();
    assert_eq!(run.status()["health"]["state"], "ok");

    File::options()
        .write(true)
        .open(&records)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(20 * 60)))
        .unwrap();
    assert_eq!(run.status()["health"]["state"], "silent");
    File::options()
        .append(true)
        .open(&records)
        .unwrap()
        .write_all(event.as_bytes())
        .unwrap();
    assert_eq!(run.status()["health"]["state"], "ok");
    fs::remove_file(&records).unwrap();
    assert_eq!(run.status()["health"]["state"], "silent");
}

#[test]
fn slow_uses_the_repositorys_last_thirty_records_and_escalates_at_twice_the_top() {
    let mut run = LiveRun::new();
    run.stage_age(20);
    run.log_ages(0, 0);
    for (number, duration) in [(10, 10), (11, 14)] {
        run.history(number, Some(duration), 100, "acme/widgets");
    }
    assert_eq!(run.status()["health"]["state"], "ok");
    let shown = run.scenario.run(&["show", "widgets#7", "--json"]);
    let shown: Value = serde_json::from_str(&shown.stdout).unwrap();
    assert!(shown["command"]["usual_ranges"]["implement"].is_null());
    run.history(12, Some(20), 100, "acme/widgets");
    for number in 20..46 {
        run.history(number, None, 200, "acme/widgets");
    }
    run.history(90, Some(900), 2000, "acme/widgets");
    for number in 100..103 {
        run.history(number, Some(900), 100, "other/gadgets");
    }
    for (age, step, words) in [
        (20, 1, "slower than usual (12–17 min), still working"),
        (34, 2, "2× usual"),
        (51, 2, "3× usual"),
    ] {
        run.stage_age(age);
        let status = run.status();
        assert_eq!(status["health"]["state"], "slow", "{status}");
        assert_eq!(status["health"]["step"], step);
        assert_eq!(
            status["group"],
            if step == 1 { "working" } else { "needs you" },
            "{status}"
        );
        assert_eq!(
            status["needs_you_kind"],
            if step == 1 {
                Value::Null
            } else {
                json!("slow")
            }
        );
        let shown = run.scenario.run(&["show", "widgets#7", "--json"]);
        assert_eq!(shown.code, Some(0), "{}", shown.stderr);
        let shown: Value = serde_json::from_str(&shown.stdout).unwrap();
        assert_eq!(
            shown["command"]["usual_ranges"]["implement"],
            json!({"lower_seconds":720.0, "upper_seconds":1020.0})
        );
        assert_eq!(shown["command"]["health"]["state"], "slow");
        for args in [vec!["status"], vec!["show", "widgets#7"]] {
            let output = run.scenario.run(&args);
            assert!(output.stdout.contains(words), "{}", output.stdout);
            assert!(output.stdout.contains("12–17 min"), "{}", output.stdout);
        }
    }
    run.log_ages(45, 45);
    assert_eq!(run.status()["health"]["state"], "silent");
}

#[test]
fn slow_leaves_out_suspended_time_without_resetting_work_before_wake() {
    let mut run = LiveRun::new();
    for stage in ["implement", "CI watch"] {
        for number in 10..13 {
            run.named_history(stage, number, Some(10), 200, "acme/widgets");
        }
        for (age, suspended, health, step, multiple) in [
            (65, 60, "ok", Value::Null, Value::Null),
            (65, 0, "slow", json!(2), json!(6)),
            (75, 60, "slow", json!(1), json!(1)),
            (85, 60, "slow", json!(2), json!(2)),
        ] {
            run.named_stage_age(stage, age);
            run.suspended(suspended);
            run.log_ages(0, 0);
            let status = run.status();
            assert_eq!(status["health"]["state"], health, "{status}");
            assert_eq!(status["health"]["step"], step, "{status}");
            assert_eq!(status["health"]["multiple"], multiple, "{status}");
            assert_eq!(
                status["group"],
                if health == "ok" || step == json!(1) {
                    if stage == "CI watch" {
                        "landing"
                    } else {
                        "working"
                    }
                } else {
                    "needs you"
                },
                "{status}"
            );
        }
    }
}

#[test]
fn silent_leaves_out_only_suspensions_since_the_logs_last_grew() {
    let mut run = LiveRun::new();
    for (quiet, suspended, resumed_ago, health, worked, step) in [
        (65, 60, 5, "ok", 5, Value::Null),
        (74, 60, 5, "silent", 14, json!(1)),
        (105, 60, 5, "silent", 45, json!(2)),
        (20, 60, 25, "silent", 20, json!(1)),
        (14, 0, 0, "silent", 14, json!(1)),
    ] {
        run.stage_age(180);
        run.suspended(suspended);
        if suspended > 0 {
            run.record["stages"][0]["suspensions"] = json!([{
                "resumed_at": (chrono::Local::now() - chrono::Duration::minutes(resumed_ago)).to_rfc3339(),
                "seconds": suspended * 60
            }]);
            fs::write(&run.path, serde_json::to_vec(&run.record).unwrap()).unwrap();
        }
        run.log_ages(quiet, quiet);
        let status = run.status();
        assert_eq!(status["health"]["state"], health, "{status}");
        assert_eq!(status["health"]["step"], step, "{status}");
        if health == "silent" {
            let seconds = status["health"]["seconds"].as_u64().unwrap();
            assert!(
                (worked * 60..worked * 60 + 10).contains(&seconds),
                "{status}"
            );
        }
        assert_eq!(
            status["group"],
            if health == "ok" {
                "working"
            } else {
                "needs you"
            },
            "{status}"
        );
    }
}

#[test]
fn status_warns_when_waiting_lines_are_not_more_frequent_than_silence() {
    let scenario = Scenario::new();
    for waiting in [1, 5] {
        scenario.user_config_is(&format!(
            "[logs]\nwaiting_line_minutes = {waiting}\n[inbox]\nsilent_minutes = 1\n"
        ));
        let output = scenario.run(&["status", "--json"]);
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        serde_json::from_str::<Value>(&output.stdout).unwrap();
        assert!(
            output.stderr.contains("logs.waiting_line_minutes"),
            "{}",
            output.stderr
        );
        assert!(
            output.stderr.contains("inbox.silent_minutes"),
            "{}",
            output.stderr
        );
        assert!(output.stderr.contains("30 sec"), "{}", output.stderr);
    }
    scenario.user_config_is("[logs]\nwaiting_line_minutes = 1\n[inbox]\nsilent_minutes = 2\n");
    assert!(!scenario.run(&["status"]).stderr.contains("warning"));
}

#[test]
fn a_dispatch_stage_is_never_slow_or_silent_since_its_dispatched_command_carries_health() {
    let mut run = LiveRun::new();
    for number in 10..13 {
        run.named_history("dispatched Run", number, Some(10), 100, "acme/widgets");
    }
    run.named_stage_age("dispatched Run", 600);
    run.log_ages(300, 300);
    let status = run.status();
    assert_eq!(status["stage"]["name"], "dispatched Run", "{status}");
    assert_eq!(status["health"]["state"], "ok", "{status}");
    assert!(
        status["usual_ranges"]["dispatched Run"].is_null(),
        "{status}"
    );
    let text = run.scenario.run(&["status"]);
    assert!(
        text.stdout
            .contains(" · dispatched Ticket run · 10 hr 0 min\n"),
        "{}",
        text.stdout
    );
}
