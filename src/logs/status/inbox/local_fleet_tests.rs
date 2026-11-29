use std::fs;
use std::time::Duration;

use chrono::{DateTime, Local};
use serde_json::json;

use super::super::{Read, rows::WireDocument};
use super::DisplayRow;
use crate::config::{UserConfig, console::fleet::Entry};
use crate::logs::{github, reading::Snapshot};

#[test]
fn local_and_fleet_present_the_owners_evaluated_inbox() {
    let home = tempfile::tempdir().unwrap();
    let mut config = UserConfig::parse("", &home.path().join("config.toml"), home.path()).unwrap();
    config.logs_dir = home.path().join("logs");
    let folder = config.logs_dir.join("acme/widgets/commands/issue");
    fs::create_dir_all(&folder).unwrap();
    let now = DateTime::parse_from_rfc3339("2026-10-19T12:00:00-04:00")
        .unwrap()
        .with_timezone(&Local);
    let pull = "https://github.com/acme/widgets/pull/18";
    let record = |number, kind, name, started, ended, outcome| {
        json!({
            "version": 1, "kind": kind, "name": name, "repository": "acme/widgets",
            "issue": {"number": number, "url": format!("https://github.com/acme/widgets/issues/{number}"), "title": "Recorded issue"},
            "hostname": "fixture", "process_id": 0, "process_start": "gone",
            "harness": "codex", "started_at": started, "ended_at": ended, "stages": [],
            "outcome": outcome
        })
    };
    let finish = "2026-10-19T11:25:00-04:00";
    let session = folder.join("8-fixture-implement.logs.jsonl");
    fs::write(&session, "{}\n").unwrap();
    let mut dispatched = record(
        8,
        "Spec run",
        "spec-8",
        "2026-10-19T11:05:00-04:00",
        finish,
        "ready for review",
    );
    dispatched["pull_request"] = json!(pull);
    dispatched["pull_request_title"] = json!("Recorded pull request title");
    dispatched["session_log"] = json!(session);
    dispatched["tickets"] = json!([
        {"issue": {"number": 9, "url": "https://github.com/acme/widgets/issues/9"}, "state": "merged", "blockers": []},
        {"issue": {"number": 10, "url": "https://github.com/acme/widgets/issues/10"}, "state": "waiting", "blockers": []},
    ]);
    let mut outer = record(
        7,
        "Pickup run",
        "pickup-fixture",
        "2026-10-19T11:00:00-04:00",
        "2026-10-19T11:30:00-04:00",
        "picked up",
    );
    outer["dispatched"] = json!([dispatched]);
    fs::write(folder.join("7-fixture.command.json"), outer.to_string()).unwrap();
    fs::write(folder.join("7-fixture.log"), "dispatch\n").unwrap();
    let mut failed = record(
        7,
        "Run",
        "earlier-run",
        "2026-10-19T10:00:00-04:00",
        "2026-10-19T10:30:00-04:00",
        "failed",
    );
    failed["cause"] = json!("Earlier checks failed");
    fs::write(folder.join("7-earlier.command.json"), failed.to_string()).unwrap();
    fs::write(
        config.logs_dir.join("github-inbox.json"),
        json!({"version": 1, "subjects": {(pull): {
            "state": "Open", "ci": "red", "title": "Kept pull request title"
        }}})
        .to_string(),
    )
    .unwrap();
    let mut kept = github::load(&config.logs_dir);
    kept.age = Some(Duration::from_secs(360));
    let read = Read {
        snapshot: Snapshot::load(&config.logs_dir, now).unwrap(),
        kept,
        now,
        reservations: Vec::new(),
    };

    let mut inbox = read.inbox(&config).unwrap();
    let document: WireDocument =
        serde_json::from_value(read.json(&config, false).unwrap()).unwrap();
    let document = document.admit_console("owner").unwrap();
    inbox.merge_remote(
        &document,
        &Entry::link("owner".into(), "https://owner.example.test".into()),
        false,
        true,
    );

    let section = |group| {
        inbox
            .display_sections()
            .into_iter()
            .find(|section| section.group == group)
            .unwrap()
            .rows
    };
    let ready = section("ready for review");
    let [DisplayRow::PullRequest(pr, members)] = ready.as_slice() else {
        panic!("local and peer Commands should contribute to one PR heading");
    };
    assert_eq!(pr.url, pull);
    let [local, peer] = members.as_slice() else {
        panic!("the dispatch should be listed once per machine");
    };
    for row in members {
        assert_eq!(row.state, "Ready");
        assert_eq!(row.subject_url.as_deref(), Some(pull));
        assert_eq!(row.title, "Kept pull request title");
        assert!(row.stale_github && row.can_dismiss);
        assert_eq!(row.pr_checks.as_ref().unwrap().ci().label(), "CI red");
        assert_eq!(
            row.fix_command.as_deref(),
            Some("thirdshift fix https://github.com/acme/widgets/pull/18")
        );
        assert_eq!(row.timing.finish.as_ref().unwrap().datetime, finish);
    }
    assert!(!local.stale && peer.stale);
    assert_ne!(local.id, peer.id);
    assert_eq!(local.selector, peer.selector);
    assert_eq!(local.selector_label, "7-fixture.command.json::spec-8");
    assert_eq!(local.log_growth, "9:3");
    assert!(local.logs_url.starts_with("/logs/command/"));
    assert_eq!(local.sessions, std::slice::from_ref(&session));
    assert!(local.session_url(&session).contains("session="));
    assert!(peer.sessions.is_empty());
    assert_eq!(peer.logs_url, "https://owner.example.test/logs");
    assert!(peer.log_url().contains("machine=owner"));

    let done = section("done");
    let [outer, peer_outer, failed, peer_failed] =
        done.iter().map(DisplayRow::heading).collect::<Vec<_>>()[..]
    else {
        panic!("both machines should preserve the Pass and the earlier failure in order");
    };
    for row in [outer, peer_outer] {
        assert!(
            row.children.is_empty(),
            "the dispatched Spec already has its own row"
        );
        let progress = row.ticket_progress.unwrap();
        assert_eq!((progress.complete, progress.total), (1, 2));
        assert!(
            !row.stale,
            "the failed fetch marks only Ready for review here"
        );
    }
    for row in [failed, peer_failed] {
        assert!(
            row.left
                .starts_with("left needs you: taken up by a later Command")
        );
        assert_eq!(row.cause, "Earlier checks failed");
        assert!(!row.can_dismiss);
    }
}
