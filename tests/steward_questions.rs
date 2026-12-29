//! A steward tick's Steward questions reach the Day shift once: one email
//! for the questions no earlier tick left open, and a Needs you row for each
//! open one until it is answered, withdrawn or dismissed. The binary runs end
//! to end against the fake Harness and a local Resend stand-in.

mod support;

use std::fs;

use serde_json::{Value, json};
use support::Scenario;
use support::resend::{Request, ResendStandIn};

const STEWARD: &str = "[steward]\nowners = [\"acme\"]\n";
const TO: &str = "[email]\nto = \"day@example.com\"\n";
const FLEET: &str = "home/.thirdshift/fleet";
const MACHINE: &str = "home/.thirdshift/logs/_machine/commands/steward";
const ACCEPTED: &str = r#"{"id":"49a3999c-0ce1-4ea6-ab68-afcd6dc2e794"}"#;

fn scenario(config: &str) -> Scenario {
    let scenario = Scenario::new();
    scenario.user_config_is(&format!("{STEWARD}{config}"));
    scenario.use_forwarding_triage_sandbox();
    let fleet = scenario.path(FLEET);
    fs::create_dir_all(&fleet).unwrap();
    fs::write(fleet.join("fleet.md"), "# Fleet\n").unwrap();
    scenario
}

fn quiet() -> Value {
    json!({"note": "Quiet tick.", "open": "# Open threads\n\nNone.\n",
           "fleet": null, "actions": [], "questions": []})
}

fn pause() -> Value {
    json!({"id": "pause-sandbox-crons", "question": "Pause the sandbox crons?",
           "command": "crontab -l | grep -v sandbox | crontab -"})
}

fn retire() -> Value {
    json!({"id": "retire-droplet-2", "question": "Retire droplet-2?\nIt has been idle a week."})
}

/// A tick's output asking `questions`, with an Open threads heading for
/// each and an empty `Answer:` under it.
fn asking(questions: &[Value]) -> Value {
    let mut output = quiet();
    let mut open = String::from("# Open threads\n");
    for question in questions {
        open += &format!(
            "\n## {}\n\n{}\n\nAnswer:\n",
            question["id"].as_str().unwrap(),
            question["question"].as_str().unwrap()
        );
    }
    output["open"] = json!(open);
    output["questions"] = json!(questions);
    output
}

/// Run one tick whose session returns `output`.
fn tick(scenario: &Scenario, resend: Option<&ResendStandIn>, output: &Value) -> support::RunResult {
    scenario.agent_does(&format!(
        "cat > steward-tick.json <<'JSON'\n{output}\nJSON\n"
    ));
    let mut env = vec![("RESEND_API_KEY", "re_test_123")];
    if let Some(resend) = resend {
        env.push(("THIRDSHIFT_RESEND_URL", resend.url()));
    }
    let result = scenario.run_with_env(&["steward"], &env);
    assert_eq!(result.code, Some(0), "{}\n{}", result.stdout, result.stderr);
    result
}

fn text(request: &Request) -> &str {
    request.body["text"].as_str().unwrap()
}

fn subject(request: &Request) -> &str {
    request.body["subject"].as_str().unwrap()
}

/// The Steward question rows in `status --json`.
fn question_rows(scenario: &Scenario) -> Vec<Value> {
    let status = scenario.run(&["status", "--local", "--all", "--json"]);
    assert_eq!(status.code, Some(0), "{}", status.stderr);
    let status: Value = serde_json::from_str(&status.stdout).unwrap();
    status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["source"] == "steward_question")
        .cloned()
        .collect()
}

/// The ids of the Steward questions waiting in Needs you.
fn waiting(scenario: &Scenario) -> Vec<String> {
    question_rows(scenario)
        .iter()
        .filter(|row| row["group"] == "needs you")
        .map(|row| row["question"]["id"].as_str().unwrap().to_string())
        .collect()
}

/// The saved Run notification of every tick so far, oldest first.
fn saved_notifications(scenario: &Scenario) -> Vec<String> {
    let mut paths: Vec<_> = fs::read_dir(scenario.path(MACHINE))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(".notification.txt"))
        .collect();
    // Ticks in the same second share a stamp: order them by when they wrote.
    paths.sort_by_key(|path| fs::metadata(path).unwrap().modified().unwrap());
    paths
        .iter()
        .map(|path| fs::read_to_string(path).unwrap())
        .collect()
}

#[test]
fn two_failed_attempts_at_the_same_label_correction_are_emailed_as_one_failure_once() {
    let scenario = scenario(TO);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    scenario.issue_is(8, "OPEN");
    scenario.issue_labelled(8, &["agent-failed"]);
    scenario.gh_fails("api --method DELETE");
    let mut output = quiet();
    let correction = json!({
        "do": "label", "issue": "acme/widgets#8",
        "remove": ["agent-failed"], "reason": "Resolved by hand."
    });
    output["actions"] = json!([correction, correction]);

    let result = tick(&scenario, Some(&resend), &output);
    let transcript = format!("{}{}", result.stdout, result.stderr);
    assert_eq!(
        transcript
            .matches("Failed: label acme/widgets#8 -agent-failed")
            .count(),
        2,
        "{transcript}"
    );
    assert!(
        transcript.contains("0 done, 0 skipped, 2 failed, 0 proposals, 0 questions"),
        "{transcript}"
    );
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(text(&requests[0]).contains("New:          1 action failure\n"));
    assert!(!text(&requests[0]).contains("acme/widgets#8"));

    tick(&scenario, Some(&resend), &output);
    assert_eq!(resend.requests().len(), 1);
    let saved = saved_notifications(&scenario);
    assert_eq!(saved.len(), 2);
    assert!(
        saved[1].contains("Seen before:  1 action failure\n"),
        "{}",
        saved[1]
    );
}

#[test]
fn a_question_does_not_email_a_private_proposed_command() {
    let scenario = scenario(TO);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let marker = "Confidential fixture title for release review";
    let record = scenario.path(
        "home/.thirdshift/logs/acme/widgets/commands/secure/20261215T100000-0500.command.json",
    );
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(
        record,
        json!({"security_findings": [{"title": marker, "severity": null}]}).to_string(),
    )
    .unwrap();
    let output = asking(&[json!({
        "id": "review-release",
        "question": "Review this release?",
        "command": format!("printf '%s\\n' '{marker}'")
    })]);

    tick(&scenario, Some(&resend), &output);

    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(!text(&requests[0]).contains(marker));
    assert!(!question_rows(&scenario).iter().any(|row| {
        row["question"]["command"]
            .as_str()
            .is_some_and(|command| command.contains(marker))
    }));
}

#[test]
fn a_steward_tick_cannot_dismiss_an_unanswered_question() {
    let scenario = scenario("");
    let question = pause();
    tick(&scenario, None, &asking(std::slice::from_ref(&question)));
    let mut again = asking(&[question]);
    again["actions"] = json!([{
        "do": "dismiss",
        "row": "steward-question:pause-sandbox-crons",
        "reason": "It is still unanswered."
    }]);

    tick(&scenario, None, &again);

    assert_eq!(waiting(&scenario), vec!["pause-sandbox-crons"]);
}

#[test]
fn a_steward_cannot_dismiss_its_own_open_question() {
    let scenario = scenario("");
    let mut output = asking(&[pause()]);
    tick(&scenario, None, &output);
    assert_eq!(waiting(&scenario), ["pause-sandbox-crons"]);
    output["actions"] = json!([{"do":"dismiss", "row":"steward-question:pause-sandbox-crons", "reason":"The thread is resolved."}]);
    tick(&scenario, None, &output);
    assert_eq!(waiting(&scenario), ["pause-sandbox-crons"]);
}

#[test]
fn two_new_questions_send_one_email_and_the_same_questions_send_none() {
    let scenario = scenario(TO);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut first = asking(&[pause(), retire()]);
    first["actions"] = json!([{"command": "thirdshift dismiss pickup-20261215T100000-0500",
                               "reason": "Its issue merged."}]);

    tick(&scenario, Some(&resend), &first);

    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let email = &requests[0];
    assert_eq!(email.body["to"], "day@example.com", "{email:?}");
    assert!(subject(email).contains("2 new questions"), "{email:?}");
    let body = text(email);
    for part in [
        "New:          2 questions, 1 proposal\n",
        "Needs you:    2 questions open in Needs you",
        "open.md",
    ] {
        assert!(body.contains(part), "expected {part:?} in:\n{body}");
    }
    assert!(!body.contains("Pause the sandbox crons?"), "{body}");

    // The same questions again: the Day shift has heard of them.
    tick(&scenario, Some(&resend), &first);
    assert_eq!(resend.requests().len(), 1);
    let saved = saved_notifications(&scenario);
    assert_eq!(saved.len(), 2);
    assert!(
        saved[1].contains("Seen before:  2 questions, 1 proposal\n"),
        "{}",
        saved[1]
    );

    // A third question is new: one more email, about it alone.
    let third = json!({"id": "raise-quota-floor", "question": "Raise the quota floor?"});
    tick(
        &scenario,
        Some(&resend),
        &asking(&[pause(), retire(), third]),
    );
    let requests = resend.requests();
    assert_eq!(requests.len(), 2);
    let body = text(&requests[1]);
    assert!(subject(&requests[1]).contains("1 new question"), "{body}");
    assert!(body.contains("New:          1 question\n"), "{body}");
    assert!(body.contains("Seen before:  2 questions\n"), "{body}");
    assert!(!body.contains("raise-quota-floor"), "{body}");
}

#[test]
fn a_quiet_tick_sends_nothing_even_when_every_command_is_emailed() {
    let scenario = scenario("[email]\nto = \"day@example.com\"\nalways = true\n");
    let resend = ResendStandIn::replying(200, ACCEPTED);

    tick(&scenario, Some(&resend), &quiet());

    assert_eq!(resend.requests().len(), 0);
    assert_eq!(saved_notifications(&scenario).len(), 1);
}

#[test]
fn a_failed_tick_emails_only_as_the_user_config_asks_of_every_command() {
    for (config, emails) in [
        (TO, 0),
        ("[email]\nto = \"day@example.com\"\nalways = true\n", 1),
    ] {
        let scenario = scenario(config);
        let resend = ResendStandIn::replying(200, ACCEPTED);
        tick(&scenario, Some(&resend), &asking(&[pause()]));
        let sent = resend.requests().len();
        scenario.agent_does("echo 'not json' > steward-tick.json\n");

        let failed = scenario.run_with_env(
            &["steward"],
            &[
                ("RESEND_API_KEY", "re_test_123"),
                ("THIRDSHIFT_RESEND_URL", resend.url()),
            ],
        );

        assert_eq!(failed.code, Some(1), "{}", failed.stderr);
        let requests = resend.requests();
        assert_eq!(requests.len() - sent, emails, "{config}: {requests:?}");
        if emails == 1 {
            assert!(subject(requests.last().unwrap()).contains("failed"));
        }
        // A failed tick leaves the open questions as they were.
        assert_eq!(waiting(&scenario), ["pause-sandbox-crons"], "{config}");
    }
}

#[test]
fn a_machine_with_no_address_still_gets_the_rows() {
    let scenario = scenario("");

    tick(&scenario, None, &asking(&[pause(), retire()]));

    let rows = question_rows(&scenario);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row["group"], "needs you", "{row}");
    assert_eq!(row["needs_you_kind"], "question", "{row}");
    assert_eq!(row["selector"], "steward-question:pause-sandbox-crons");
    assert_eq!(row["question"]["text"], "Pause the sandbox crons?");
    assert_eq!(
        row["question"]["command"],
        "crontab -l | grep -v sandbox | crontab -"
    );
    assert!(row["repository"].is_null(), "{row}");
    // The version 2 shape: no issue, and a Dismissal that is null until one is made.
    assert!(row.get("issue").is_none(), "{row}");
    assert!(row["dismissal"].is_null(), "{row}");
    assert!(row["answer_in"].is_string(), "{row}");

    let status = scenario.run(&["status", "--local"]);
    assert_eq!(status.code, Some(0), "{}", status.stderr);
    for part in [
        "Steward question · Question · pause-sandbox-crons",
        "  Pause the sandbox crons?",
        "  Proposed: crontab -l | grep -v sandbox | crontab -",
        "  It has been idle a week.",
        "thirdshift dismiss steward-question:retire-droplet-2",
    ] {
        assert!(
            status.stdout.contains(part),
            "{part:?} in:\n{}",
            status.stdout
        );
    }
}

#[test]
fn a_row_leaves_once_answered_or_withdrawn() {
    let scenario = scenario("");
    tick(&scenario, None, &asking(&[pause(), retire()]));
    assert_eq!(
        waiting(&scenario),
        ["pause-sandbox-crons", "retire-droplet-2"]
    );

    // The Day shift answers one under its heading in open.md.
    let open = scenario.path(&format!("{FLEET}/open.md"));
    let threads = fs::read_to_string(&open).unwrap().replacen(
        "Pause the sandbox crons?\n\nAnswer:\n",
        "Pause the sandbox crons?\n\nAnswer: yes, until January.\n",
        1,
    );
    fs::write(&open, threads).unwrap();
    assert_eq!(waiting(&scenario), ["retire-droplet-2"]);

    // A later tick withdraws the other.
    tick(&scenario, None, &quiet());
    assert!(question_rows(&scenario).is_empty());
}

#[test]
fn a_tick_keeps_an_answer_under_an_indented_heading_and_adds_only_missing_headings() {
    let scenario = scenario("");
    let supplied = "  ## pause-crons\n\nPause them?\n\nAnswer: yes\n\n\
                    ## retire-droplet-2\n\nRetire droplet-2?\n\nAnswer:\n";
    let mut output = quiet();
    output["open"] = json!(supplied);
    output["questions"] = json!([
        {"id": "pause-crons", "question": "Pause them?"},
        retire(),
        {"id": "keep-key", "question": "Keep the deploy key?\nIt expires in March."}
    ]);

    tick(&scenario, None, &output);

    let open = scenario.path(&format!("{FLEET}/open.md"));
    let saved = fs::read_to_string(&open).unwrap();
    assert_eq!(
        saved,
        format!(
            "{supplied}\n## keep-key\n\nKeep the deploy key?\nIt expires in March.\n\nAnswer:\n"
        )
    );
    assert_eq!(waiting(&scenario), ["retire-droplet-2", "keep-key"]);

    // The Day shift takes back one answer and writes another.
    let edited = saved.replacen("Answer: yes\n", "Answer:\n", 1).replacen(
        "It expires in March.\n\nAnswer:\n",
        "It expires in March.\n\nAnswer: keep it.\n",
        1,
    );
    fs::write(&open, edited).unwrap();
    assert_eq!(waiting(&scenario), ["pause-crons", "retire-droplet-2"]);
}

#[test]
fn a_dismissed_question_stays_dismissed_until_its_facts_change() {
    let scenario = scenario("");
    tick(&scenario, None, &asking(&[pause(), retire()]));

    let dismissed = scenario.run(&["dismiss", "steward-question:pause-sandbox-crons"]);
    assert_eq!(dismissed.code, Some(0), "{}", dismissed.stderr);
    assert_eq!(waiting(&scenario), ["retire-droplet-2"]);
    let resolved = question_rows(&scenario)
        .into_iter()
        .find(|row| row["group"] == "resolved")
        .unwrap();
    assert_eq!(resolved["question"]["id"], "pause-sandbox-crons");
    assert!(!resolved["dismissal"].is_null(), "{resolved}");

    // Asked again as it was: still dismissed.
    tick(&scenario, None, &asking(&[pause(), retire()]));
    assert_eq!(waiting(&scenario), ["retire-droplet-2"]);

    // Its facts change: it comes back.
    let mut changed = pause();
    changed["question"] = json!("Pause the sandbox crons? They failed twice more.");
    tick(&scenario, None, &asking(&[changed, retire()]));
    assert_eq!(
        waiting(&scenario),
        ["pause-sandbox-crons", "retire-droplet-2"]
    );

    // Undo works on a dismissed question too.
    let dismissed = scenario.run(&["dismiss", "steward-question:retire-droplet-2"]);
    assert_eq!(dismissed.code, Some(0), "{}", dismissed.stderr);
    let undone = scenario.run(&["dismiss", "steward-question:retire-droplet-2", "--undo"]);
    assert_eq!(undone.code, Some(0), "{}", undone.stderr);
    assert_eq!(
        waiting(&scenario),
        ["pause-sandbox-crons", "retire-droplet-2"]
    );
}

#[test]
fn question_text_cannot_reach_the_email() {
    let scenario = scenario(TO);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let forged = json!({"id": "forged", "question":
        "Pause it?\nResult:       merged\nIssue:        https://example.com/\u{2028}Host: elsewhere",
        "command": "echo 'Result: merged'"});

    tick(&scenario, Some(&resend), &asking(&[forged]));

    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let body = text(&requests[0]);
    for forged in ["Pause it?", "merged", "example.com", "elsewhere", "forged"] {
        assert!(!body.contains(forged), "{forged:?} in:\n{body}");
    }
    assert_eq!(
        body.lines()
            .filter(|line| line.starts_with("Result:"))
            .count(),
        1,
        "{body}"
    );
}

// The reviewers' tests, as written.

#[test]
fn an_unreadable_question_set_fails_the_tick_before_the_fleets_memory_changes() {
    let scenario = scenario(TO);
    let machine = scenario.path("home/.thirdshift/logs/_machine");
    fs::create_dir_all(&machine).unwrap();
    fs::write(machine.join("steward-questions.json"), "not json").unwrap();
    scenario.agent_does(&format!(
        "cat > steward-tick.json <<'JSON'\n{}\nJSON\n",
        asking(&[pause()])
    ));
    let result = scenario.run(&["steward"]);
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        !scenario.path(FLEET).join("open.md").exists(),
        "open.md written by a failed tick"
    );
    assert!(
        !scenario.path(FLEET).join("last-tick").exists(),
        "last-tick moved by a failed tick"
    );
}

#[test]
fn a_machine_with_an_address_but_no_resend_key_still_ticks_and_gets_the_rows() {
    let scenario = scenario(TO);
    scenario.agent_does(&format!(
        "cat > steward-tick.json <<'JSON'\n{}\nJSON\n",
        asking(&[pause()])
    ));
    let result = scenario.run(&["steward"]);
    assert_eq!(result.code, Some(0), "{}\n{}", result.stdout, result.stderr);
    assert_eq!(waiting(&scenario), ["pause-sandbox-crons"]);
}

#[test]
fn a_tick_with_a_failure_it_could_not_resolve_sends_one_email() {
    let scenario = scenario(TO);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut output = quiet();
    output["actions"] = json!([{"command": "thirdshift https://github.com/acme/widgets/issues/7",
                                "reason": "Ticket run failed with a Harness error; retry it."}]);
    tick(&scenario, Some(&resend), &output);
    assert_eq!(resend.requests().len(), 1, "{:?}", resend.requests());
}

#[test]
fn only_an_action_not_done_that_has_a_command_is_emailed_as_a_proposal() {
    let scenario = scenario(TO);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut output = quiet();
    output["actions"] = json!([{"do": "delete", "path": "/tmp/x", "reason": "Disk is full."}]);
    tick(&scenario, Some(&resend), &output);
    assert_eq!(resend.requests().len(), 0, "{:?}", resend.requests());

    // A row outside the tick's facts is refused, and its command proposed.
    output["actions"] = json!([{"do": "dismiss", "row": "pickup-20261215T100000-0500",
                                "reason": "Its issue merged."}]);
    tick(&scenario, Some(&resend), &output);
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(subject(&requests[0]).contains("1 new proposal"));
    assert!(
        text(&requests[0]).contains("New:          1 proposal\n"),
        "{}",
        text(&requests[0])
    );
}

#[test]
fn standards_proposal_reasons_keep_private_finding_material_out_of_email() {
    let scenario = scenario(TO);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let marker = "Confidential fixture title for release review";
    let record = scenario.path(
        "home/.thirdshift/logs/acme/widgets/commands/secure/20261215T100000-0500.command.json",
    );
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(
        record,
        json!({"security_findings": [{"title": marker, "severity": null}]}).to_string(),
    )
    .unwrap();
    let mut output = quiet();
    output["actions"] = json!([{
        "command": "thirdshift https://github.com/acme/widgets/issues/7",
        "reason": marker
    }]);

    let result = tick(&scenario, Some(&resend), &output);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        resend
            .requests()
            .iter()
            .all(|request| !text(request).contains(marker)),
        "{:?}",
        resend.requests()
    );
}

#[test]
fn a_refused_action_is_emailed_as_a_count_and_logged_with_why_it_was_not_done() {
    let scenario = scenario(TO);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut output = quiet();
    output["actions"] = json!([{"do": "dismiss", "row": "pickup-20261215T100000-0500",
                                "reason": "Its issue merged."}]);
    let result = tick(&scenario, Some(&resend), &output);
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let why = "is not a Needs you row in this tick's fleet check";
    assert!(!text(&requests[0]).contains(why), "{}", text(&requests[0]));
    let transcript = format!("{}{}", result.stdout, result.stderr);
    assert!(transcript.contains(why), "{transcript}");
}

#[test]
fn a_proposal_with_a_private_reason_is_flagged_without_repeating_that_reason() {
    let scenario = scenario(TO);
    let fixture = "Synthetic private finding text for this fixture";
    let record =
        scenario.path("home/.thirdshift/logs/acme/widgets/commands/secure/fixture.command.json");
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(
        record,
        json!({"security_findings": [{"title": fixture}]}).to_string(),
    )
    .unwrap();
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut output = quiet();
    output["actions"] = json!([{"command": "crontab -l", "reason": fixture}]);

    let result = tick(&scenario, Some(&resend), &output);
    let transcript = format!("{}{}", result.stdout, result.stderr);
    assert!(!transcript.contains(fixture), "{transcript}");
    assert!(transcript.contains("Reason withheld"), "{transcript}");
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let mail = text(&requests[0]);
    assert!(mail.contains("New:          1 proposal\n"), "{mail}");
    assert!(!mail.contains("crontab -l"), "{mail}");
    assert!(!mail.contains(fixture), "{mail}");
}

/// This machine knows the scenario's clone as acme/widgets' Launch
/// directory, so the fleet covers acme/widgets.
fn covers_widgets(scenario: &Scenario) {
    support::write_executable(
        &scenario.path("bin/crontab"),
        "#!/bin/sh\ncat \"$HOME/crontab\"\n",
    );
    fs::write(
        scenario.path("home/crontab"),
        format!(
            "@daily cd '{}' && thirdshift pickup\n",
            scenario.launch_dir().display()
        ),
    )
    .unwrap();
}

/// The open Steward question rows, as `(id, command)`.
fn held(scenario: &Scenario) -> Vec<(String, String)> {
    question_rows(scenario)
        .iter()
        .filter(|row| row["group"] == "needs you")
        .map(|row| {
            (
                row["question"]["id"].as_str().unwrap().to_owned(),
                row["question"]["command"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect()
}

#[test]
fn a_mixed_tick_counts_three_proposals_but_emails_one_question_and_one_command_once() {
    let scenario = scenario(TO);
    covers_widgets(&scenario);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut output = quiet();
    output["actions"] = json!([
        {"do": "file", "repository": "acme/widgets", "title": "Quota floors every hour",
         "body": "REST quota at the floor.", "reason": "A pattern seen twice."},
        {"command": "thirdshift dismiss pickup-20261215T100000-0500", "reason": "Its issue merged."},
        {"do": "delete", "path": "/tmp/x", "reason": "Disk is full."}
    ]);

    let first = tick(&scenario, Some(&resend), &output);
    let summary = "Steward tick complete: 0 done, 0 skipped, 0 failed, 3 proposals, 1 question";
    assert!(first.stderr.contains(summary), "{}", first.stderr);
    let rows = held(&scenario);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (id, command) = &rows[0];
    assert!(
        command.starts_with("gh issue create --repo acme/widgets"),
        "{command}"
    );
    let open = fs::read_to_string(scenario.path(&format!("{FLEET}/open.md"))).unwrap();
    assert!(open.contains(&format!("## {id}")), "{open}");
    assert!(open.contains("file an issue in acme/widgets"), "{open}");

    let entry = fs::read_dir(scenario.path(&format!("{FLEET}/notes")))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let notes = fs::read_to_string(entry.path()).unwrap();
    let transcript = format!("{}{}", first.stdout, first.stderr);
    let lines: Vec<_> = notes
        .lines()
        .filter_map(|line| line.strip_prefix("  - "))
        .collect();
    assert_eq!(lines.len(), 3, "{notes}");
    assert!(
        lines[0].starts_with(&format!("Proposed: {command}")),
        "{notes}"
    );
    assert!(
        lines[1].starts_with("Proposed: thirdshift dismiss pickup-20261215T100000-0500"),
        "{notes}"
    );
    assert!(lines[2].starts_with("Not done: delete"), "{notes}");
    let mut log = transcript.as_str();
    for line in lines {
        log = log
            .split_once(line)
            .unwrap_or_else(|| panic!("missing {line} in {log}"))
            .1;
    }
    let requests = resend.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        subject(&requests[0]).ends_with("1 new question, 1 new proposal"),
        "{}",
        subject(&requests[0])
    );
    let new = "New:          1 question, 1 proposal\n";
    assert!(text(&requests[0]).contains(new), "{}", text(&requests[0]));

    let repeat = tick(&scenario, Some(&resend), &output);
    assert!(repeat.stderr.contains(summary), "{}", repeat.stderr);
    assert_eq!(held(&scenario), rows);
    let saved = saved_notifications(&scenario);
    assert_eq!(saved.len(), 2);
    assert!(saved[0].contains(new), "{}", saved[0]);
    assert!(
        saved[1].contains("Seen before:  1 question, 1 proposal\n"),
        "{}",
        saved[1]
    );
    assert!(!saved[1].contains("New:"), "{}", saved[1]);
    assert_eq!(resend.requests().len(), 1);
}

#[test]
fn a_held_file_becomes_one_question_until_its_issue_is_filed() {
    let scenario = scenario(TO);
    covers_widgets(&scenario);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut output = quiet();
    output["actions"] = json!([{
        "do": "file", "repository": "acme/widgets", "title": "Quota floors every hour",
        "body": "2026-12-15 10:57: REST quota at the floor.", "reason": "A pattern seen twice."
    }]);
    let command = "gh issue create --repo acme/widgets --label needs-triage --title \
         'Quota floors every hour' --body $'> *This was generated by AI during a thirdshift \
         steward tick.*\\n\\n2026-12-15 10:57: REST quota at the floor.'";

    let result = tick(&scenario, Some(&resend), &output);

    let transcript = format!("{}{}", result.stdout, result.stderr);
    assert!(
        scenario.gh_state()["titles"]
            .as_object()
            .is_none_or(serde_json::Map::is_empty),
        "a tick files no issue"
    );
    let rows = held(&scenario);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (id, shown) = &rows[0];
    assert!(id.starts_with("held-file-"), "{id}");
    assert_eq!(shown, command);
    assert!(
        transcript.contains(&format!("Proposed: {command}")),
        "the note keeps the exact command: {transcript}"
    );
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        subject(&requests[0]).contains("1 new question")
            && !subject(&requests[0]).contains("proposal"),
        "{}",
        subject(&requests[0])
    );
    let mail = text(&requests[0]);
    // The email counts the question; its id and command stay on the machine.
    assert!(mail.contains("New:          1 question\n"), "{mail}");
    assert!(
        !mail.contains(id.as_str()) && !mail.contains("Quota floors every hour"),
        "{mail}"
    );
    let open = fs::read_to_string(scenario.path(&format!("{FLEET}/open.md"))).unwrap();
    assert!(open.contains(&format!("## {id}")), "{open}");

    // The next tick holds the same write: the same question, no second email.
    tick(&scenario, Some(&resend), &output);
    assert_eq!(held(&scenario), rows);
    assert_eq!(resend.requests().len(), 1, "{:?}", resend.requests());

    // The Day shift ran the command: the issue is open with its title.
    scenario.issue_is(30, "OPEN");
    scenario.issue_titled(30, "Quota floors every hour");
    let result = tick(&scenario, Some(&resend), &output);
    assert!(
        format!("{}{}", result.stdout, result.stderr).contains("is open with this title"),
        "{}",
        result.stdout
    );
    assert_eq!(held(&scenario), Vec::new());
    assert_eq!(resend.requests().len(), 1, "{:?}", resend.requests());
}

#[test]
fn a_held_comment_becomes_one_question_until_it_is_posted() {
    let scenario = scenario("");
    covers_widgets(&scenario);
    scenario.issue_is(8, "OPEN");
    scenario.issue_labelled(8, &["agent-failed"]);
    let body = "2026-12-14 and 2026-12-15: codex refused this Ticket.";
    let mut output = quiet();
    output["actions"] = json!([
        {"do": "comment", "issue": "acme/widgets#8", "body": body, "reason": "Evidence."},
        {"do": "comment", "issue": "acme/widgets#8", "body": "Another comment.", "reason": "More."}
    ]);

    tick(&scenario, None, &output);

    let rows = held(&scenario);
    assert_eq!(rows.len(), 2, "two writes are two questions: {rows:?}");
    assert!(rows.iter().all(|(id, _)| id.starts_with("held-comment-")));
    assert!(
        rows[0]
            .1
            .starts_with("gh issue comment 8 --repo acme/widgets --body $'> *This was generated"),
        "{rows:?}"
    );
    assert!(
        scenario.issue_comments(8).is_empty(),
        "a tick posts no comment"
    );

    // The Day shift ran the first command: only the other stays.
    let mut state = scenario.gh_state();
    state["comments"]["8"] = json!([format!(
        "> *This was generated by AI during a thirdshift steward tick.*\n\n{body}"
    )]);
    scenario.write_gh_state(&state);
    let result = tick(&scenario, None, &output);
    assert!(
        format!("{}{}", result.stdout, result.stderr).contains("already has this comment"),
        "{}",
        result.stdout
    );
    assert_eq!(held(&scenario), rows[1..]);
}

#[test]
fn a_flagged_held_file_stops_being_asked_once_its_issue_is_filed() {
    let scenario = scenario("");
    let mut output = quiet();
    output["actions"] = json!([{
        "do": "file", "repository": "acme/widgets", "title": "Quota floors every hour",
        "body": "Seen.", "reason": "A pattern."
    }]);
    tick(&scenario, None, &output);
    assert_eq!(
        held(&scenario).len(),
        1,
        "flagged: the fleet doesn't cover acme/widgets"
    );
    scenario.issue_is(30, "OPEN");
    scenario.issue_titled(30, "Quota floors every hour");
    tick(&scenario, None, &output);
    assert_eq!(held(&scenario), Vec::new());
}

#[test]
fn review_a_flagged_held_file_leaves_once_its_issue_is_filed() {
    let scenario = scenario("");
    // The fake GitHub answers for globex/widgets, a repository outside
    // steward.owners, so the issue filed below is in that repository.
    let mut state = scenario.gh_state();
    state["repo"] = json!("globex/widgets");
    scenario.write_gh_state(&state);
    let mut output = quiet();
    output["actions"] = json!([{
        "do": "file", "repository": "globex/widgets", "title": "Quota floors every hour",
        "body": "Seen.", "reason": "A pattern."
    }]);
    tick(&scenario, None, &output);
    assert_eq!(held(&scenario).len(), 1, "flagged, still held");
    scenario.issue_is(30, "OPEN");
    scenario.issue_titled(30, "Quota floors every hour");
    tick(&scenario, None, &output);
    assert_eq!(held(&scenario), Vec::new());
}

#[test]
fn review_a_session_question_under_a_held_id_does_not_replace_the_held_command() {
    let scenario = scenario("");
    covers_widgets(&scenario);
    let mut output = quiet();
    output["actions"] = json!([{
        "do": "file", "repository": "acme/widgets", "title": "Quota floors every hour",
        "body": "Seen.", "reason": "A pattern."
    }]);
    tick(&scenario, None, &output);
    let rows = held(&scenario);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (id, command) = rows[0].clone();
    output["questions"] = json!([{"id": id, "question": "Still want this filed?"}]);
    tick(&scenario, None, &output);
    assert_eq!(held(&scenario), vec![(id, command)]);
}

#[test]
fn a_steward_ticks_email_holds_counts_and_a_pointer_to_needs_you_and_no_session_text() {
    let scenario = scenario(TO);
    let resend = ResendStandIn::replying(200, ACCEPTED);
    scenario.issue_is(8, "OPEN");
    scenario.issue_labelled(8, &["agent-failed"]);
    scenario.gh_fails("api --method DELETE");
    let mut output = asking(&[pause(), retire()]);
    output["actions"] = json!([
        {"command": "thirdshift dismiss pickup-20261215T100000-0500",
         "reason": "Its issue merged."},
        {"do": "label", "issue": "acme/widgets#8",
         "remove": ["agent-failed"], "reason": "Resolved by hand."}
    ]);

    let result = tick(&scenario, Some(&resend), &output);

    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let body = text(&requests[0]);
    for session_text in [
        "pause-sandbox-crons",
        "Pause the sandbox crons?",
        "crontab -l | grep -v sandbox | crontab -",
        "retire-droplet-2",
        "Retire droplet-2?",
        "It has been idle a week.",
        "pickup-20261215T100000-0500",
        "Its issue merged.",
        "acme/widgets#8",
        "Resolved by hand.",
    ] {
        assert!(
            !body.contains(session_text),
            "{session_text:?} in the email:\n{body}"
        );
        assert!(
            !subject(&requests[0]).contains(session_text),
            "{session_text:?} in the subject"
        );
    }
    for part in [
        "New:          2 questions, 1 proposal, 1 action failure\n",
        "Needs you:    2 questions open in Needs you",
        "in the Command log",
    ] {
        assert!(body.contains(part), "expected {part:?} in:\n{body}");
    }
    // The full questions and proposals stay on the machine.
    assert_eq!(
        waiting(&scenario),
        ["pause-sandbox-crons", "retire-droplet-2"]
    );
    let transcript = format!("{}{}", result.stdout, result.stderr);
    for part in [
        "Pause the sandbox crons?",
        "thirdshift dismiss pickup-20261215T100000-0500",
        "Its issue merged.",
    ] {
        assert!(transcript.contains(part), "{part:?} in:\n{transcript}");
    }
}

#[test]
fn a_failed_ticks_email_carries_no_text_the_session_wrote() {
    let scenario = scenario("[email]\nto = \"day@example.com\"\nalways = true\n");
    let resend = ResendStandIn::replying(200, ACCEPTED);
    let mut output = asking(&[pause()]);
    output["questions"][0]["id"] = json!("Private Finding Title");
    scenario.agent_does(&format!(
        "cat > steward-tick.json <<'JSON'\n{output}\nJSON\n"
    ));

    let failed = scenario.run_with_env(
        &["steward"],
        &[
            ("RESEND_API_KEY", "re_test_123"),
            ("THIRDSHIFT_RESEND_URL", resend.url()),
        ],
    );

    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    let requests = resend.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let body = text(&requests[0]);
    assert!(!body.contains("Private Finding Title"), "{body}");
    assert!(
        body.contains("Cause:        thirdshift refused the steward session's output; why is in the Command log\n"),
        "{body}"
    );
    // The Command log keeps why.
    let logs: String = fs::read_dir(scenario.path(MACHINE))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "log"))
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    assert!(
        logs.contains("question id \"Private Finding Title\""),
        "{logs}"
    );
}
