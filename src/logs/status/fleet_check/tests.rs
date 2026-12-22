use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde_json::{Value, json};

use super::super::{Read, generated, rows::Cli};
use super::{StewardRow, StewardRows};
use crate::config::UserConfig;
use crate::logs::{github, reading::Group, reading::Snapshot};

const NOW: &str = "2026-10-19T12:00:00-04:00";

struct Fixture {
    _home: tempfile::TempDir,
    config: UserConfig,
    folder: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let mut config =
            UserConfig::parse("", &home.path().join("config.toml"), home.path()).unwrap();
        config.logs_dir = home.path().join("logs");
        let folder = config.logs_dir.join("acme/widgets/commands/issue");
        fs::create_dir_all(&folder).unwrap();
        Self {
            _home: home,
            config,
            folder,
        }
    }

    fn record(&self, file: &str, record: &Value) -> PathBuf {
        let path = self.folder.join(file);
        fs::write(&path, record.to_string()).unwrap();
        path
    }

    /// One capture at [`NOW`], with `generated` as its rows without a Command.
    fn read(&self, generated: Vec<generated::Row>) -> Read {
        self.read_as(None, generated)
    }

    /// One capture at [`NOW`] of Commands that belong to `account`, or to
    /// this account with `None`.
    fn read_as(&self, account: Option<&str>, generated: Vec<generated::Row>) -> Read {
        let now = DateTime::parse_from_rfc3339(NOW)
            .unwrap()
            .with_timezone(&Local);
        let mut snapshot = Snapshot::load(&self.config.logs_dir, now).unwrap();
        crate::logs::reading::adopt_account(&mut snapshot, &account.map(str::to_owned));
        Read {
            snapshot,
            kept: github::load(&self.config.logs_dir),
            now,
            generated,
        }
    }
}

fn record(
    number: u64,
    name: &str,
    started: &str,
    ended: Option<&str>,
    outcome: Option<&str>,
) -> Value {
    json!({
        "version": 1, "kind": "Run", "name": name, "repository": "acme/widgets",
        "issue": {"number": number, "url": format!("https://github.com/acme/widgets/issues/{number}"), "title": format!("Issue {number}")},
        "hostname": "fixture", "process_id": 0, "process_start": "gone",
        "harness": "codex", "model": null, "effort": null,
        "started_at": started, "ended_at": ended, "stages": [], "session_log": null,
        "outcome": outcome, "cause": outcome.map(|_| "checks failed"),
    })
}

/// A Command this test process keeps live, in its `implement` stage since
/// `began`.
fn live(number: u64, began: &str) -> Value {
    let pid = std::process::id();
    let mut live = record(number, &format!("live-{number}"), began, None, None);
    live["process_id"] = json!(pid);
    live["process_start"] = json!(crate::logs::process_identity::start(pid).unwrap());
    live["stages"] = json!([{"name": "implement", "began_at": began, "session_log": null}]);
    live
}

/// Every kind of row the Fleet check reads, and some it leaves out.
fn inbox(fixture: &Fixture) -> Vec<generated::Row> {
    // Silent for 30 minutes: Needs you while it runs.
    fixture.record(
        "2-silent.command.json",
        &live(2, "2026-10-19T11:30:00-04:00"),
    );
    fixture.record(
        "3-working.command.json",
        &live(3, "2026-10-19T11:58:00-04:00"),
    );
    // Two failures with one cause collapse into a single row.
    for (number, ended) in [
        (4, "2026-10-19T11:10:00-04:00"),
        (5, "2026-10-19T11:20:00-04:00"),
    ] {
        let mut failed = record(
            number,
            &format!("failed-{number}"),
            "2026-10-19T11:00:00-04:00",
            Some(ended),
            Some("failed"),
        );
        failed["resume_command"] = json!(format!(
            "thirdshift https://github.com/acme/widgets/issues/{number}"
        ));
        fixture.record(&format!("{number}-failed.command.json"), &failed);
    }
    fixture.record(
        "6-died.command.json",
        &record(6, "died-6", "2026-10-19T10:00:00-04:00", None, None),
    );
    fs::write(
        fixture.config.logs_dir.join("acme/widgets/activity.log"),
        "2026-10-19 09:00:00 Run #7 started: commands/issue/7-20261019T090000-0400.log, on claude\n\
         2026-10-19 09:30:00 Run #7 ended: failed: legacy boom\n",
    )
    .unwrap();
    generated(&fixture.config.logs_dir)
}

/// A held Reservation, an open Steward question, a dismissed one and a
/// steward that has missed its ticks.
fn generated(logs: &Path) -> Vec<generated::Row> {
    let folder = logs.join("_machine");
    fs::create_dir_all(&folder).unwrap();
    let question = |id: &str| {
        generated::Row::question(
            format!("steward-question:{id}"),
            "2026-10-19T09:00:00-04:00".into(),
            generated::Question {
                id: id.into(),
                text: format!("{id}?"),
                command: None,
                answer_in: None,
            },
            folder.join(format!("{id}.json")),
        )
    };
    fs::write(
        folder.join("answered.dismiss.json"),
        json!({"rows": [{"selector": "steward-question:answered", "kind": "Question",
                         "kinds": ["Question"], "who": "day", "at": "2026-10-19T09:30:00-04:00"}]})
        .to_string(),
    )
    .unwrap();
    vec![
        generated::Row::reservation(
            "reservation:held".into(),
            "2026-10-17T11:00:00-04:00".into(),
            generated::Reservation {
                repository: "acme/widgets".into(),
                observation: serde_json::from_value(json!({
                    "reference": "refs/thirdshift/reservations/9",
                    "sha": "0123456789abcdef0123456789abcdef01234567",
                    "owner": {"host": "west", "started": "2026-10-17T11:00:00-04:00"}
                }))
                .unwrap(),
                release_command: "git push origin :refs/thirdshift/reservations/9".into(),
                blocking: "Pickup run".into(),
                owner_description: "Held".into(),
            },
            folder.join("reservation-held.json"),
        ),
        question("pause-crons"),
        question("answered"),
        generated::Row::missed_ticks(
            "steward:missed-ticks".into(),
            "2026-10-19T08:00:00-04:00".into(),
            generated::MissedTicks {
                schedule: "0 * * * *".into(),
                last_tick: None,
            },
        ),
    ]
}

type Listed = Vec<(String, String)>;

/// The two lists as the Fleet check read them from the checked status
/// document, before its typed read.
fn checked(read: &Read, config: &UserConfig) -> (Listed, Listed) {
    let document = read
        .local_document(config, false)
        .unwrap()
        .check_cli()
        .unwrap();
    let (mut needs_you, mut running) = (Vec::new(), Vec::new());
    for row in &document.commands {
        if matches!(row.command().facts, Cli::MissedTicks(_)) {
            continue;
        }
        let listed = (row.command().selector().to_owned(), row.line());
        if row.metadata.group == Group::NeedsYou {
            needs_you.push(listed.clone());
        }
        if row.command().facts.state() == "live" {
            running.push(listed);
        }
    }
    (needs_you, running)
}

fn listed(rows: &[StewardRow]) -> Listed {
    rows.iter()
        .map(|row| (row.selector.clone(), row.line.clone()))
        .collect()
}

fn row<'a>(rows: &'a StewardRows, selector: &str) -> &'a StewardRow {
    rows.needs_you
        .rows
        .iter()
        .find(|row| row.selector.ends_with(selector))
        .unwrap_or_else(|| panic!("no Needs you row {selector}"))
}

#[test]
fn the_typed_read_lists_what_checked_status_lists_with_the_same_selectors_and_lines() {
    let fixture = Fixture::new();
    let read = fixture.read(inbox(&fixture));
    let rows = read.steward_rows(fixture.config.inbox_days);

    let (needs_you, running) = checked(&read, &fixture.config);
    assert_eq!(listed(&rows.needs_you.rows), needs_you);
    assert_eq!(listed(&rows.running), running);
    assert!(
        read.status(&fixture.config, false)
            .unwrap()
            .commands
            .iter()
            .any(|row| row["selector"] == "steward:missed-ticks"),
        "status lists the due missed ticks the check leaves out"
    );

    let lines: Vec<_> = rows.needs_you.rows.iter().map(|row| &row.line).collect();
    assert_eq!(lines.len(), 6, "{lines:#?}");
    assert!(lines[0].contains("Issue 2 · Silent · codex"), "{lines:#?}");
    // The two failures share one row; the Reservation and the open Steward
    // question follow the Command rows, in their producers' order.
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("· Failed ·"))
            .count(),
        1,
        "{lines:#?}"
    );
    assert!(lines[1].contains("Issue 5 · Failed"), "{lines:#?}");
    assert!(
        !lines.iter().any(|line| line.contains("Issue 4")),
        "{lines:#?}"
    );
    assert!(
        lines[4].starts_with("acme/widgets · Reservation · refs/"),
        "{lines:#?}"
    );
    assert_eq!(lines[5], "Steward question · Question · pause-crons");
    let running: Vec<_> = rows.running.iter().map(|row| &row.line).collect();
    assert_eq!(running.len(), 2, "{running:#?}");
    assert_eq!(rows.running[0].selector, rows.needs_you.rows[0].selector);
    assert!(running[1].contains("Issue 3 · live"), "{running:#?}");

    let failed = row(&rows, "5-failed.command.json::failed-5");
    assert!(failed.failed);
    assert!(failed.facts.own_record);
    assert_eq!(failed.facts.repository.as_deref(), Some("acme/widgets"));
    assert_eq!(
        failed.facts.issue.as_deref(),
        Some("https://github.com/acme/widgets/issues/5")
    );
    assert_eq!(failed.facts.harness.as_deref(), Some("codex"));
    assert_eq!(
        failed.facts.recovery.as_deref(),
        Some("thirdshift https://github.com/acme/widgets/issues/5")
    );
    assert!(row(&rows, "6-died.command.json::died-6").failed);
    assert!(
        !rows.needs_you.rows[0].failed,
        "a Silent Command is no failure"
    );

    let history = row(&rows, "7-20261019T090000-0400.log");
    assert!(
        history.line.starts_with("acme/widgets#7 Ticket run · "),
        "{}",
        history.line
    );
    assert!(history.failed);
    assert!(!history.facts.own_record);
    assert_eq!(history.facts.repository.as_deref(), Some("acme/widgets"));
    assert_eq!(
        history.facts.issue.as_deref(),
        Some("https://github.com/acme/widgets/issues/7")
    );
    assert_eq!(history.facts.harness, None);
    assert_eq!(history.facts.recovery, None);
    let question = row(&rows, "steward-question:pause-crons");
    assert!(!question.facts.own_record && question.facts.repository.is_none());
}

#[test]
fn an_other_account_failure_lists_as_no_record_of_this_account() {
    let fixture = Fixture::new();
    let mut failed = record(
        4,
        "failed-4",
        "2026-10-19T11:00:00-04:00",
        Some("2026-10-19T11:10:00-04:00"),
        Some("failed"),
    );
    failed["resume_command"] = json!("thirdshift https://github.com/acme/widgets/issues/4");
    fixture.record("4-failed.command.json", &failed);
    let own = fixture
        .read(Vec::new())
        .steward_rows(fixture.config.inbox_days);
    let read = fixture.read_as(Some("conductor"), Vec::new());
    let other = read.steward_rows(fixture.config.inbox_days);

    let (needs_you, running) = checked(&read, &fixture.config);
    assert_eq!(listed(&other.needs_you.rows), needs_you);
    assert_eq!(listed(&other.running), running);
    let [own, other] = [&own, &other].map(|rows| row(rows, "4-failed.command.json::failed-4"));
    assert!(own.facts.own_record && own.failed);
    assert!(!other.facts.own_record && other.failed);
    assert!(other.line.contains(" · [conductor] · "), "{}", other.line);
    // The record still gives the rest of the facts.
    assert_eq!(other.facts.repository, own.facts.repository);
    assert_eq!(other.facts.issue, own.facts.issue);
    assert_eq!(other.facts.harness, own.facts.harness);
    assert_eq!(other.facts.recovery, own.facts.recovery);
}

#[test]
fn the_kept_answer_is_the_one_the_inbox_grouped_from() {
    let fixture = Fixture::new();
    fs::write(
        fixture.config.logs_dir.join("github-inbox.json"),
        json!({"version": 1, "subjects": {}}).to_string(),
    )
    .unwrap();
    let mut read = fixture.read(Vec::new());
    read.kept.age = Some(std::time::Duration::from_secs(2 * 60 * 60));
    read.kept.failure = Some("HTTP 401".into());

    let answer = read.steward_rows(7).needs_you.github_answer;
    assert_eq!(answer.age_seconds, Some(2 * 60 * 60));
    assert_eq!(answer.failure.as_deref(), Some("HTTP 401"));
    assert!(answer.stale);
    assert_eq!(
        answer.line().unwrap(),
        "From the GitHub answer kept 2 hr 0 min ago, which is stale. The last GitHub read failed: HTTP 401"
    );
}

#[cfg(unix)]
#[test]
fn a_record_path_status_cannot_encode_still_lists_by_its_encoded_selector() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let fixture = Fixture::new();
    let original = fixture.record(
        "8-fixture.command.json",
        &record(
            8,
            "failed-8",
            "2026-10-19T11:00:00-04:00",
            Some("2026-10-19T11:30:00-04:00"),
            Some("failed"),
        ),
    );
    let path = original.with_file_name(OsStr::from_bytes(b"8-\xff.command.json"));
    fs::rename(original, &path).unwrap();
    let read = fixture.read(Vec::new());
    assert!(
        read.local_document(&fixture.config, false).is_err(),
        "the status document cannot encode the path"
    );

    let rows = read.steward_rows(fixture.config.inbox_days);
    let [row] = rows.needs_you.rows.as_slice() else {
        panic!("one Needs you row: {:?}", rows.needs_you.rows);
    };
    assert!(row.failed);
    assert!(row.line.contains("Issue 8 · Failed"), "{}", row.line);
    let selected = read.snapshot.resolve(&row.selector).unwrap();
    let crate::logs::reading::Observation::Record(command) = selected.observation else {
        panic!("the selector names the record");
    };
    assert_eq!(command.record_path, path);
    assert!(row.selector.ends_with("::failed-8"), "{}", row.selector);
}
