use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, FixedOffset};

use super::*;
use crate::github::ListedIssue;
use crate::harness::{ChosenBy, Harness};
use crate::issue::IssueUrl;
use crate::logs::effects::{OnMachine, Tail};

const STAMP: &str = "20261003T120000-0400";
const ACTIVITY: &str = "/logs/acme/widgets/activity.log";

#[derive(Default)]
struct Memory {
    now: Option<DateTime<FixedOffset>>,
    monotonic: Option<std::time::Duration>,
    terminal: Vec<(Stream, String)>,
    files: BTreeMap<PathBuf, String>,
    command_open_fails: bool,
    existing_on_open_failure: Option<PathBuf>,
    command_bytes_left: Option<usize>,
    activity_read_fails: bool,
    activity_write_fails: bool,
    terminal_fails: bool,
    record_write_fails: bool,
    reused_pid: bool,
    /// Session traces that read as observed, each with one tool error.
    observed_sessions: Vec<PathBuf>,
}

#[derive(Clone, Default)]
struct Scripted(Arc<Mutex<Memory>>);

impl Scripted {
    fn advance(&self, wall_seconds: i64, monotonic_seconds: u64) {
        let now = self.clone().now();
        let mut memory = self.0.lock().unwrap();
        memory.now = Some(now + chrono::Duration::seconds(wall_seconds));
        memory.monotonic = Some(
            memory.monotonic.unwrap_or_default()
                + std::time::Duration::from_secs(monotonic_seconds),
        );
    }

    fn command_record(&self) -> CommandRecord {
        let memory = self.0.lock().unwrap();
        let records: Vec<_> = memory
            .files
            .iter()
            .filter(|(path, _)| path.to_string_lossy().ends_with(".command.json"))
            .collect();
        assert_eq!(records.len(), 1);
        serde_json::from_str(records[0].1).unwrap()
    }

    fn terminal(&self) -> String {
        self.0
            .lock()
            .unwrap()
            .terminal
            .iter()
            .map(|(_, line)| line.as_str())
            .collect()
    }

    fn file(&self, path: impl AsRef<Path>) -> String {
        self.0
            .lock()
            .unwrap()
            .files
            .get(path.as_ref())
            .cloned()
            .unwrap_or_default()
    }
}

struct Writer {
    memory: Scripted,
    path: PathBuf,
}

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut memory = self.memory.0.lock().unwrap();
        let length = match &mut memory.command_bytes_left {
            Some(0) => return Err(io::Error::other("Command write failed")),
            Some(left) => {
                let length = bytes.len().min(*left);
                *left -= length;
                length
            }
            None => bytes.len(),
        };
        memory
            .files
            .get_mut(&self.path)
            .unwrap()
            .push_str(std::str::from_utf8(&bytes[..length]).unwrap());
        Ok(length)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl owner::Files for Scripted {
    type CommandLog = Writer;

    fn create_command_log(&mut self, path: &Path) -> io::Result<Writer> {
        let mut memory = self.0.lock().unwrap();
        if memory.command_open_fails {
            if memory.existing_on_open_failure.is_some() {
                memory
                    .files
                    .insert(path.into(), "previous content\n".into());
                memory.existing_on_open_failure = Some(path.into());
            }
            return Err(io::Error::other("Command open failed"));
        }
        if memory.files.contains_key(path) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        memory.files.insert(path.to_path_buf(), String::new());
        Ok(Writer {
            memory: self.clone(),
            path: path.to_path_buf(),
        })
    }
}

impl Outside for Scripted {
    fn suspension_line(&mut self, writer: &mut Writer, line: &str) -> io::Result<()> {
        writeln!(writer, "{line}")
    }

    fn session_signals(
        &mut self,
        log: &Path,
    ) -> Option<crate::logs::session_signals::SessionSignals> {
        let observed = self
            .0
            .lock()
            .unwrap()
            .observed_sessions
            .iter()
            .any(|seen| seen == log);
        observed.then(|| crate::logs::session_signals::SessionSignals {
            harness: Some("claude".into()),
            harness_version: None,
            service_version: None,
            signals: crate::logs::session_signals::Signals {
                tool_errors: 1,
                ..Default::default()
            },
        })
    }

    fn review_summary(&mut self, log: &Path) -> Option<Vec<u8>> {
        self.0
            .lock()
            .unwrap()
            .files
            .get(&crate::logs::session::original(log).with_extension("review-summary.json"))
            .map(|text| text.as_bytes().to_vec())
    }

    fn command_records(&mut self, root: &Path) -> Result<BTreeMap<PathBuf, CommandTree>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .files
            .iter()
            .filter_map(|(path, contents)| {
                path.starts_with(root)
                    .then(|| {
                        serde_json::from_str(contents)
                            .ok()
                            .map(|tree| (path.clone(), tree))
                    })
                    .flatten()
            })
            .collect())
    }

    fn stop_request(&mut self, record: &Path) -> Option<crate::logs::stop::Request> {
        let memory = self.0.lock().unwrap();
        serde_json::from_str(memory.files.get(&record.with_extension("stop.json"))?).ok()
    }

    fn hostname(&mut self) -> String {
        "factory".into()
    }
    fn process_start(&mut self, _: u32) -> Option<String> {
        Some(
            if self.0.lock().unwrap().reused_pid {
                "start-2"
            } else {
                "start-1"
            }
            .into(),
        )
    }
    fn replace_record(&mut self, path: &Path, bytes: &[u8]) -> Result<()> {
        if self.0.lock().unwrap().record_write_fails {
            anyhow::bail!("disk full");
        }
        self.0
            .lock()
            .unwrap()
            .files
            .insert(path.into(), String::from_utf8(bytes.to_vec())?);
        Ok(())
    }
    fn remove_record(&mut self, path: &Path) -> Result<()> {
        if self.0.lock().unwrap().record_write_fails {
            anyhow::bail!("disk full");
        }
        self.0.lock().unwrap().files.remove(path);
        Ok(())
    }

    fn now(&mut self) -> DateTime<FixedOffset> {
        self.0
            .lock()
            .unwrap()
            .now
            .unwrap_or_else(|| DateTime::parse_from_rfc3339("2026-10-03T12:00:00-04:00").unwrap())
    }

    fn monotonic(&mut self) -> std::time::Duration {
        let scripted = self.0.lock().unwrap().monotonic;
        scripted.unwrap_or_else(|| {
            self.now()
                .signed_duration_since(
                    DateTime::parse_from_rfc3339("2026-10-03T12:00:00-04:00").unwrap(),
                )
                .to_std()
                .unwrap_or_default()
        })
    }

    fn emit(&mut self, stream: Stream, line: &str) -> io::Result<()> {
        let mut memory = self.0.lock().unwrap();
        if memory.terminal_fails {
            return Err(io::Error::other("terminal closed"));
        }
        memory.terminal.push((stream, format!("{line}\n")));
        Ok(())
    }

    fn activity_tail(&mut self, path: &Path, limit: u64) -> Result<Tail> {
        let mut memory = self.0.lock().unwrap();
        if memory.activity_read_fails {
            anyhow::bail!("Activity read failed");
        }
        let file = memory.files.entry(path.to_path_buf()).or_default();
        let from = file.len().saturating_sub(limit as usize);
        Ok(Tail {
            from: from as u64,
            bytes: file.as_bytes()[from..].to_vec(),
        })
    }

    fn append_activity(&mut self, path: &Path, line: &str) -> Result<()> {
        let mut memory = self.0.lock().unwrap();
        if memory.activity_write_fails {
            anyhow::bail!("Activity write failed");
        }
        memory
            .files
            .entry(path.to_path_buf())
            .or_default()
            .push_str(line);
        Ok(())
    }
}

fn issue() -> IssueUrl {
    IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap()
}

fn listed() -> ListedIssue {
    ListedIssue {
        issue: issue(),
        title: "Make widgets".into(),
        labels: Default::default(),
    }
}

fn started_recording(begin: Begin<'_>, work: Work<'_>) -> (Record<Scripted>, Scripted) {
    let memory = Scripted::default();
    memory.0.lock().unwrap().monotonic = Some(std::time::Duration::ZERO);
    let mut record = Record::new(memory.clone());
    record.begin(begin);
    record.configured(&config(false));
    record.started(work, &harness());
    (record, memory)
}

#[test]
fn suspension_is_saved_and_logged_before_the_live_stage_ends() {
    let (mut record, memory) = started_recording(Begin::Run(&issue()), Work::Run(&issue()));
    record.check_suspension();
    {
        let mut clock = memory.0.lock().unwrap();
        clock.now = Some(DateTime::parse_from_rfc3339("2026-10-03T12:02:30-04:00").unwrap());
        clock.monotonic = Some(std::time::Duration::from_secs(30));
    }
    record.check_suspension();
    record.check_suspension();
    let saved: serde_json::Value =
        serde_json::from_str(&memory.file(record.record_path().unwrap())).unwrap();
    assert_eq!(saved["stages"][0]["suspended_seconds"], 120);
    assert_eq!(
        saved["stages"][0]["suspensions"],
        serde_json::json!([{
            "resumed_at": "2026-10-03T12:02:30-04:00", "seconds": 120
        }])
    );
    assert!(saved["outcome"].is_null());
    assert_eq!(saved["stages"].as_array().unwrap().len(), 1);
    let log = memory.file(record.command_log_path().unwrap());
    assert_eq!(log.matches("host was suspended 2 min").count(), 1, "{log}");
}

#[test]
fn wake_annotation_keeps_silent_work_and_real_output_clears_it() {
    use crate::logs::reading::{Health, Snapshot};

    let root = tempfile::tempdir().unwrap();
    let mut config = config(false);
    config.logs_dir = root.path().to_path_buf();
    let mut recorder = Record::new(OnMachine);
    recorder.begin(Begin::Run(&issue()));
    recorder.configured(&config);
    recorder.started(Work::Run(&issue()), &harness());
    let now = chrono::Local::now();
    let path = recorder.record_path().unwrap();
    let mut facts: CommandRecord = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    facts.stages[0].began_at = (now - chrono::Duration::minutes(90)).to_rfc3339();
    facts.stages[0].suspended_seconds = 3600;
    facts.stages[0].suspensions = vec![Suspension {
        resumed_at: now.fixed_offset(),
        seconds: 3600,
    }];
    std::fs::write(&path, serde_json::to_vec(&facts).unwrap()).unwrap();
    let log = recorder.command_log_path().unwrap();
    std::fs::File::open(&log)
        .unwrap()
        .set_modified((now - chrono::Duration::minutes(74)).into())
        .unwrap();
    let observed = |expected_silent| {
        let snapshot = Snapshot::load(root.path(), now).unwrap();
        let command = snapshot.resolve(&facts.name).unwrap().owner.unwrap();
        assert_eq!(
            matches!(command.health, Some(Health::Silent { .. })),
            expected_silent
        );
        if expected_silent {
            assert!(matches!(
                command.health,
                Some(Health::Silent { seconds: 840, .. })
            ));
        }
    };
    observed(true);
    let annotation = progress::progress_line("12:00:00", "host was suspended 1 hr");
    recorder.eprint(&annotation);
    observed(true);
    // Multiple suspension annotations must keep the same real-activity baseline.
    recorder.eprint(&progress::relayed(7, &annotation));
    observed(true);
    recorder.eprint(&progress::relayed(8, &progress::relayed(7, &annotation)));
    observed(true);
    let real_output = progress::progress_line("12:00:01", "test output: host was suspended 1 hr");
    recorder.eprint(&progress::relayed(7, &real_output));
    observed(false);
    recorder.print("working again");
    observed(false);
    assert!(
        std::fs::read_to_string(log)
            .unwrap()
            .contains("host was suspended 1 hr")
    );
}

#[test]
fn small_clock_steps_are_ignored_and_suspensions_add_to_the_stage_that_was_live() {
    let (mut record, memory) = started_recording(Begin::Run(&issue()), Work::Run(&issue()));
    // Successive 30-second clock steps must not accumulate into a suspension.
    for _ in 0..3 {
        memory.advance(60, 30);
        record.check_suspension();
    }
    assert_eq!(memory.command_record().stages[0].suspended_seconds, 0);
    assert!(
        !memory
            .file(record.command_log_path().unwrap())
            .contains("host was suspended")
    );
    memory.advance(150, 30);
    record.check_suspension();
    memory.advance(90, 30);
    // The transition itself must sample before it changes the stage.
    record.stage(StageName::CodeReview, None);
    assert_eq!(memory.command_record().stages[0].suspended_seconds, 180);
    assert_eq!(memory.command_record().stages[1].suspended_seconds, 0);
    memory.advance(210, 30);
    record.check_suspension();
    let saved = memory.command_record();
    assert_eq!(saved.stages[0].suspended_seconds, 180);
    assert_eq!(saved.stages[1].suspended_seconds, 180);
    let log = memory.file(record.command_log_path().unwrap());
    assert_eq!(log.matches("host was suspended").count(), 3, "{log}");
    assert!(log.contains("host was suspended 2 min"), "{log}");
    assert!(log.contains("host was suspended 1 min"), "{log}");
    assert!(log.contains("host was suspended 3 min"), "{log}");
    record.outcome("ready for review", None, None);
    memory.advance(150, 30);
    record.check_suspension();
    assert_eq!(memory.command_record().stages[1].suspended_seconds, 180);
    assert_eq!(memory.file(record.command_log_path().unwrap()), log);
}

#[test]
fn every_command_kind_records_suspension_in_its_live_stage() {
    let issue = issue();
    let listed = listed();
    let repo = issue.repo();
    for (begin, work) in [
        (Begin::Run(&issue), Work::Run(&issue)),
        (Begin::Run(&issue), Work::SpecRun(&issue)),
        (Begin::ArchitectRun, Work::ArchitectRun(&repo)),
        (Begin::PickupRun, Work::PickupRun(&listed)),
        (Begin::SecurityRun, Work::SecurityRun(&repo)),
        (Begin::ScoringRun, Work::ScoringRun(&repo)),
        (
            Begin::TriageRun { pass: false },
            Work::TriageRun {
                repo: &repo,
                issue: None,
            },
        ),
        (Begin::FixRun { pass: false }, Work::FixRun(&repo)),
        (Begin::ReleaseRun { pass: false }, Work::ReleaseRun(&repo)),
        (Begin::ReviewRun { pass: false }, Work::ReviewRun(&repo)),
        (Begin::Experiment, Work::Experiment(&repo)),
        (
            Begin::Process {
                name: "eval",
                pass: false,
            },
            Work::Process {
                repo: &repo,
                name: "eval",
            },
        ),
    ] {
        let (mut record, memory) = started_recording(begin, work);
        record.stage(StageName::ProcessStep, None);
        memory.advance(150, 30);
        record.check_suspension();
        let saved = memory.command_record();
        assert_eq!(
            saved.stages.last().unwrap().suspended_seconds,
            120,
            "{}",
            saved.kind
        );
        let log = memory.file(record.command_log_path().unwrap());
        assert_eq!(
            log.matches("host was suspended 2 min").count(),
            1,
            "{}: {log}",
            saved.kind
        );
    }
}

#[test]
fn session_ancestry_reconstructs_from_the_saved_command_record() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());
    record.stage(StageName::Implement, None);
    let live = record.trace_context().unwrap();
    let path = record.record_path().unwrap();
    let saved: CommandRecord = serde_json::from_str(&memory.file(&path)).unwrap();
    let owner = record.captured_owner().unwrap();
    let rebuilt = crate::logs::trace::Context::from_record(&owner, &saved);
    assert_eq!(live.trace, rebuilt.trace);
    assert_eq!(live.command, rebuilt.command);
    assert_eq!(live.run, rebuilt.run);
    assert_eq!(live.stage, rebuilt.stage);
    record.stage(StageName::Repair, None);
    let repair = record.trace_context().unwrap();
    assert_eq!(live.trace, repair.trace);
    assert_eq!(live.run, repair.run);
    assert_ne!(live.stage, repair.stage);
    let saved: CommandRecord = serde_json::from_str(&memory.file(&path)).unwrap();
    let historical = crate::logs::trace::Context::from_record(&owner, &saved);
    let implement = saved
        .stages
        .iter()
        .find(|stage| stage.name == "implement")
        .unwrap();
    assert_eq!(live.stage, historical.stage_id(implement));
}

#[test]
fn a_stop_request_in_the_file_adapter_is_logged_before_the_ending() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());
    memory.0.lock().unwrap().files.insert(
        record.record_path().unwrap().with_extension("stop.json"),
        r#"{"who":"jacob","requeue":false}"#.into(),
    );
    record.ended("interrupted");
    let activity = memory.file(ACTIVITY);
    let stopped = activity
        .find("Run #7 stopped from the CLI by jacob")
        .expect(&activity);
    assert!(stopped < activity.find("Run #7 ended: interrupted").unwrap());
}

#[test]
fn quota_wait_restores_the_previous_stage_without_restarting_its_clock() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());
    record.stage(StageName::CiWatch, None);
    let stages_before = memory.command_record().stages.len();
    let began = memory
        .command_record()
        .current_stage()
        .unwrap()
        .began_at
        .clone();
    record.quota_wait(Some("2026-11-11T12:01:37Z"));
    let waiting = memory.command_record();
    assert_eq!(
        waiting.quota_wait_until.as_deref(),
        Some("2026-11-11T12:01:37Z")
    );
    assert_eq!(waiting.current_stage().unwrap().began_at, began);
    record.quota_wait(None);
    let resumed = memory.command_record();
    assert!(resumed.quota_wait_until.is_none());
    assert_eq!(resumed.current_stage().unwrap().name, "CI watch");
    assert_eq!(resumed.current_stage().unwrap().began_at, began);
    assert_eq!(resumed.stages.len(), stages_before);
}

#[test]
fn a_command_record_write_failure_warns_once_and_keeps_the_outcome() {
    let memory = Scripted::default();
    memory.0.lock().unwrap().record_write_fails = true;
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());
    record.stage(StageName::Implement, None);
    record.stage(StageName::PullRequest, None);
    // A later successful atomic write still retains completion facts.
    memory.0.lock().unwrap().record_write_fails = false;
    let ended = crate::run::Ended {
        outcome: Ok(crate::run::Reached {
            merge_label: None,
            resolution: crate::run::Resolution::PullRequest {
                url: "https://github.com/acme/widgets/pull/1".into(),
                goal: crate::run::Goal::ReadyForReview,
            },
            log: None,
            ticket_lines: Vec::new(),
        }),
        base_fix: None,
        advice: Vec::new(),
    };
    let ending = crate::command::Ending::Run(ended);
    let account = crate::run_ending::read(&ending).ok().unwrap();
    record.finished(&account);
    record.ended(account.summary());
    assert_eq!(
        memory
            .terminal()
            .matches("warning: could not keep the Command record:")
            .count(),
        1
    );
    assert!(
        memory
            .file(ACTIVITY)
            .contains("PR https://github.com/acme/widgets/pull/1 is ready for review")
    );
    let facts = memory.command_record();
    assert_eq!(facts.outcome.as_deref(), Some("ready for review"));
}

#[test]
fn completion_metrics_place_each_stage_against_repository_history() {
    let memory = Scripted::default();
    let time = |value: &str| DateTime::parse_from_rfc3339(value).unwrap();
    let mut historical = CommandRecord::new(
        Work::Run(&issue()),
        STAMP,
        &harness(),
        time("2026-10-01T12:00:00-04:00"),
    );
    historical.version = 1;
    historical.outcome = Some("ready for review".into());
    historical.ended_at = Some("2026-10-01T12:12:00-04:00".into());
    historical.stages = vec![
        Stage {
            name: "implement".into(),
            began_at: "2026-10-01T12:00:00-04:00".into(),
            session_log: None,
            harness: None,
            model: None,
            effort: None,
            suspended_seconds: 0,
            suspensions: Vec::new(),
        },
        Stage {
            name: "pull request".into(),
            began_at: "2026-10-01T12:01:00-04:00".into(),
            session_log: None,
            harness: None,
            model: None,
            effort: None,
            suspended_seconds: 0,
            suspensions: Vec::new(),
        },
        Stage {
            name: "CI watch".into(),
            began_at: "2026-10-01T12:11:00-04:00".into(),
            session_log: None,
            harness: None,
            model: None,
            effort: None,
            suspended_seconds: 0,
            suspensions: Vec::new(),
        },
    ];
    for number in 1..=3 {
        memory.0.lock().unwrap().files.insert(
            format!("/logs/acme/widgets/commands/issue/{number}-history.command.json").into(),
            serde_json::to_string(&historical).unwrap(),
        );
    }
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());
    for (at, stage) in [
        ("2026-10-03T12:01:00-04:00", StageName::PullRequest),
        ("2026-10-03T12:06:00-04:00", StageName::CiWatch),
        ("2026-10-03T12:09:00-04:00", StageName::Cleanup),
    ] {
        memory.0.lock().unwrap().now = Some(time(at));
        record.stage(stage, None);
    }
    memory.0.lock().unwrap().now = Some(time("2026-10-03T12:10:00-04:00"));
    let ended = crate::run::Ended {
        outcome: Ok(crate::run::Reached {
            merge_label: None,
            resolution: crate::run::Resolution::PullRequest {
                url: "https://github.com/acme/widgets/pull/1".into(),
                goal: crate::run::Goal::ReadyForReview,
            },
            log: None,
            ticket_lines: Vec::new(),
        }),
        base_fix: None,
        advice: Vec::new(),
    };
    record.finished(&crate::run_ending::Account::of_run(&ended));
    let path = record.record_path().unwrap();
    let saved: serde_json::Value = serde_json::from_str(&memory.file(path)).unwrap();
    let metrics = &saved["run_metrics"];
    assert_eq!(metrics["total_minutes"], 10.0);
    assert_eq!(metrics["repairs"], 0);
    assert_eq!(metrics["ci_rounds"], 1);
    for (index, (minutes, position, range)) in [
        (1.0, "within", Some(60.0)),
        (5.0, "below", Some(600.0)),
        (3.0, "above", Some(60.0)),
        (1.0, "too_few_runs", None),
    ]
    .into_iter()
    .enumerate()
    {
        let stage = &metrics["stages"][index];
        assert_eq!(stage["minutes"], minutes);
        assert_eq!(stage["seconds"], minutes * 60.0);
        assert_eq!(stage["position"], position);
        assert_eq!(
            stage["usual_range"],
            range
                .map(|seconds| serde_json::json!({
                    "lower_seconds": seconds, "upper_seconds": seconds
                }))
                .unwrap_or(serde_json::Value::Null)
        );
    }
}

#[test]
fn a_command_records_its_version_at_start_and_where_a_failure_stopped_at_its_end() {
    let failed =
        |failure: anyhow::Error, recovery: Option<crate::recovery::Stage>| crate::run::Ended {
            outcome: Err(crate::failed_run::FailedRun {
                recovery: recovery.map(|stage| {
                    Box::new(crate::recovery::Recovery::new(
                        stage,
                        crate::recovery::Preservation::Remote,
                    ))
                }),
                error: failure,
                pr_url: None,
                release_url: None,
                log: None,
                interrupted: false,
                ticket_lines: Vec::new(),
            }),
            base_fix: None,
            advice: Vec::new(),
        };
    let ending = |failure: anyhow::Error,
                  recovery: Option<crate::recovery::Stage>,
                  outcome: &str,
                  stages: &[StageName]| {
        let memory = Scripted::default();
        let mut record = Record::new(memory.clone());
        record.begin(Begin::Run(&issue()));
        record.configured(&config(false));
        record.started(Work::Run(&issue()), &harness());
        let path = record.record_path().unwrap();
        let started: serde_json::Value = serde_json::from_str(&memory.file(&path)).unwrap();
        assert_eq!(started["thirdshift_version"], env!("CARGO_PKG_VERSION"));
        assert!(started.get("stopped_at").is_none() && started.get("failure_category").is_none());
        for stage in stages {
            record.stage(*stage, None);
        }
        let ended = failed(failure, recovery);
        let account = crate::run_ending::Account::of_run(&ended);
        assert_eq!(account.outcome, outcome);
        record.finished(&account);
        let saved: serde_json::Value = serde_json::from_str(&memory.file(path)).unwrap();
        assert_eq!(saved["thirdshift_version"], env!("CARGO_PKG_VERSION"));
        (
            saved["stopped_at"].clone(),
            saved["failure_category"].clone(),
        )
    };
    use StageName::{CiWatch, Cleanup, Implement};
    // A Recovery's stage is kept in the Command record's own stage words.
    assert_eq!(
        ending(
            crate::failed_run::MergeHold {
                reason: "protected path".into()
            }
            .into(),
            Some(crate::recovery::Stage::SelfMerge),
            "failed",
            &[Implement, CiWatch, Cleanup],
        ),
        (serde_json::json!("Self-merge"), serde_json::json!("held"))
    );
    // Without a Recovery, the stage in force when it ended.
    assert_eq!(
        ending(
            anyhow::anyhow!("origin mismatch"),
            None,
            "failed",
            &[CiWatch]
        ),
        (
            serde_json::json!("CI watch"),
            serde_json::json!("stage_failed")
        )
    );
    // A Worktree dropped while the failure unwound enters cleanup last;
    // the stage that failed came before it (#2107).
    for recovery in [None, Some(crate::recovery::Stage::BaseFix)] {
        assert_eq!(
            ending(
                anyhow::anyhow!("origin mismatch"),
                recovery,
                "failed",
                &[Implement, CiWatch, Cleanup],
            ),
            (
                serde_json::json!("CI watch"),
                serde_json::json!("stage_failed")
            ),
            "{recovery:?}"
        );
    }
    // Cleanup alone is still where it stopped. `started` always enters the
    // Work's initial stage, so this record is finished directly.
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());
    let mut cleaned: CommandRecord =
        serde_json::from_str(&memory.file(record.record_path().unwrap())).unwrap();
    cleaned.stages.truncate(1);
    cleaned.stages[0].name = Cleanup.name().into();
    let ended = failed(anyhow::anyhow!("origin mismatch"), None);
    cleaned.finish(
        &crate::run_ending::Account::of_run(&ended),
        &mut memory.clone(),
        &crate::logs::usual_range::UsualRanges::default(),
        None,
    );
    assert_eq!(cleaned.stopped_at.as_deref(), Some("cleanup"));
    assert_eq!(
        ending(
            anyhow::anyhow!("git push failed"),
            Some(crate::recovery::Stage::Implementation),
            "failed",
            &[CiWatch],
        ),
        (
            serde_json::json!("implement"),
            serde_json::json!("stage_failed")
        )
    );
    // A plan limit pauses work and attributes no failure.
    let (stopped_at, category) = ending(
        crate::session::limits::Reached(crate::session::limits::Limit {
            harness: None,
            window: None,
            utilization: None,
            resets_at: None,
        })
        .into(),
        None,
        "paused",
        &[CiWatch, Cleanup],
    );
    assert!(stopped_at.is_null() && category.is_null());
}

#[test]
fn session_commands_save_their_run_metrics_at_completion() {
    let time = |value: &str| DateTime::parse_from_rfc3339(value).unwrap();
    let repo = issue().repo();
    let review = Path::new("/sessions/review.jsonl");
    let triage = Path::new("/sessions/triage.jsonl");
    let release = Path::new("/sessions/release.jsonl");
    let repairs = [
        Path::new("/sessions/repair-1.jsonl"),
        Path::new("/sessions/repair-2.jsonl"),
    ];
    struct Case<'a> {
        begin: Begin<'a>,
        work: Work<'a>,
        kind: &'a str,
        stages: Vec<(StageName, Option<&'a Path>)>,
        observed: usize,
        repairs: usize,
        ci_rounds: usize,
        // The first stage's Session's review findings.
        review_findings: serde_json::Value,
    }
    let cases = [
        Case {
            begin: Begin::ReviewRun { pass: false },
            work: Work::ReviewRun(&repo),
            kind: "Review run",
            stages: vec![
                (StageName::CodeReview, Some(review)),
                (StageName::PullRequest, None),
            ],
            observed: 1,
            repairs: 0,
            ci_rounds: 0,
            review_findings: serde_json::json!({"standards": 2, "spec": 1}),
        },
        Case {
            begin: Begin::TriageRun { pass: false },
            work: Work::TriageRun {
                repo: &repo,
                issue: None,
            },
            kind: "Triage run",
            stages: vec![(StageName::Triage, Some(triage))],
            observed: 1,
            repairs: 0,
            ci_rounds: 0,
            review_findings: serde_json::Value::Null,
        },
        Case {
            begin: Begin::FixRun { pass: false },
            work: Work::FixRun(&repo),
            kind: "Fix run",
            stages: vec![
                (StageName::Repair, Some(repairs[0])),
                (StageName::CiWatch, None),
                (StageName::Repair, Some(repairs[1])),
                (StageName::CiWatch, None),
            ],
            observed: 2,
            repairs: 2,
            ci_rounds: 2,
            review_findings: serde_json::Value::Null,
        },
        Case {
            begin: Begin::ReleaseRun { pass: false },
            work: Work::ReleaseRun(&repo),
            kind: "Release run",
            stages: vec![(StageName::ReleaseSummary, Some(release))],
            observed: 1,
            repairs: 0,
            ci_rounds: 0,
            review_findings: serde_json::Value::Null,
        },
    ];
    for case in cases {
        // Moving these fields out leaves the expectations readable on `case`.
        let Case {
            begin,
            work,
            kind,
            stages,
            ..
        } = case;
        let memory = Scripted::default();
        {
            let mut memory = memory.0.lock().unwrap();
            memory.observed_sessions = [review, triage, release, repairs[0], repairs[1]]
                .map(PathBuf::from)
                .to_vec();
            memory.files.insert(
                "/sessions/review.review-summary.json".into(),
                r#"{"standards": 2, "spec": 1}"#.into(),
            );
            memory.now = Some(time("2026-10-03T12:00:00-04:00"));
        }
        let mut record = Record::new(memory.clone());
        record.begin(begin);
        record.configured(&config(false));
        record.started(work, &harness());
        for (minute, (stage, log)) in stages.iter().enumerate() {
            memory.0.lock().unwrap().now = Some(time(&format!("2026-10-03T12:0{minute}:00-04:00")));
            record.stage(*stage, *log);
        }
        memory.0.lock().unwrap().now = Some(time("2026-10-03T12:08:00-04:00"));
        let ended = crate::run::Ended {
            outcome: Ok(crate::run::Reached {
                merge_label: None,
                resolution: crate::run::Resolution::PullRequest {
                    url: "https://github.com/acme/widgets/pull/1".into(),
                    goal: crate::run::Goal::ReadyForReview,
                },
                log: None,
                ticket_lines: Vec::new(),
            }),
            base_fix: None,
            advice: Vec::new(),
        };
        record.finished(&crate::run_ending::Account::of_run(&ended));
        let path = record.record_path().unwrap();
        let saved: serde_json::Value = serde_json::from_str(&memory.file(path)).unwrap();
        assert_eq!(saved["kind"], kind);
        let metrics = &saved["run_metrics"];
        assert_eq!(metrics["total_minutes"], 8.0, "{kind}: {metrics}");
        // A Fix run opens in its pull request stage, before any Session.
        let name = stages[0].0.name();
        let session = metrics["stages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|stage| stage["name"] == name)
            .unwrap_or_else(|| panic!("{kind}: no {name} stage in {metrics}"));
        assert_eq!(session["session_signals"]["harness"], "claude", "{kind}");
        let summary = &metrics["session_signals"][name];
        assert_eq!(summary["missing_sessions"], 0, "{kind}");
        assert_eq!(summary["observed_sessions"], case.observed, "{kind}");
        assert_eq!(summary["signals"]["tool_errors"], case.observed, "{kind}");
        assert_eq!(metrics["repairs"], case.repairs, "{kind}");
        assert_eq!(metrics["ci_rounds"], case.ci_rounds, "{kind}");
        assert_eq!(session["review_findings"], case.review_findings, "{kind}");
    }
}

#[test]
fn a_reused_process_id_is_not_a_live_command() {
    let mut memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());
    let facts = memory.command_record();
    assert!(facts.live(&mut memory));
    memory.0.lock().unwrap().reused_pid = true;
    assert!(!facts.live(&mut memory));
}

#[test]
fn pull_request_title_persists_and_survives_finish_without_clearing_pull_request() {
    let repo = Repo {
        owner: "acme".into(),
        name: "widgets".into(),
    };
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::FixRun { pass: false });
    record.configured(&config(false));
    record.started(Work::FixRun(&repo), &harness());
    let path = record.record_path().unwrap();
    let initial: serde_json::Value = serde_json::from_str(&memory.file(&path)).unwrap();
    assert!(initial.get("pull_request_title").is_none());
    record.pull_request("https://github.com/acme/widgets/pull/12");
    record.pull_request_title(Some("Fix widget parser".into()));
    let live: serde_json::Value = serde_json::from_str(&memory.file(&path)).unwrap();
    assert_eq!(
        live["pull_request"],
        "https://github.com/acme/widgets/pull/12"
    );
    assert_eq!(live["pull_request_title"], "Fix widget parser");
    let failed = crate::failed_run::FailedRun::from(anyhow::anyhow!("session failed"));
    let ended = crate::run::Ended {
        outcome: Err(failed),
        base_fix: None,
        advice: Vec::new(),
    };
    record.finished(&crate::run_ending::Account::of_run(&ended));
    let saved: serde_json::Value = serde_json::from_str(&memory.file(&path)).unwrap();
    assert_eq!(
        saved["pull_request"],
        "https://github.com/acme/widgets/pull/12"
    );
    assert_eq!(saved["pull_request_title"], "Fix widget parser");
}

#[test]
fn commands_started_on_the_same_issue_in_one_second_keep_separate_output_and_records() {
    let memory = Scripted::default();
    let issue = issue();
    let mut first = Record::new(memory.clone());
    first.begin(Begin::Run(&issue));
    first.configured(&config(false));
    first.started(Work::Run(&issue), &harness());
    first.issue_title(Some("first Command".into()));
    first.print("first before second starts");
    let first_log = first.command_log_path().unwrap();
    let first_record = first.record_path().unwrap();

    let mut second = Record::new(memory.clone());
    second.begin(Begin::Run(&issue));
    second.configured(&config(false));
    second.started(Work::Run(&issue), &harness());
    second.issue_title(Some("second Command".into()));
    second.print("second before interleaving");
    first.print("first after second starts");
    second.print("second after interleaving");
    let second_log = second.command_log_path().unwrap();
    assert!(
        memory
            .file(&first_log)
            .contains("first before second starts\n"),
        "starting the second Command erased the first Command output"
    );
    assert_ne!(first_log, second_log);
    assert_ne!(first_record, second.record_path().unwrap());
    for (path, own, other) in [
        (&first_log, "first", "second"),
        (&second_log, "second", "first"),
    ] {
        let bytes = memory.file(path);
        assert_eq!(
            bytes.lines().filter(|line| line.starts_with(own)).count(),
            2
        );
        assert!(!bytes.lines().any(|line| line.starts_with(other)));
    }

    // The effects adapter keeps its clock fixed, so both owners have the same
    // issue, repository, and second-resolution Command-log stamp.
    let records: Vec<CommandRecord> = memory
        .0
        .lock()
        .unwrap()
        .files
        .iter()
        .filter(|(path, _)| path.to_string_lossy().ends_with(".command.json"))
        .map(|(_, bytes)| serde_json::from_str(bytes).unwrap())
        .collect();
    let mut titles: Vec<_> = records
        .iter()
        .map(|record| record.issue.as_ref().unwrap().title.as_deref().unwrap())
        .collect();
    titles.sort();
    assert_eq!(titles, ["first Command", "second Command"]);
}

#[test]
fn concurrent_child_writes_keep_both_runs_and_leave_the_parent_untouched() {
    let memory = Scripted::default();
    let mut parent = Record::new(memory.clone());
    parent.begin(Begin::Run(&issue()));
    parent.configured(&config(false));
    parent.started(Work::SpecRun(&issue()), &harness());
    let path = parent.record_path().unwrap();
    let before = memory.file(&path);
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        for (number, stage) in [(8, StageName::CiWatch), (9, StageName::Repair)] {
            let memory = memory.clone();
            let path = path.clone();
            let barrier = &barrier;
            threads.spawn(move || {
                let issue =
                    IssueUrl::parse(&format!("https://github.com/acme/widgets/issues/{number}"))
                        .unwrap();
                let mut child = Record::new(memory);
                child.child_of(Some(path));
                child.begin(Begin::ChildRun(STAMP, crate::logs::CommandKind::Issue));
                child.configured(&config(false));
                child.started(Work::Run(&issue), &harness());
                barrier.wait();
                for _ in 0..100 {
                    child.issue_title(Some(format!("Ticket {number}")));
                    child.stage(stage, None);
                }
            });
        }
    });
    assert_eq!(memory.file(&path), before);
    let memory = memory.0.lock().unwrap();
    let children: Vec<CommandRecord> = memory
        .files
        .iter()
        .filter(|(path, _)| path.to_string_lossy().ends_with(".child.json"))
        .map(|(_, bytes)| serde_json::from_str(bytes).unwrap())
        .collect();
    assert_eq!(children.len(), 2);
    for (child, (number, stage)) in children.iter().zip([(8, "CI watch"), (9, "Repair")]) {
        assert_eq!(child.parent_record.as_ref(), Some(&path));
        assert_eq!(child.issue.as_ref().unwrap().number, number);
        assert_eq!(
            child.issue.as_ref().unwrap().title.as_deref(),
            Some(format!("Ticket {number}").as_str())
        );
        assert_eq!(child.current_stage().unwrap().name, stage);
    }
}

#[test]
fn children_of_different_dispatches_keep_separate_records_for_the_same_issue() {
    let memory = Scripted::default();
    let parent = PathBuf::from("/logs/acme/widgets/commands/secure/pass.command.json");
    for number in [20, 30] {
        let mut child = Record::new(memory.clone());
        child.child_of(Some(parent.clone()));
        child.child_dispatch(Some(format!(
            "https://github.com/acme/widgets/issues/{number}"
        )));
        child.begin(Begin::ChildRun(STAMP, crate::logs::CommandKind::Secure));
        child.configured(&config(false));
        child.started(Work::BaseFix(&issue()), &harness());
    }
    let memory = memory.0.lock().unwrap();
    let children: Vec<CommandRecord> = memory
        .files
        .values()
        .map(|bytes| serde_json::from_str(bytes).unwrap())
        .collect();
    assert_eq!(children.len(), 2);
    for (child, number) in children.iter().zip([20, 30]) {
        assert_eq!(child.parent_record.as_ref(), Some(&parent));
        assert_eq!(
            child.parent_dispatch.as_deref(),
            Some(format!("https://github.com/acme/widgets/issues/{number}").as_str())
        );
        assert_eq!(child.kind, "Base fix");
    }
}

fn config(quiet: bool) -> UserConfig {
    UserConfig::parse(
        &format!("[logs]\ndir = '/logs'\n[activity]\nquiet_skips = {quiet}\n"),
        Path::new("/home/config.toml"),
        Path::new("/home"),
    )
    .unwrap()
}

fn harness() -> Choice {
    Choice {
        harness: Harness::Claude,
        model: Some("opus".into()),
        effort: Some("high".into()),
        chosen_by: ChosenBy::Command,
    }
}

#[test]
fn a_run_records_its_complete_output_and_activity_under_its_repository() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    let issue = issue();
    record.begin(Begin::Run(&issue));
    record.eprint("checking Origin match");
    record.configured(&config(false));
    assert_eq!(record.root(&issue.repo()), Path::new("/logs/acme/widgets"));
    record.started(Work::Run(&issue), &harness());
    record.print("https://github.com/acme/widgets/pull/8");
    record.ended("ready for review");

    assert_eq!(record.stamp(), STAMP);
    let path = record.command_log_path().unwrap();
    let relative = path
        .strip_prefix(record.root(&issue.repo()))
        .unwrap()
        .display();
    let output = format!(
        "thirdshift: 12:00:00 starting on https://github.com/acme/widgets/issues/7, 2026-10-03 -0400\nchecking Origin match\nthirdshift: 12:00:00 logging this command to {}\nthirdshift: 12:00:00 sessions run on claude · opus · high\nhttps://github.com/acme/widgets/pull/8\n",
        path.display()
    );
    assert_eq!(memory.terminal(), output);
    assert_eq!(memory.file(&path), output);
    assert_eq!(
        memory.file(ACTIVITY),
        format!(
            "2026-10-03 12:00:00 Run #7 started: {relative}, on claude · opus · high\n2026-10-03 12:00:00 Run #7 ended: ready for review\n"
        )
    );
}

#[test]
fn each_work_kind_records_only_its_first_start_and_keeps_its_own_command_folder() {
    let issue = issue();
    let listed = listed();
    let repo = issue.repo();
    let dispatched = IssueUrl::parse("https://github.com/other/repo/issues/8").unwrap();
    for (begin, work, beginning, subject, relative) in [
        (
            Begin::Run(&issue),
            Work::Run(&issue),
            "starting on https://github.com/acme/widgets/issues/7",
            "Run #7",
            "commands/issue/7-20261003T120000-0400.log",
        ),
        (
            Begin::Run(&issue),
            Work::SpecRun(&issue),
            "starting on https://github.com/acme/widgets/issues/7",
            "Spec run #7",
            "commands/issue/7-20261003T120000-0400.log",
        ),
        (
            Begin::PickupRun,
            Work::PickupRun(&listed),
            "Pickup run starting",
            "Pickup run #7",
            "commands/pickup/7-20261003T120000-0400.log",
        ),
        (
            Begin::ArchitectRun,
            Work::ArchitectRun(&repo),
            "Architect run starting",
            "Architect run",
            "commands/architect/20261003T120000-0400.log",
        ),
    ] {
        let memory = Scripted::default();
        let mut record = Record::new(memory.clone());
        record.begin(begin);
        record.configured(&config(true));
        record.started(work, &harness());
        record.started(Work::Run(&dispatched), &Choice::default());
        record.started(Work::SpecRun(&dispatched), &Choice::default());
        record.ended("ready");
        let path = record.command_log_path().unwrap();
        assert_eq!(owner::decode(&path).unwrap().identity.stamp, STAMP);
        assert_eq!(
            path.parent(),
            Path::new("/logs/acme/widgets").join(relative).parent()
        );
        let relative = path.strip_prefix("/logs/acme/widgets").unwrap().display();
        let output = format!(
            "thirdshift: 12:00:00 {beginning}, 2026-10-03 -0400\nthirdshift: 12:00:00 logging this command to {}\nthirdshift: 12:00:00 sessions run on claude · opus · high\n",
            path.display()
        );
        assert_eq!(memory.terminal(), output);
        assert_eq!(memory.file(&path), output);
        assert_eq!(
            memory.file(ACTIVITY),
            format!(
                "2026-10-03 12:00:00 {subject} started: {relative}, on claude · opus · high\n2026-10-03 12:00:00 {subject} ended: ready\n"
            )
        );
        assert_eq!(memory.0.lock().unwrap().files.len(), 3);
    }
}

#[test]
fn held_output_keeps_streams_and_order_through_configuration_release_and_start() {
    let listed = listed();
    for quiet in [false, true] {
        let memory = Scripted::default();
        let mut record = Record::new(memory.clone());
        record.begin(Begin::PickupRun);
        record.print("before configuration\nsecond line");
        record.eprint("diagnostic");
        assert_eq!(memory.terminal(), "");
        assert_eq!(record.command_log_path(), None);
        record.configured(&config(quiet));
        let held = "thirdshift: 12:00:00 Pickup run starting, 2026-10-03 -0400\nbefore configuration\nsecond line\ndiagnostic\n";
        assert_eq!(memory.terminal(), if quiet { "" } else { held });
        record.show_held();
        record.show_held();
        assert_eq!(memory.terminal(), held);
        record.print("");
        record.eprint("thirdshift: 09:08:07 #21: relayed unchanged");
        record.started(Work::PickupRun(&listed), &harness());
        record.show_held();
        record.print("after start");
        record.ended("done");
        let path = record.command_log_path().unwrap();
        let path = path.to_str().unwrap();
        let expected = format!(
            "{held}\nthirdshift: 09:08:07 #21: relayed unchanged\nthirdshift: 12:00:00 logging this command to {path}\nthirdshift: 12:00:00 sessions run on claude · opus · high\nafter start\n"
        );
        assert_eq!(memory.terminal(), expected);
        assert_eq!(memory.file(path), expected);
        let streams: Vec<_> = memory
            .0
            .lock()
            .unwrap()
            .terminal
            .iter()
            .map(|(stream, _)| *stream)
            .collect();
        assert_eq!(
            streams,
            [
                Stream::Stderr,
                Stream::Stdout,
                Stream::Stderr,
                Stream::Stdout,
                Stream::Stderr,
                Stream::Stderr,
                Stream::Stderr,
                Stream::Stdout
            ]
        );
    }
}

#[test]
fn endings_without_work_reveal_held_output_once_and_create_no_logs() {
    let issue = issue();
    for begin in [
        None,
        Some(Begin::Run(&issue)),
        Some(Begin::ArchitectRun),
        Some(Begin::PickupRun),
    ] {
        let memory = Scripted::default();
        let mut record = Record::new(memory.clone());
        if let Some(begin) = begin {
            record.begin(begin);
        }
        record.configured(&config(true));
        record.eprint("failed before work");
        record.print("detail");
        record.ended("failed");
        let expected = memory.terminal();
        assert!(expected.ends_with("failed before work\ndetail\n"));
        record.ended("failed again");
        record.show_held();
        assert_eq!(memory.terminal(), expected);
        assert_eq!(record.command_log_path(), None);
        assert!(memory.0.lock().unwrap().files.is_empty());
    }
}

#[test]
fn a_child_inherits_its_parent_stamp_and_relays_output_without_a_beginning_or_logs() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    let issue = issue();
    let listed = listed();
    let repo = issue.repo();
    record.begin(Begin::ChildRun(
        "parent-stamp",
        crate::logs::CommandKind::Issue,
    ));
    assert_eq!(record.stamp(), "parent-stamp");
    // Child starts are ignored even before configuration.
    for work in [
        Work::Run(&issue),
        Work::SpecRun(&issue),
        Work::PickupRun(&listed),
        Work::ArchitectRun(&repo),
    ] {
        record.started(work, &harness());
    }
    record.configured(&config(true));
    record.eprint("thirdshift: 09:08:07 implement: session started");
    record.print("child result");
    record.show_held();
    record.ended("ready");
    assert_eq!(
        memory.terminal(),
        "thirdshift: 09:08:07 implement: session started\nchild result\n"
    );
    assert_eq!(record.command_log_path(), None);
    assert!(memory.0.lock().unwrap().files.is_empty());
}

#[test]
fn lazy_stamps_are_owned_stable_and_independent_of_other_recordings() {
    let memory = Scripted::default();
    let mut first = Record::new(memory.clone());
    let mut stamp = first.stamp();
    assert_eq!(stamp, STAMP);
    stamp.clear();
    memory.0.lock().unwrap().now =
        Some(DateTime::parse_from_rfc3339("2026-10-04T13:01:02+05:30").unwrap());
    first.begin(Begin::Run(&issue()));
    first.configured(&config(false));
    first.started(Work::Run(&issue()), &harness());
    assert_eq!(first.stamp(), STAMP);
    assert_eq!(
        owner::decode(&first.command_log_path().unwrap())
            .unwrap()
            .identity
            .stamp,
        STAMP
    );
    assert!(memory.terminal().starts_with("thirdshift: 13:01:02 starting on https://github.com/acme/widgets/issues/7, 2026-10-04 +0530\n"));
    assert!(
        memory
            .file(ACTIVITY)
            .starts_with("2026-10-04 13:01:02 Run #7 started:")
    );

    let mut second = Record::new(memory.clone());
    assert_eq!(second.stamp(), "20261004T130102+0530");
    second.begin(Begin::ChildRun(
        "ignored-after-lazy-query",
        crate::logs::CommandKind::Issue,
    ));
    assert_eq!(second.stamp(), "20261004T130102+0530");
    assert_eq!(second.command_log_path(), None);
    let mut other_config = config(true);
    other_config.logs_dir = PathBuf::from("/other");
    second.configured(&other_config);
    assert_eq!(
        second.root(&issue().repo()),
        Path::new("/other/acme/widgets")
    );
    assert_eq!(first.root(&issue().repo()), Path::new("/logs/acme/widgets"));
}

#[test]
#[should_panic(
    expected = "the root of a repository's logs is asked for before the User config is loaded"
)]
fn a_root_query_before_configuration_still_refuses() {
    Record::new(Scripted::default()).root(&issue().repo());
}

#[test]
fn output_and_start_without_a_factory_beginning_keep_no_command_log() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.print("setup result");
    record.eprint("diagnostic");
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());
    record.ended("done");
    record.ended("done again");
    assert_eq!(
        memory.terminal(),
        "setup result\ndiagnostic\nthirdshift: 12:00:00 sessions run on claude · opus · high\n"
    );
    assert_eq!(record.command_log_path(), None);
    assert_eq!(record.stamp(), STAMP);
    assert_eq!(
        memory.file(ACTIVITY),
        "2026-10-03 12:00:00 Run #7 started: no Command log, on claude · opus · high\n2026-10-03 12:00:00 Run #7 ended: done\n2026-10-03 12:00:00 Run #7 ended: done again\n"
    );
    assert_eq!(memory.0.lock().unwrap().files.len(), 1);
}

fn skip(memory: &Scripted, pass: Pass, reason: &str) {
    let mut record = Record::new(memory.clone());
    record.begin(match pass {
        Pass::Pickup => Begin::PickupRun,
        Pass::Architect => Begin::ArchitectRun,
        Pass::Security => Begin::SecurityRun,
        Pass::Review => Begin::ReviewRun { pass: true },
        Pass::Fix => Begin::FixRun { pass: true },
        Pass::Triage => Begin::TriageRun { pass: true },
        Pass::Release => Begin::ReleaseRun { pass: true },
    });
    record.configured(&config(true));
    record.eprint(reason);
    let before = memory.terminal();
    record.skipped(pass, &issue().repo(), reason);
    assert_eq!(memory.terminal(), before);
    assert_eq!(record.command_log_path(), None);
}

#[test]
fn separate_recordings_suppress_skips_from_shared_history_until_their_kind_changes() {
    let memory = Scripted::default();
    skip(&memory, Pass::Pickup, "idle");
    skip(&memory, Pass::Architect, "a plan is open");
    skip(&memory, Pass::Pickup, "idle");
    // A Run's lines do not reset the Pickup run's skip.
    let mut run = Record::new(memory.clone());
    run.begin(Begin::Run(&issue()));
    run.configured(&config(false));
    run.started(Work::Run(&issue()), &harness());
    run.ended("ready");
    skip(&memory, Pass::Pickup, "idle");
    skip(&memory, Pass::Pickup, "at the Failure limit");
    skip(&memory, Pass::Pickup, "at the Failure limit");
    skip(&memory, Pass::Pickup, "idle");
    let mut pickup = Record::new(memory.clone());
    pickup.begin(Begin::PickupRun);
    pickup.configured(&config(true));
    pickup.started(Work::PickupRun(&listed()), &harness());
    // Even just an intervening start permits the same skip again.
    skip(&memory, Pass::Pickup, "idle");
    pickup.ended("ready");
    skip(&memory, Pass::Pickup, "idle");
    skip(&memory, Pass::Architect, "a plan is open");
    let run_path = run.command_log_path().unwrap();
    let run_path = run_path
        .strip_prefix("/logs/acme/widgets")
        .unwrap()
        .display();
    let pickup_path = pickup.command_log_path().unwrap();
    let pickup_path = pickup_path
        .strip_prefix("/logs/acme/widgets")
        .unwrap()
        .display();
    assert_eq!(
        memory.file(ACTIVITY),
        format!(
            "2026-10-03 12:00:00 Pickup run skipped: idle\n2026-10-03 12:00:00 Architect run skipped: a plan is open\n2026-10-03 12:00:00 Run #7 started: {run_path}, on claude · opus · high\n2026-10-03 12:00:00 Run #7 ended: ready\n2026-10-03 12:00:00 Pickup run skipped: at the Failure limit\n2026-10-03 12:00:00 Pickup run skipped: idle\n2026-10-03 12:00:00 Pickup run #7 started: {pickup_path}, on claude · opus · high\n2026-10-03 12:00:00 Pickup run skipped: idle\n2026-10-03 12:00:00 Pickup run #7 ended: ready\n2026-10-03 12:00:00 Pickup run skipped: idle\n"
        )
    );
}

fn base_ci_skip(memory: &Scripted, repo: &Repo, reason: &str) {
    let mut record = Record::new(memory.clone());
    record.begin(Begin::FixRun { pass: true });
    record.configured(&config(false));
    record.base_ci_skipped(repo, reason);
}

#[test]
fn overlapping_base_ci_skips_name_their_repository_in_shared_output() {
    let memory = Scripted::default();
    let gadgets = Repo {
        owner: "acme".into(),
        name: "gadgets".into(),
    };
    let reason = "CI on main is pending or re-running";
    base_ci_skip(&memory, &issue().repo(), reason);
    base_ci_skip(&memory, &gadgets, reason);
    base_ci_skip(&memory, &issue().repo(), reason);
    let skips: String = memory
        .terminal()
        .lines()
        .filter(|line| line.contains("Base branch CI"))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(
        skips,
        format!(
            "thirdshift: 12:00:00 acme/widgets: Base branch CI step skipped: {reason}\n\
             thirdshift: 12:00:00 acme/gadgets: Base branch CI step skipped: {reason}\n\
             thirdshift: 12:00:00 acme/widgets: Base branch CI step skipped: {reason}\n"
        )
    );
    let line = format!("2026-10-03 12:00:00 Base branch CI step skipped: {reason}\n");
    assert_eq!(memory.file(ACTIVITY), line);
    assert_eq!(memory.file("/logs/acme/gadgets/activity.log"), line);
}

#[test]
fn skip_history_uses_the_last_64_kib_and_discards_a_cut_first_line() {
    let line = "2026-10-03 12:00:00 Pickup run skipped: idle\n";
    // At exactly 64 KiB the first line is whole. With one extra byte it
    // looks valid in the tail but belongs to a line cut at the beginning.
    for prefix in ["", "x"] {
        let memory = Scripted::default();
        let seed = format!("{prefix}{line}{}\n", "x".repeat(64 * 1024 - line.len() - 1));
        memory
            .0
            .lock()
            .unwrap()
            .files
            .insert(PathBuf::from(ACTIVITY), seed.clone());
        skip(&memory, Pass::Pickup, "idle");
        let expected = if prefix.is_empty() {
            seed
        } else {
            format!("{seed}{line}")
        };
        assert_eq!(memory.file(ACTIVITY), expected);
        skip(&memory, Pass::Pickup, "idle");
        assert_eq!(memory.file(ACTIVITY), expected);
    }
    let memory = Scripted::default();
    let seed = "Pickup run skipped: idle\n2026-10-03 12:00:00 Pickup runner skipped: idle\n2026-10-03 12:00:00 Architect run skipped: idle\n";
    memory
        .0
        .lock()
        .unwrap()
        .files
        .insert(PathBuf::from(ACTIVITY), seed.into());
    skip(&memory, Pass::Pickup, "idle");
    assert_eq!(memory.file(ACTIVITY), format!("{seed}{line}"));
}

#[test]
fn command_creation_failure_warns_once_and_never_adopts_an_existing_path() {
    for existing in [false, true] {
        let memory = Scripted::default();
        {
            let mut files = memory.0.lock().unwrap();
            files.command_open_fails = true;
            if existing {
                files.existing_on_open_failure = Some(PathBuf::new());
            }
        }
        let mut record = Record::new(memory.clone());
        record.begin(Begin::Run(&issue()));
        record.configured(&config(false));
        record.started(Work::Run(&issue()), &harness());
        assert_eq!(record.command_log_path(), None);
        assert!(
            record
                .captured_owner()
                .unwrap_err()
                .contains("Command open failed")
        );
        // File writes stay disabled even if the underlying problem clears.
        memory.0.lock().unwrap().command_open_fails = false;
        record.eprint("carried on");
        record.print("result");
        record.started(Work::Run(&issue()), &harness());
        record.ended("ready");
        assert_eq!(
            memory
                .terminal()
                .matches("warning: could not keep the Command log:")
                .count(),
            1
        );
        assert!(
            memory
                .terminal()
                .contains("warning: could not keep the Command log: Command open failed")
        );
        assert!(!memory.terminal().contains("logging this command to"));
        assert!(memory.terminal().ends_with("carried on\nresult\n"));
        if existing {
            let path = memory
                .0
                .lock()
                .unwrap()
                .existing_on_open_failure
                .clone()
                .unwrap();
            assert_eq!(memory.file(&path), "previous content\n");
            assert_eq!(record.record_path(), None);
        }
        let named = "no Command log";
        assert_eq!(
            memory.file(ACTIVITY),
            format!(
                "2026-10-03 12:00:00 Run #7 started: {named}, on claude · opus · high\n2026-10-03 12:00:00 Run #7 ended: ready\n"
            )
        );
    }
}

#[test]
fn acquisition_failure_does_not_publish_a_record_claiming_the_existing_log() {
    let memory = Scripted::default();
    {
        let mut files = memory.0.lock().unwrap();
        files.command_open_fails = true;
        files.existing_on_open_failure = Some(PathBuf::new());
    }
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());

    let occupied = memory
        .0
        .lock()
        .unwrap()
        .existing_on_open_failure
        .clone()
        .unwrap();
    assert_eq!(memory.file(&occupied), "previous content\n");
    assert_eq!(record.command_log_path(), None);

    if let Some(path) = record.record_path() {
        // status::Command::new uses this exact reconstruction for the log
        // returned by status/show and selected by logs.
        assert_ne!(
            owner::record_log(&path),
            occupied,
            "a persisted record claims a Command log that was never acquired"
        );
    }
}

#[test]
fn a_failure_writing_held_lines_retains_the_partial_command_log_path() {
    let memory = Scripted::default();
    memory.0.lock().unwrap().command_bytes_left = Some(3);
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.eprint("held detail");
    record.started(Work::Run(&issue()), &harness());
    record.eprint("after failure");
    record.ended("done");
    let path = record.command_log_path().unwrap();
    assert_eq!(memory.file(&path), "thi");
    let owner = record.captured_owner().unwrap();
    assert_eq!(owner.log_path(), Some(path.as_path()));
    assert_ne!(
        owner.session_path(Path::new("/logs"), "7", "implement"),
        Path::new("/logs/7-20261003T120000-0400-implement.jsonl")
    );
    assert_eq!(
        memory
            .terminal()
            .matches("warning: could not keep the Command log:")
            .count(),
        1
    );
    assert!(memory.terminal().contains(&format!(
        "warning: could not keep the Command log: could not write {}: Command write failed\n",
        path.display()
    )));
    assert!(memory.file(ACTIVITY).contains(&format!(
        "Run #7 started: {},",
        path.strip_prefix("/logs/acme/widgets").unwrap().display()
    )));
    assert!(memory.file(ACTIVITY).ends_with("Run #7 ended: done\n"));
}

#[test]
fn an_activity_warning_can_fail_the_command_append_without_recursion_and_each_warns_once() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    record.started(Work::Run(&issue()), &harness());
    let path = record.command_log_path().unwrap();
    let command_before = memory.file(&path);
    {
        let mut faults = memory.0.lock().unwrap();
        faults.command_bytes_left = Some(0);
        faults.activity_write_fails = true;
    }
    record.ended("failed");
    record.ended("failed again");
    record.eprint("carried on");
    let warning = format!(
        "thirdshift: 12:00:00 warning: could not keep the Activity log: Activity write failed\nthirdshift: 12:00:00 warning: could not keep the Command log: could not write {}: Command write failed\ncarried on\n",
        path.display()
    );
    assert!(memory.terminal().ends_with(&warning));
    assert_eq!(memory.terminal().matches("warning:").count(), 2);
    assert_eq!(memory.file(&path), command_before);
    assert_eq!(record.command_log_path(), Some(path.clone()));
    {
        let mut faults = memory.0.lock().unwrap();
        faults.command_bytes_left = None;
        faults.activity_write_fails = false;
    }
    record.ended("recovered");
    record.print("result");
    assert_eq!(memory.file(&path), command_before);
    assert_eq!(
        memory.file(ACTIVITY),
        format!(
            "2026-10-03 12:00:00 Run #7 started: {}, on claude · opus · high\n2026-10-03 12:00:00 Run #7 ended: recovered\n",
            path.strip_prefix("/logs/acme/widgets").unwrap().display()
        )
    );
    assert_eq!(memory.terminal().matches("warning:").count(), 2);
}

#[test]
fn activity_read_and_append_warnings_reveal_quiet_output_and_reset_in_fresh_instances() {
    for read_failure in [false, true] {
        let memory = Scripted::default();
        for (begin, pass, kind) in [
            (Begin::PickupRun, Pass::Pickup, "Pickup run"),
            (Begin::ArchitectRun, Pass::Architect, "Architect run"),
        ] {
            {
                let mut faults = memory.0.lock().unwrap();
                faults.activity_read_fails = read_failure;
                faults.activity_write_fails = !read_failure;
            }
            let before = memory.terminal();
            let mut record = Record::new(memory.clone());
            record.begin(begin);
            record.configured(&config(true));
            record.print("held stdout");
            record.eprint("held stderr");
            assert_eq!(memory.terminal(), before);
            record.skipped(pass, &issue().repo(), "idle");
            record.skipped(pass, &issue().repo(), "idle");
            let error = if read_failure {
                "Activity read failed"
            } else {
                "Activity write failed"
            };
            let expected = format!(
                "{before}thirdshift: 12:00:00 {kind} starting, 2026-10-03 -0400\nheld stdout\nheld stderr\nthirdshift: 12:00:00 warning: could not keep the Activity log: {error}\n"
            );
            assert_eq!(memory.terminal(), expected);
            {
                let mut faults = memory.0.lock().unwrap();
                faults.activity_read_fails = false;
                faults.activity_write_fails = false;
            }
            record.skipped(pass, &issue().repo(), "idle");
            record.print("after warning");
            assert!(
                memory
                    .file(ACTIVITY)
                    .ends_with(&format!("{kind} skipped: idle\n"))
            );
            assert!(memory.terminal().ends_with("after warning\n"));
            assert_eq!(record.command_log_path(), None);
        }
        assert_eq!(
            memory
                .terminal()
                .matches("warning: could not keep the Activity log:")
                .count(),
            2
        );
        assert_eq!(
            memory
                .terminal()
                .matches("warning: could not keep the Command log:")
                .count(),
            0
        );
    }
}

#[test]
fn terminal_failures_are_ignored_with_creation_append_and_activity_failure_combinations() {
    for terminal_failure in [false, true] {
        for activity_failure in [false, true] {
            for command_failure in ["none", "open", "held", "append"] {
                let memory = Scripted::default();
                {
                    let mut faults = memory.0.lock().unwrap();
                    faults.terminal_fails = terminal_failure;
                    faults.activity_write_fails = activity_failure;
                    faults.command_open_fails = command_failure == "open";
                    if command_failure == "held" {
                        faults.command_bytes_left = Some(3);
                    }
                }
                let mut record = Record::new(memory.clone());
                record.begin(Begin::Run(&issue()));
                record.configured(&config(false));
                record.started(Work::Run(&issue()), &harness());
                let path = record.command_log_path();
                let created = path.as_ref().map(|path| memory.file(path));
                if command_failure == "append" {
                    memory.0.lock().unwrap().command_bytes_left = Some(0);
                }
                record.eprint("ordinary output");
                record.ended("done");
                let output = memory.terminal();
                assert_eq!(
                    output
                        .matches("warning: could not keep the Command log:")
                        .count(),
                    usize::from(!terminal_failure && command_failure != "none")
                );
                assert_eq!(
                    output
                        .matches("warning: could not keep the Activity log:")
                        .count(),
                    usize::from(!terminal_failure && activity_failure)
                );
                assert_eq!(record.command_log_path(), path);
                if command_failure == "open" {
                    assert!(path.is_none());
                } else if command_failure != "none" {
                    assert_eq!(Some(memory.file(path.as_ref().unwrap())), created);
                } else {
                    let bytes = memory.file(path.as_ref().unwrap());
                    assert!(bytes.starts_with("thirdshift: 12:00:00 starting on https://github.com/acme/widgets/issues/7, 2026-10-03 -0400\n"));
                    assert!(bytes.ends_with("ordinary output\n"));
                    assert_eq!(
                        bytes.matches("warning:").count(),
                        usize::from(activity_failure)
                    );
                }
                if activity_failure {
                    assert_eq!(memory.file(ACTIVITY), "");
                } else {
                    assert!(memory.file(ACTIVITY).ends_with("Run #7 ended: done\n"));
                }
                if terminal_failure {
                    assert_eq!(output, "");
                    memory.0.lock().unwrap().terminal_fails = false;
                    record.ended("still done");
                    record.eprint("terminal reopened");
                    assert_eq!(memory.terminal(), "terminal reopened\n");
                }
            }
        }
    }
}

#[test]
fn concurrent_output_and_start_have_the_same_terminal_and_command_log_order() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::PickupRun);
    record.configured(&config(true));
    let record = Arc::new(Mutex::new(record));
    let ready = std::sync::Barrier::new(3);
    std::thread::scope(|threads| {
        for worker in 0..2 {
            let record = record.clone();
            let ready = &ready;
            threads.spawn(move || {
                ready.wait();
                for number in 0..16 {
                    let line = format!("worker {worker} line {number}");
                    let mut record = record.lock().unwrap();
                    if worker == 0 {
                        record.print(&line);
                    } else {
                        record.eprint(&line);
                    }
                }
            });
        }
        threads.spawn(|| {
            ready.wait();
            record
                .lock()
                .unwrap()
                .started(Work::PickupRun(&listed()), &harness());
        });
    });
    record.lock().unwrap().ended("done");
    let output = memory.terminal();
    let path = record.lock().unwrap().command_log_path().unwrap();
    assert_eq!(memory.file(&path), output);
    assert_eq!(output.lines().count(), 35);
    assert!(output.contains(&format!("thirdshift: 12:00:00 logging this command to {}\nthirdshift: 12:00:00 sessions run on claude · opus · high\n", path.display())));
    for worker in 0..2 {
        for number in 0..16 {
            let line = format!("worker {worker} line {number}");
            assert_eq!(output.lines().filter(|found| *found == line).count(), 1);
        }
    }
}

#[test]
fn a_pass_can_reveal_output_before_configuration_when_loading_it_fails() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::ArchitectRun);
    record.eprint("checking User config");
    assert_eq!(memory.terminal(), "");
    record.show_held();
    record.eprint("invalid User config");
    record.show_held();
    record.ended("failed");
    assert_eq!(
        memory.terminal(),
        "thirdshift: 12:00:00 Architect run starting, 2026-10-03 -0400\nchecking User config\ninvalid User config\n"
    );
    assert_eq!(record.command_log_path(), None);
    assert!(memory.0.lock().unwrap().files.is_empty());
}

fn command_tree(memory: &Scripted) -> serde_json::Value {
    let memory = memory.0.lock().unwrap();
    let (_, record) = memory
        .files
        .iter()
        .find(|(path, _)| path.to_string_lossy().ends_with(".command.json"))
        .unwrap();
    serde_json::from_str(record).unwrap()
}

#[test]
fn a_pickup_or_security_run_enters_a_stage_naming_what_it_dispatched_and_when() {
    let ready = listed();
    let repo = ready.issue.repo();
    let dispatched = IssueUrl::parse("https://github.com/acme/widgets/issues/8").unwrap();
    for (begin, work, before, spec, expected) in [
        (
            Begin::PickupRun,
            Work::PickupRun(&ready),
            None,
            false,
            "dispatched Run",
        ),
        (
            Begin::PickupRun,
            Work::PickupRun(&ready),
            None,
            true,
            "dispatched Spec run",
        ),
        (
            Begin::SecurityRun,
            Work::SecurityRun(&repo),
            Some(StageName::SecurityFixPublishing),
            false,
            "dispatched Run",
        ),
        (
            Begin::SecurityRun,
            Work::SecurityRun(&repo),
            Some(StageName::SecurityFixPublishing),
            true,
            "dispatched Spec run",
        ),
    ] {
        let memory = Scripted::default();
        let mut record = Record::new(memory.clone());
        record.begin(begin);
        record.configured(&config(true));
        record.started(work, &harness());
        if let Some(stage) = before {
            record.stage(stage, None);
        }
        let undispatched = command_tree(&memory)["stages"].clone();
        assert_eq!(
            undispatched.as_array().unwrap().len(),
            usize::from(before.is_some())
        );
        memory.0.lock().unwrap().now =
            Some(DateTime::parse_from_rfc3339("2026-10-03T13:30:00-04:00").unwrap());
        let child = if spec {
            Work::SpecRun(&dispatched)
        } else {
            Work::Run(&dispatched)
        };
        record.dispatching(child, &harness(), &[]);
        // The dispatched Command's own stages are its own, not the pass's.
        memory.0.lock().unwrap().now =
            Some(DateTime::parse_from_rfc3339("2026-10-03T13:31:00-04:00").unwrap());
        record.started(child, &harness());
        record.stage(StageName::PullRequest, None);
        let tree = command_tree(&memory);
        let stages = tree["stages"].as_array().unwrap();
        assert_eq!(stages.len(), usize::from(before.is_some()) + 1, "{tree:#}");
        assert_eq!(stages.last().unwrap()["name"], expected);
        assert_eq!(
            stages.last().unwrap()["began_at"],
            "2026-10-03T13:30:00-04:00"
        );
        let child_stages: Vec<_> = tree["dispatched"][0]["stages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|stage| stage["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            child_stages,
            [if spec { "Tickets" } else { "implement" }, "pull request"]
        );
    }
}

#[test]
fn a_dispatch_found_to_be_a_spec_by_its_launch_checks_renames_the_pass_stage() {
    let ready = listed();
    let dispatched = IssueUrl::parse("https://github.com/acme/widgets/issues/8").unwrap();
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::PickupRun);
    record.configured(&config(true));
    record.started(Work::PickupRun(&ready), &harness());
    record.dispatching(Work::Run(&dispatched), &harness(), &[]);
    record.started(Work::SpecRun(&dispatched), &harness());
    let tree = command_tree(&memory);
    assert_eq!(tree["stages"][0]["name"], "dispatched Spec run");
    assert_eq!(tree["dispatched"][0]["kind"], "Spec run");
}

#[test]
fn an_architect_run_keeps_its_own_stage_while_its_plan_is_dispatched() {
    let repo = issue().repo();
    let plan = IssueUrl::parse("https://github.com/acme/widgets/issues/8").unwrap();
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::ArchitectRun);
    record.configured(&config(true));
    record.started(Work::ArchitectRun(&repo), &harness());
    record.dispatching(Work::Run(&plan), &harness(), &[]);
    record.started(Work::Run(&plan), &harness());
    let tree = command_tree(&memory);
    let stages: Vec<_> = tree["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| stage["name"].as_str().unwrap())
        .collect();
    assert_eq!(stages, ["Architecture review"]);
}

#[test]
fn a_pickup_run_records_the_title_its_ready_issue_was_listed_with() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::PickupRun);
    record.configured(&config(true));
    record.started(Work::PickupRun(&listed()), &harness());
    let issue = command_tree(&memory)["issue"].clone();
    assert_eq!(issue["number"], 7);
    assert_eq!(issue["title"], "Make widgets");
}

#[test]
fn older_command_records_without_release_url_read_and_omit_when_absent() {
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    let issue = issue();
    record.begin(Begin::Run(&issue));
    record.configured(&config(true));
    record.started(Work::Run(&issue), &harness());
    let mut legacy = command_tree(&memory);
    legacy.as_object_mut().unwrap().remove("release_url");
    let parsed: CommandRecord = serde_json::from_value(legacy).unwrap();
    assert_eq!(parsed.release_url, None);
    let serialized = serde_json::to_value(&parsed).unwrap();
    assert!(serialized.get("release_url").is_none(), "{serialized}");
}

#[test]
fn listing_disagreement_logs_once_per_repo_label_and_keeps_idle_pass_skip_history() {
    let memory = Scripted::default();
    let repo = issue().repo();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::PickupRun);
    record.configured(&config(true));

    let msg_ready =
        "GitHub ready-for-agent listing disagreement: REST omitted #2814 (found via GraphQL)";
    record.listing_disagreement(&repo, crate::labels::READY_FOR_AGENT, msg_ready);
    // Repeated lookup for the same (repo, label) in the same Pass is deduplicated.
    record.listing_disagreement(&repo, crate::labels::READY_FOR_AGENT, msg_ready);
    // Distinct label in the same Pass still logs.
    let msg_triage =
        "GitHub needs-triage listing disagreement: REST omitted #9 (found via GraphQL)";
    record.listing_disagreement(&repo, crate::labels::NEEDS_TRIAGE, msg_triage);
    record.skipped(Pass::Pickup, &repo, "no Ready issue on acme/widgets");

    // Held quiet skip leaves terminal empty, while activity.log receives one line per unique disagreement.
    assert!(memory.terminal().is_empty(), "{:?}", memory.terminal());
    let activity = memory.file(ACTIVITY);
    assert_eq!(activity.matches(msg_ready).count(), 1, "{activity}");
    assert_eq!(activity.matches(msg_triage).count(), 1, "{activity}");
    assert!(
        activity.contains("Pickup run skipped: no Ready issue on acme/widgets"),
        "{activity}"
    );
    assert_eq!(
        activity::last_of(&activity, Kind::Pass(Pass::Pickup)).map(|(_, line)| line),
        Some("Pickup run skipped: no Ready issue on acme/widgets")
    );

    // Across subsequent idle Passes, unchanged disagreements deduplicate in
    // activity.log (ADR-0011) while still printing once per Pass when non-quiet,
    // and changed disagreements are appended.
    let mut second_pass = Record::new(memory.clone());
    second_pass.begin(Begin::PickupRun);
    second_pass.configured(&config(false));
    second_pass.listing_disagreement(&repo, crate::labels::READY_FOR_AGENT, msg_ready);
    second_pass.skipped(Pass::Pickup, &repo, "no Ready issue on acme/widgets");
    let msg_changed = "GitHub ready-for-agent listing disagreement: REST omitted #2814 and #2815 (found via GraphQL)";
    let mut third_pass = Record::new(memory.clone());
    third_pass.begin(Begin::PickupRun);
    third_pass.configured(&config(false));
    third_pass.listing_disagreement(&repo, crate::labels::READY_FOR_AGENT, msg_changed);
    third_pass.skipped(Pass::Pickup, &repo, "no Ready issue on acme/widgets");

    let activity = memory.file(ACTIVITY);
    assert_eq!(activity.matches(msg_ready).count(), 1, "{activity}");
    assert_eq!(activity.matches(msg_changed).count(), 1, "{activity}");
    assert_eq!(
        activity
            .matches("Pickup run skipped: no Ready issue on acme/widgets")
            .count(),
        1,
        "{activity}"
    );
}

#[test]
fn conflicted_architect_idea_logs_once_per_change_per_idea() {
    let memory = Scripted::default();
    let repo = issue().repo();
    let line = "Architect idea #5 \"Issue 5\" is labelled needs-triage and ready-for-human, \
                so it is not waiting for triage: https://github.com/acme/widgets/issues/5";

    for _ in 0..2 {
        let mut record = Record::new(memory.clone());
        record.begin(Begin::ArchitectRun);
        record.configured(&config(false));
        record.conflicted_architect_idea(&repo, 5, line);
    }
    let changed = "Architect idea #5 \"Issue 5\" is labelled needs-triage and wontfix, \
                   so it is not waiting for triage: https://github.com/acme/widgets/issues/5";
    let other = "Architect idea #6 \"Issue 6\" is labelled needs-triage and ready-for-human, \
                 so it is not waiting for triage: https://github.com/acme/widgets/issues/6";
    let mut record = Record::new(memory.clone());
    record.begin(Begin::ArchitectRun);
    record.configured(&config(false));
    record.conflicted_architect_idea(&repo, 5, changed);
    record.conflicted_architect_idea(&repo, 6, other);

    let activity = memory.file(ACTIVITY);
    assert_eq!(activity.matches(line).count(), 1, "{activity}");
    assert_eq!(activity.matches(changed).count(), 1, "{activity}");
    assert_eq!(activity.matches(other).count(), 1, "{activity}");
}

#[test]
fn a_failure_limit_skip_is_kept_per_kind_refreshed_and_cleared_below_the_limit() {
    use crate::logs::failure_limit::FailureCount;
    let memory = Scripted::default();
    let mut record = Record::new(memory.clone());
    record.begin(Begin::Run(&issue()));
    record.configured(&config(false));
    let repo = issue().repo();
    let gate = |count| FailureCount {
        count,
        limit: std::num::NonZeroUsize::new(2).unwrap(),
    };
    let pickup = "/logs/acme/widgets/pickup.failure-limit";
    let triage = "/logs/acme/widgets/triage.failure-limit";

    record.failure_count(Pass::Pickup, &repo, gate(2));
    record.failure_count(Pass::Triage, &repo, gate(3));
    let first: serde_json::Value = serde_json::from_str(&memory.file(pickup)).unwrap();
    assert_eq!(first["count"], 2);
    assert_eq!(first["limit"], 2);
    assert_eq!(first["last_seen_at"], "2026-10-03T12:00:00-04:00");

    memory.advance(60, 60);
    record.failure_count(Pass::Pickup, &repo, gate(2));
    let refreshed: serde_json::Value = serde_json::from_str(&memory.file(pickup)).unwrap();
    assert_eq!(refreshed["last_seen_at"], "2026-10-03T12:01:00-04:00");

    record.failure_count(Pass::Pickup, &repo, gate(1));
    let files = &memory.0.lock().unwrap().files;
    assert!(!files.contains_key(Path::new(pickup)), "{files:?}");
    assert!(files.contains_key(Path::new(triage)), "{files:?}");
}
