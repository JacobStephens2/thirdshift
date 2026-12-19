use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local};
use serde_json::{Value, json};

use super::super::{Read, generated, rows::WireDocument};
use super::{DisplayRow, DisplaySection, Inbox};
use crate::config::{UserConfig, console::fleet::Entry};
use crate::logs::{github, reading::Snapshot};

const PULL: &str = "https://github.com/acme/widgets/pull/18";
const FINISH: &str = "2026-10-19T11:25:00-04:00";

struct Fixture {
    _home: tempfile::TempDir,
    config: UserConfig,
    read: Read,
    session: PathBuf,
}

fn fixture() -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let mut config = UserConfig::parse("", &home.path().join("config.toml"), home.path()).unwrap();
    config.logs_dir = home.path().join("logs");
    let folder = config.logs_dir.join("acme/widgets/commands/issue");
    fs::create_dir_all(&folder).unwrap();
    let now = DateTime::parse_from_rfc3339("2026-10-19T12:00:00-04:00")
        .unwrap()
        .with_timezone(&Local);
    let record = |number, kind, name, started, ended, outcome| {
        json!({
            "version": 1, "kind": kind, "name": name, "repository": "acme/widgets",
            "issue": {"number": number, "url": format!("https://github.com/acme/widgets/issues/{number}"), "title": "Recorded issue"},
            "hostname": "fixture", "process_id": 0, "process_start": "gone",
            "harness": "codex", "started_at": started, "ended_at": ended, "stages": [],
            "outcome": outcome
        })
    };
    let session = folder.join("8-fixture-implement.logs.jsonl");
    fs::write(&session, "{}\n").unwrap();
    let mut dispatched = record(
        8,
        "Spec run",
        "spec-8",
        "2026-10-19T11:05:00-04:00",
        Some(FINISH),
        Some("ready for review"),
    );
    dispatched["pull_request"] = json!(PULL);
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
        Some("2026-10-19T11:30:00-04:00"),
        Some("picked up"),
    );
    outer["dispatched"] = json!([dispatched]);
    fs::write(folder.join("7-fixture.command.json"), outer.to_string()).unwrap();
    fs::write(folder.join("7-fixture.log"), "dispatch\n").unwrap();
    let mut failed = record(
        7,
        "Run",
        "earlier-run",
        "2026-10-19T10:00:00-04:00",
        Some("2026-10-19T10:30:00-04:00"),
        Some("failed"),
    );
    failed["cause"] = json!("Earlier checks failed");
    fs::write(folder.join("7-earlier.command.json"), failed.to_string()).unwrap();
    let failed = record(
        11,
        "Run",
        "failed-run",
        "2026-10-19T11:05:00-04:00",
        Some(FINISH),
        Some("failed"),
    );
    fs::write(folder.join("11-failed.command.json"), failed.to_string()).unwrap();
    let pid = std::process::id();
    let start = crate::logs::process_identity::start(pid).unwrap();
    for (number, started) in [
        (12, "2026-10-19T11:30:00-04:00"),
        (13, "2026-10-19T11:40:00-04:00"),
    ] {
        let mut landing = record(number, "Run", "landing-run", started, None, None);
        landing["process_id"] = json!(pid);
        landing["process_start"] = json!(start);
        landing["stages"] = json!([{"name": "CI watch", "began_at": started}]);
        fs::write(
            folder.join(format!("{number}-landing.command.json")),
            landing.to_string(),
        )
        .unwrap();
    }
    fs::write(
        config.logs_dir.join("github-inbox.json"),
        json!({"version": 1, "subjects": {(PULL): {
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
        generated: generated_rows(&config.logs_dir),
    };
    Fixture {
        _home: home,
        config,
        read,
        session,
    }
}

/// The rows no Command backs, as their producers hand them over: two held
/// reservations, an open Steward question, one already dismissed and a
/// steward that has missed its ticks.
fn generated_rows(logs: &Path) -> Vec<generated::Row> {
    let folder = logs.join("_machine");
    fs::create_dir_all(&folder).unwrap();
    let mut rows: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|reference| {
            generated::Row::reservation(
                format!("reservation:{reference}"),
                "2026-10-17T11:00:00-04:00".into(),
                generated::Reservation {
                    repository: "acme/widgets".into(),
                    observation: serde_json::from_value(json!({
                        "reference": reference, "sha": "0123456789abcdef0123456789abcdef01234567",
                        "owner": {"host": "west", "started": "2026-10-17T11:00:00-04:00"}
                    }))
                    .unwrap(),
                    release_command: "git push origin :reservation".into(),
                    blocking: "Pickup run".into(),
                    owner_description: "Held".into(),
                },
                folder.join(format!("reservation-{reference}.json")),
            )
        })
        .collect();
    let question = |id: &str, asked: &str| {
        generated::Row::question(
            format!("steward-question:{id}"),
            asked.into(),
            generated::Question {
                id: id.into(),
                text: format!("{id}?"),
                command: Some(format!("thirdshift dismiss {id}")),
                answer_in: Some("/home/day/open.md".into()),
            },
            folder.join(format!("{id}.json")),
        )
    };
    rows.push(question("pause-crons", "2026-10-19T09:00:00-04:00"));
    fs::write(
        folder.join("retire-droplet.dismiss.json"),
        json!({"rows": [{"selector": "steward-question:retire-droplet", "kind": "Question",
                         "kinds": ["Question"], "who": "day",
                         "at": "2026-10-19T09:30:00-04:00", "from_console": true}]})
        .to_string(),
    )
    .unwrap();
    rows.push(question("retire-droplet", "2026-10-19T08:30:00-04:00"));
    rows.push(generated::Row::missed_ticks(
        "steward:missed-ticks".into(),
        "2026-10-19T08:00:00-04:00".into(),
        generated::MissedTicks {
            schedule: "0 * * * *".into(),
            last_tick: Some("2026-10-19 08:00:00".into()),
        },
    ));
    rows
}

fn merge(inbox: &mut Inbox, wire: Value, machine: &str, failed: bool) {
    let document = serde_json::from_value::<WireDocument>(wire)
        .unwrap()
        .admit_console(machine)
        .unwrap();
    inbox.merge_remote(
        &document,
        &Entry::link(machine.into(), format!("https://{machine}.example.test")),
        false,
        failed,
    );
}

fn section<'a>(inbox: &'a Inbox, group: &str) -> DisplaySection<'a> {
    inbox
        .display_sections()
        .into_iter()
        .find(|section| section.group == group)
        .unwrap()
}

#[test]
fn fleet_renders_only_a_fresh_lift_observed_by_the_owning_machine() {
    let Fixture { config, read, .. } = fixture();
    let mut inbox = read.inbox(&config).unwrap();
    let recorded = r#"Sign-off hold for "Visual sign-off" (label "needs-sign-off")"#;
    let lifted = r#"Sign-off hold lifted: label "needs-sign-off" removed"#;
    for (machine, age, presence, failed) in [
        ("fresh", 30, Some(false), false),
        ("held", 30, Some(true), false),
        ("old-version", 30, None, false),
        ("expired-label-answer", 360, None, false),
        ("stale-ci-facts", 360, Some(false), false),
        ("unavailable", 30, Some(false), true),
    ] {
        let mut wire = read.json(&config, false).unwrap();
        wire["github_answer_age_seconds"] = json!(age);
        let ready = wire["commands"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|row| row["group"] == "ready for review")
            .unwrap();
        ready["cause"] = json!(recorded);
        if let Some(presence) = presence {
            ready["github_sign_off_hold_label_present"] = json!(presence);
        }
        merge(&mut inbox, wire, machine, failed);
    }

    let ready = section(&inbox, "ready for review");
    let [DisplayRow::PullRequest(_, members)] = ready.rows.as_slice() else {
        panic!("the peer Commands should contribute to one PR heading");
    };
    assert_eq!(members.len(), 7);
    for row in members.iter().filter(|row| !row.machine.is_empty()) {
        assert_eq!(row.cause, recorded);
        assert_eq!(
            row.inbox_cause(),
            if matches!(row.machine.as_str(), "fresh" | "stale-ci-facts") {
                lifted
            } else {
                recorded
            },
            "{}",
            row.machine
        );
    }
}

#[test]
fn local_and_fleet_present_the_owners_evaluated_inbox() {
    let Fixture {
        _home,
        config,
        read,
        session,
    } = fixture();
    let mut inbox = read.inbox(&config).unwrap();
    merge(
        &mut inbox,
        read.json(&config, false).unwrap(),
        "owner",
        true,
    );

    assert_eq!(
        inbox
            .display_sections()
            .iter()
            .map(|section| (section.group, section.title))
            .collect::<Vec<_>>(),
        [
            ("needs you", "Needs you"),
            ("ready for review", "Ready for review"),
            ("landing", "Landing"),
            ("working", "Working"),
            ("done", "Done"),
            ("resolved", "Resolved"),
        ]
    );
    let landing = section(&inbox, "landing");
    assert!(landing.rows.is_empty());
    assert_eq!(
        landing
            .references
            .iter()
            .map(|reference| (
                reference.repository.as_deref().unwrap(),
                reference.text.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            ("acme/widgets", "acme/widgets#13 · Silent · see Needs you"),
            ("acme/widgets", "acme/widgets#12 · Silent · see Needs you"),
            (
                "acme/widgets",
                "[owner] acme/widgets#13 · silent · see Needs you"
            ),
            (
                "acme/widgets",
                "[owner] acme/widgets#12 · silent · see Needs you"
            ),
        ]
    );

    let needs_you = section(&inbox, "needs you");
    let rows = needs_you
        .rows
        .iter()
        .map(DisplayRow::heading)
        .collect::<Vec<_>>();
    assert_eq!(
        rows.iter()
            .map(|row| (
                row.machine.as_str(),
                row.subject.as_str(),
                row.state.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            ("", "acme/widgets#13", "Silent"),
            ("owner", "acme/widgets#13", "Silent"),
            ("", "acme/widgets#12", "Silent"),
            ("owner", "acme/widgets#12", "Silent"),
            ("", "acme/widgets#11", "Failed"),
            ("owner", "acme/widgets#11", "Failed"),
            ("", "Steward question", "Question"),
            ("owner", "Steward question", "Question"),
            ("", "the machine", "Missed ticks"),
            ("owner", "the machine", "Missed ticks"),
            ("", "acme/widgets", "Reservation"),
            ("", "acme/widgets", "Reservation"),
            ("owner", "acme/widgets", "Reservation"),
            ("owner", "acme/widgets", "Reservation"),
        ]
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.state == "Reservation")
            .map(|row| (row.title.as_str(), row.release_command.as_deref()))
            .collect::<Vec<_>>(),
        ["first", "second", "first", "second"]
            .map(|reference| (reference, Some("git push origin :reservation")))
    );
    let resolved = section(&inbox, "resolved");
    let resolved = resolved
        .rows
        .iter()
        .map(DisplayRow::heading)
        .collect::<Vec<_>>();
    // Each row no Command backs reads the same from its typed facts here as
    // from the owner's emitted Document.
    let generated = rows
        .iter()
        .chain(&resolved)
        .filter(|row| row.generated)
        .collect::<Vec<_>>();
    assert_eq!(generated.len(), 10);
    for local in generated.iter().filter(|row| row.machine.is_empty()) {
        let [peer] = generated
            .iter()
            .filter(|row| row.machine == "owner" && row.selector == local.selector)
            .collect::<Vec<_>>()[..]
        else {
            panic!("the owner should list {} once", local.selector);
        };
        let shown = |row: &super::Row| {
            (
                [
                    &row.selector,
                    &row.selector_label,
                    &row.state,
                    &row.subject,
                    &row.title,
                    &row.command_kind,
                    &row.now_line,
                    &row.cause,
                    &row.left,
                    &row.harness,
                ]
                .map(String::clone),
                // Fleet merges measure elapsed time from the real clock.
                row.timing
                    .age
                    .split(|character: char| character.is_ascii_digit())
                    .next()
                    .map(str::to_owned),
                [&row.release_command, &row.proposed_command].map(Option::clone),
                (row.can_dismiss, row.remote_undo, row.remote_stop),
                (row.started_ms, row.occurred_ms, row.order == local.order),
            )
        };
        assert_eq!(shown(local), shown(peer));
        assert_eq!(
            super::super::rows::identity(&format!("owner\0{}", local.id)),
            peer.id,
            "{}",
            local.selector
        );
        for row in [local, peer] {
            assert!(row.peek_url().is_empty() && row.log_url().is_empty());
            assert!(!row.live && !row.remote_stop && row.children.is_empty());
        }
    }
    let shown = |state: &str| {
        generated
            .iter()
            .find(|row| row.state == state)
            .copied()
            .unwrap()
    };
    let question = shown("Question");
    assert_eq!(question.selector, "steward-question:pause-crons");
    assert_eq!(question.title, "pause-crons");
    assert_eq!(question.now_line, "pause-crons?");
    assert_eq!(
        question.proposed_command.as_deref(),
        Some("thirdshift dismiss pause-crons")
    );
    assert_eq!(
        question.cause,
        "Answer it under its heading in /home/day/open.md, or dismiss it."
    );
    assert!(question.can_dismiss && !question.remote_undo);
    let missed = shown("Missed ticks");
    assert_eq!(missed.selector, "steward:missed-ticks");
    assert_eq!(
        missed.now_line,
        "No steward tick has completed since 2026-10-19 08:00:00 · schedule 0 * * * *"
    );
    assert!(missed.timing.age.starts_with("Last tick "));
    assert!(!missed.can_dismiss && !missed.remote_undo, "no Dismissal");
    let reservation = shown("Reservation");
    assert_eq!(reservation.selector, "reservation:first");
    assert_eq!(reservation.now_line, "Pickup run · Held");
    assert!(reservation.timing.age.starts_with("Held for "));
    assert!(reservation.can_dismiss);
    let [local, peer] = resolved.as_slice() else {
        panic!("the dismissed question should be Resolved on both sides");
    };
    for row in [local, peer] {
        assert_eq!(row.selector, "steward-question:retire-droplet");
        assert_eq!(row.state, "Question");
        assert!(!row.can_dismiss && row.remote_undo, "Undo, not Dismiss");
        assert_eq!(
            row.left,
            "dismissed by day from the Console at 2026-10-19T09:30:00-04:00"
        );
    }
    assert_eq!(
        inbox.active_runs, 2,
        "only the live Landing runs are active"
    );

    let ready = section(&inbox, "ready for review");
    let [DisplayRow::PullRequest(pr, members)] = ready.rows.as_slice() else {
        panic!("local and peer Commands should contribute to one PR heading");
    };
    assert_eq!(pr.url, PULL);
    let [local, peer] = members.as_slice() else {
        panic!("the dispatch should be listed once per machine");
    };
    for row in members {
        assert_eq!(row.state, "Ready");
        assert_eq!(row.subject_url.as_deref(), Some(PULL));
        assert_eq!(row.title, "Kept pull request title");
        assert!(row.stale_github && row.can_dismiss);
        assert_eq!(row.pr_checks.as_ref().unwrap().ci().label(), "CI red");
        assert_eq!(
            row.fix_command.as_deref(),
            Some("thirdshift fix https://github.com/acme/widgets/pull/18")
        );
        assert_eq!(row.timing.finish.as_ref().unwrap().datetime, FINISH);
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

    let done = section(&inbox, "done");
    let [outer, peer_outer, failed, peer_failed] = done
        .rows
        .iter()
        .map(DisplayRow::heading)
        .collect::<Vec<_>>()[..]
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

#[test]
fn fleet_dispatch_membership_is_per_machine_and_includes_unplaced_roots() {
    let Fixture {
        _home,
        config,
        read,
        ..
    } = fixture();
    let mut inbox = read.inbox(&config).unwrap();
    let mut wire = read.json(&config, false).unwrap();
    let commands = wire["commands"].as_array_mut().unwrap();
    let dispatch = commands
        .iter()
        .position(|row| row["name"] == "spec-8")
        .unwrap();
    commands
        .iter_mut()
        .find(|row| row["issue"]["number"] == 13)
        .unwrap()["needs_you_kind"] = json!({"silent": null});
    commands[dispatch]["group"] = json!({"ready for review": null});
    merge(&mut inbox, wire.clone(), "older", false);

    wire["commands"][dispatch]["group"] = json!("history");
    merge(&mut inbox, wire.clone(), "archived", false);

    wire["commands"].as_array_mut().unwrap().remove(dispatch);
    merge(&mut inbox, wire, "unlisted", false);

    let ready = section(&inbox, "ready for review");
    let [DisplayRow::PullRequest(_, members)] = ready.rows.as_slice() else {
        panic!("only the local dispatch should be visible at the top level");
    };
    let [local] = members.as_slice() else {
        panic!("the checked object-form and History roots have no display section");
    };
    assert_eq!(local.machine, "");

    let done = section(&inbox, "done");
    let passes = done
        .rows
        .iter()
        .map(DisplayRow::heading)
        .take(4)
        .collect::<Vec<_>>();
    assert_eq!(
        passes
            .iter()
            .map(|row| (row.machine.as_str(), row.children.len()))
            .collect::<Vec<_>>(),
        [("", 0), ("older", 0), ("archived", 0), ("unlisted", 1)]
    );
    assert_eq!(passes[3].children[0].selector, local.selector);
    for pass in passes {
        let progress = pass.ticket_progress.unwrap();
        assert_eq!((progress.complete, progress.total), (1, 2));
    }
    let landing = section(&inbox, "landing");
    assert_eq!(
        landing.references[2].text,
        "[older] acme/widgets#13 · Needs you · see Needs you"
    );
}
