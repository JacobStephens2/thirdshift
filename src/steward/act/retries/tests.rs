use super::*;
use chrono::TimeZone;

fn now() -> DateTime<Local> {
    Local.with_ymd_and_hms(2026, 12, 15, 10, 0, 0).unwrap()
}

fn started() -> Result<Attempted<Started>> {
    Ok(Performed(Started::Command {
        version: 1,
        name: "run".into(),
    }))
}

fn restart(fleet: &Path, at: DateTime<Local>, issue: Option<&IssueUrl>, selector: &str) -> Outcome {
    with_attempt(fleet, at, |attempt| {
        Ok(
            match attempt.restart(issue, selector, "thirdshift retry", started)? {
                Performed(_) => Outcome::Done("started".into()),
                Decided(outcome) => outcome,
            },
        )
    })
    .unwrap()
}

fn label(fleet: &Path, at: DateTime<Local>, edit: &Edit<'_>) -> Outcome {
    with_attempt(fleet, at, |attempt| {
        Ok(match attempt.label(edit, "gh issue edit", || Ok(()))? {
            Performed(()) => Outcome::Done("labelled".into()),
            Decided(outcome) => outcome,
        })
    })
    .unwrap()
}

fn ask(fleet: &Path, at: DateTime<Local>, issue: &IssueUrl, command: &str) -> Question {
    let outcome = with_attempt(fleet, at, |attempt| {
        let Decided(outcome) = attempt.restart(Some(issue), "other", command, || {
            panic!("a third retry must not start")
        })?
        else {
            panic!("expected a question");
        };
        Ok(outcome)
    })
    .unwrap();
    let Outcome::Asked(question) = outcome else {
        panic!("{outcome:?}")
    };
    question
}

pub(in crate::steward::act) fn question_after_two_retries(
    failure: &str,
    command: &str,
) -> Question {
    let fleet = tempfile::tempdir().unwrap();
    let issue = issue_reference(failure).unwrap();
    for hours in [2, 1] {
        let outcome = restart(
            fleet.path(),
            now() - TimeDelta::hours(hours),
            Some(&issue),
            "row",
        );
        assert!(matches!(outcome, Outcome::Done(_)), "{outcome:?}");
    }
    ask(fleet.path(), now(), &issue, command)
}

#[test]
fn a_restart_and_a_label_restoration_share_the_issue_limit() {
    let fleet = tempfile::tempdir().unwrap();
    let now = now();
    let issue = issue_reference("Acme/Widgets#12").unwrap();
    let first = restart(fleet.path(), now - TimeDelta::hours(2), Some(&issue), "row");
    assert!(matches!(first, Outcome::Done(_)), "{first:?}");

    let issue = issue_reference("acme/widgets#12").unwrap();
    let edit = Edit::of(&issue, Default::default(), &[], &[READY_FOR_AGENT]);
    let second = label(fleet.path(), now - TimeDelta::hours(1), &edit);
    assert!(matches!(second, Outcome::Done(_)), "{second:?}");

    let question = ask(fleet.path(), now, &issue, "thirdshift rerun");
    assert_eq!(question.id, "retried-acme-widgets-12");
    assert!(question.question.contains("2 times since 2026-12-15 08:00"));
    assert_eq!(question.command.as_deref(), Some("thirdshift rerun"));
}

#[test]
fn distinct_fleet_aliases_do_not_share_retry_questions() {
    use question_after_two_retries as question;
    for (open_machine, machine) in [
        ("east times since backup", "east times since lab"),
        (
            "east. The steward has retried acme/widgets#8 2 times since migration",
            "east",
        ),
    ] {
        let mut backup = question("acme/widgets#7", "thirdshift retry-7");
        identify(&mut backup, Some(open_machine), &[]);

        let mut lab = question("acme/widgets#8", "thirdshift retry-8");
        let expected = peer_retry_id(machine, &lab.id);
        identify(
            &mut lab,
            Some(machine),
            &[OpenRetry {
                id: &backup.id,
                text: &backup.question,
            }],
        );
        assert_eq!(lab.id, expected, "{open_machine} and {machine}");
    }
}

#[test]
fn a_retry_exactly_seven_days_old_expires_and_other_issues_are_independent() {
    let fleet = tempfile::tempdir().unwrap();
    let now = now();
    let issue = issue_reference("acme/widgets#12").unwrap();
    for at in [now - TimeDelta::days(7), now - TimeDelta::hours(2), now] {
        let outcome = restart(fleet.path(), at, Some(&issue), "row");
        assert!(matches!(outcome, Outcome::Done(_)), "{outcome:?}");
    }
    let question = ask(fleet.path(), now, &issue, "thirdshift retry");
    assert!(question.question.contains("2 times since 2026-12-15 08:00"));
    let other = issue_reference("acme/widgets#13").unwrap();
    assert!(matches!(
        restart(fleet.path(), now, Some(&other), "row"),
        Outcome::Done(_)
    ));
}

#[test]
fn only_a_detached_start_spends_a_retry_for_the_exact_issue_free_selector() {
    use crate::logs::start_notice::EarlyOutcome;

    let fleet = tempfile::tempdir().unwrap();
    let now = now();
    let run = |start: fn() -> Result<Attempted<Started>>| {
        with_attempt(fleet.path(), now, |attempt| {
            Ok(
                match attempt.restart(None, "run:A", "thirdshift retry", start)? {
                    Performed(Started::Early {
                        outcome: EarlyOutcome::Skipped { reason },
                        ..
                    }) => Outcome::Skipped(reason),
                    Performed(_) => Outcome::Done("started".into()),
                    Decided(outcome) => outcome,
                },
            )
        })
    };
    let refusal = run(|| Ok(Decided(super::super::refused(None, "no Launch directory")))).unwrap();
    assert!(matches!(refusal, Outcome::Proposed { .. }));
    let error = run(|| anyhow::bail!("start failed")).unwrap_err();
    assert_eq!(error.to_string(), "start failed");
    let skip = run(|| {
        Ok(Performed(Started::Early {
            version: 1,
            outcome: EarlyOutcome::Skipped {
                reason: "already settled".into(),
            },
        }))
    })
    .unwrap();
    assert!(matches!(skip, Outcome::Skipped(_)));
    assert!(matches!(run(started).unwrap(), Outcome::Done(_)));
    let Outcome::Asked(question) = run(|| panic!("already retried twice")).unwrap() else {
        panic!("the early skip should count");
    };
    assert!(question.question.contains("run:A 2 times"));
    assert!(matches!(
        restart(fleet.path(), now, None, "run:a"),
        Outcome::Done(_)
    ));
}

#[test]
fn older_issue_spellings_merge_in_time_order_and_removal_is_free_at_the_limit() {
    let fleet = tempfile::tempdir().unwrap();
    let now = now();
    let history = serde_json::json!({
        "Acme/Widgets#12": [now - TimeDelta::hours(1)],
        "acme/widgets#12": [now - TimeDelta::hours(2)]
    });
    std::fs::write(fleet.path().join(FILE), history.to_string()).unwrap();
    let issue = issue_reference("acme/widgets#12").unwrap();
    let edit = Edit::of(&issue, Default::default(), &[], &[READY_FOR_AGENT]);
    let Outcome::Asked(question) = label(fleet.path(), now, &edit) else {
        panic!("the two spellings share their limit");
    };
    assert!(question.question.contains("2 times since 2026-12-15 08:00"));
    assert_eq!(question.command.as_deref(), Some("gh issue edit"));

    let remove = Edit::of(
        &issue,
        ["agent-failed", "ready-for-agent"].into_iter().collect(),
        &[crate::claim::AGENT_FAILED],
        &[READY_FOR_AGENT],
    );
    assert!(matches!(
        label(fleet.path(), now, &remove),
        Outcome::Done(_)
    ));
    let later = now + TimeDelta::days(7) - TimeDelta::hours(2);
    assert!(matches!(
        label(fleet.path(), later, &edit),
        Outcome::Done(_)
    ));
}

#[test]
fn a_bad_history_stops_the_action_and_a_failed_write_reports_the_completed_edit() {
    let fleet = tempfile::tempdir().unwrap();
    let path = fleet.path().join(FILE);
    std::fs::write(&path, "broken").unwrap();
    let error = with_attempt(fleet.path(), now(), |_| {
        panic!("the fresh read must wait for history")
    })
    .unwrap_err();
    assert!(
        error.to_string().contains("is not the steward's retries"),
        "{error}"
    );

    std::fs::remove_file(&path).unwrap();
    let issue = issue_reference("acme/widgets#12").unwrap();
    let edit = Edit::of(&issue, Default::default(), &[], &[READY_FOR_AGENT]);
    let mut edits = 0;
    let error = with_attempt(fleet.path(), now(), |attempt| {
        attempt.label(&edit, "gh issue edit", || {
            edits += 1;
            std::fs::create_dir(&path)?;
            Ok(())
        })?;
        Ok(Outcome::Done("labelled".into()))
    })
    .unwrap_err();
    assert_eq!(edits, 1);
    assert!(error.to_string().contains(FILE), "{error}");
}

#[test]
fn two_requests_for_the_last_retry_run_only_one_operation() {
    use std::sync::mpsc;
    use std::time::Duration;

    let fleet = tempfile::tempdir().unwrap();
    let path = fleet.path();
    let now = now();
    let issue = issue_reference("acme/widgets#12").unwrap();
    let first = restart(path, now - TimeDelta::hours(1), Some(&issue), "row");
    assert!(matches!(first, Outcome::Done(_)));
    let (editing, entered) = mpsc::channel();
    let (contending, release) = mpsc::channel();
    let deadline = Duration::from_secs(30);
    std::thread::scope(|scope| {
        let owner = scope.spawn(move || {
            let issue = issue_reference("Acme/Widgets#12").unwrap();
            let edit = Edit::of(&issue, Default::default(), &[], &[READY_FOR_AGENT]);
            with_attempt(path, now, |attempt| {
                let result = attempt.label(&edit, "gh issue edit", || {
                    editing.send(()).unwrap();
                    release.recv_timeout(deadline).unwrap();
                    Ok(())
                })?;
                assert!(matches!(result, Performed(())));
                Ok(Outcome::Done("labelled".into()))
            })
            .unwrap()
        });
        entered.recv_timeout(deadline).unwrap();
        let peer = scope.spawn(move || {
            let lock = std::fs::File::open(path.join("retries.lock")).unwrap();
            assert!(matches!(
                lock.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            contending.send(()).unwrap();
            ask(path, now, &issue, "thirdshift retry")
        });
        assert!(matches!(owner.join().unwrap(), Outcome::Done(_)));
        assert_eq!(peer.join().unwrap().id, "retried-acme-widgets-12");
    });
}

#[test]
fn different_issues_keep_distinct_retry_question_ids() {
    for (first, second) in [
        ("acme/foo_bar#1", "acme/foo-bar#1"),
        ("acme/widgets-core#7", "acme/widgets_core#7"),
    ] {
        assert_ne!(
            question_after_two_retries(first, "thirdshift retry").id,
            question_after_two_retries(second, "thirdshift retry").id,
            "{first} and {second}"
        );
    }
}

#[test]
fn a_question_id_is_a_valid_steward_question_id() {
    let simple = question_after_two_retries("Acme/widgets#12", "thirdshift retry");
    assert_eq!(simple.id, "retried-acme-widgets-12");
    let long =
        question_after_two_retries(&format!("acme/{}#1", "a".repeat(55)), "thirdshift retry").id;
    assert!(long.len() <= 64 && !long.ends_with('-'), "{long}");
}
