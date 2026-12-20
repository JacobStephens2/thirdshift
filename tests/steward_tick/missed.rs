//! Needs you shows a steward that has missed three scheduled ticks, worked
//! out from this account's crontab and the steward's `last-tick` when
//! `status` reads it.

use super::*;

const HOURLY: &str = "0 * * * * thirdshift steward >> ~/steward.log 2>&1";

/// The steward's row in `status --json`, if it has one.
fn missed_row(scenario: &Scenario, env: &[(&str, &str)]) -> Option<Value> {
    let status = scenario.run_with_env(&["status", "--local", "--json"], env);
    assert_eq!(status.code, Some(0), "{}", status.stderr);
    let status: Value = serde_json::from_str(&status.stdout).unwrap();
    status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["source"] == "steward")
        .cloned()
}

/// This account's crontab is `crontab`.
fn crontab_is(scenario: &Scenario, crontab: &str) {
    fs::write(scenario.path("home/crontab"), crontab).unwrap();
    support::write_executable(
        &scenario.path("bin/crontab"),
        "#!/bin/sh\n[ \"$1\" = -l ] || exit 99\ncat \"$HOME/crontab\"\n",
    );
}

/// `status` has read the crontab's steward `entries` since `seen`.
fn entries_seen_at(scenario: &Scenario, entries: &[&str], seen: chrono::DateTime<chrono::Local>) {
    let path = scenario.path("home/.thirdshift/logs/_machine/steward-entries.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let seen =
        json!({"entries": entries, "seen": {"at": seen.to_rfc3339(), "suspended_seconds": 0}});
    fs::write(path, seen.to_string()).unwrap();
}

/// A machine up for two days that never slept.
fn up_two_days() -> [(&'static str, String); 2] {
    [
        (
            "THIRDSHIFT_TEST_BOOTED_AT",
            (chrono::Local::now() - chrono::TimeDelta::days(2)).to_rfc3339(),
        ),
        ("THIRDSHIFT_TEST_SUSPENDED_SECONDS", "0".into()),
    ]
}

fn env<'a>(pairs: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    pairs
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect()
}

fn ago(minutes: i64) -> String {
    (chrono::Local::now() - chrono::TimeDelta::minutes(minutes))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

#[test]
fn an_hourly_steward_three_ticks_behind_needs_you_until_a_tick_completes() {
    let scenario = scenario(CONFIG);
    crontab_is(&scenario, &format!("{HOURLY}\n"));
    let last_tick = ago(3 * 60 + 5);
    write_fleet_file(&scenario, "last-tick", &format!("{last_tick}\n"));
    entries_seen_at(
        &scenario,
        &["0 * * * * thirdshift steward >> ~/steward.log 2>&1"],
        chrono::Local::now() - chrono::TimeDelta::days(1),
    );
    let host = up_two_days();
    let host = env(&host);

    let row = missed_row(&scenario, &host).expect("a steward three ticks behind");

    assert_eq!(row["group"], "needs you", "{row:#}");
    assert_eq!(row["needs_you_kind"], "missed", "{row:#}");
    assert_eq!(row["repository"], Value::Null, "{row:#}");
    assert_eq!(row["schedule"], "0 * * * *", "{row:#}");
    assert_eq!(row["last_tick"], last_tick.as_str(), "{row:#}");
    // The version 2 shape: a null issue, and no Dismissal to take.
    assert!(row.get("issue").is_some_and(Value::is_null), "{row:#}");
    assert!(row.get("dismissal").is_none(), "{row:#}");
    let refused = scenario.run_with_env(&["dismiss", "steward:missed-ticks"], &host);
    assert_ne!(refused.code, Some(0), "{}", refused.stdout);
    assert!(
        missed_row(&scenario, &host).is_some_and(|row| row["group"] == "needs you"),
        "a refused Dismissal leaves the steward in Needs you"
    );
    let text = scenario.run_with_env(&["status", "--local"], &host);
    assert!(
        text.stdout.contains(&format!(
            "the machine · Missed ticks · No steward tick has completed since {last_tick} · schedule 0 * * * *"
        )),
        "{}",
        text.stdout
    );
    let needs_you = scenario.run_with_env(&["status", "--local", "--group", "needs-you"], &host);
    assert!(
        needs_you.stdout.contains("Missed ticks"),
        "{}",
        needs_you.stdout
    );

    // A first tick with no fleet.md must write one: this one fails.
    scenario.agent_does(&returns("true", &quiet()));
    let failed = scenario.run(&["steward"]);
    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    assert!(
        missed_row(&scenario, &host).is_some(),
        "a failed tick is missed"
    );

    write_fleet_file(&scenario, "fleet.md", "# Fleet\n\nOne host.\n");
    let tick = scenario.run(&["steward"]);
    assert_eq!(tick.code, Some(0), "{}", tick.stderr);

    assert_eq!(missed_row(&scenario, &host), None, "a tick completed");
}

#[test]
fn no_steward_entry_or_a_commented_one_shows_no_row() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "last-tick", &format!("{}\n", ago(10 * 60)));
    let host = up_two_days();
    let host = env(&host);
    for crontab in [
        "@hourly cd ~/work/widgets && thirdshift pickup\n".to_owned(),
        format!("# {HOURLY}\n#0 * * * * thirdshift steward\n"),
        String::new(),
    ] {
        crontab_is(&scenario, &crontab);
        entries_seen_at(
            &scenario,
            &["0 * * * * thirdshift steward"],
            chrono::Local::now() - chrono::TimeDelta::days(1),
        );
        assert_eq!(missed_row(&scenario, &host), None, "{crontab}");
    }
}

#[test]
fn a_new_entry_waits_for_three_ticks_of_its_own() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "last-tick", &format!("{}\n", ago(10 * 60)));
    let host = up_two_days();
    let host = env(&host);
    crontab_is(&scenario, "*/30 * * * * thirdshift steward\n");
    entries_seen_at(
        &scenario,
        &["*/30 * * * * thirdshift steward"],
        chrono::Local::now() - chrono::TimeDelta::days(1),
    );
    assert!(missed_row(&scenario, &host).is_some(), "the old entry");

    crontab_is(&scenario, &format!("{HOURLY}\n"));

    assert_eq!(
        missed_row(&scenario, &host),
        None,
        "the new entry is first seen now"
    );
    assert_eq!(missed_row(&scenario, &host), None, "and remembered as new");
}

#[test]
fn time_the_machine_was_not_running_does_not_count() {
    let scenario = scenario(CONFIG);
    crontab_is(&scenario, &format!("{HOURLY}\n"));
    write_fleet_file(&scenario, "last-tick", &format!("{}\n", ago(5 * 60)));
    entries_seen_at(
        &scenario,
        &[HOURLY],
        chrono::Local::now() - chrono::TimeDelta::days(1),
    );
    let booted = (chrono::Local::now() - chrono::TimeDelta::minutes(90)).to_rfc3339();
    let off = [
        ("THIRDSHIFT_TEST_BOOTED_AT", booted.as_str()),
        ("THIRDSHIFT_TEST_SUSPENDED_SECONDS", "0"),
    ];
    assert_eq!(
        missed_row(&scenario, &off),
        None,
        "off until ninety minutes ago"
    );
    let asleep = [
        (
            "THIRDSHIFT_TEST_BOOTED_AT",
            &*(chrono::Local::now() - chrono::TimeDelta::days(2)).to_rfc3339(),
        ),
        ("THIRDSHIFT_TEST_SUSPENDED_SECONDS", "14400"),
    ];
    assert_eq!(
        missed_row(&scenario, &asleep),
        None,
        "asleep four of the five hours"
    );
}

#[test]
fn a_tick_running_now_holds_back_the_ticks_skipped_behind_it() {
    let scenario = scenario(CONFIG);
    crontab_is(&scenario, &format!("{HOURLY}\n"));
    write_fleet_file(&scenario, "last-tick", &format!("{}\n", ago(5 * 60)));
    entries_seen_at(
        &scenario,
        &[HOURLY],
        chrono::Local::now() - chrono::TimeDelta::days(1),
    );
    let host = up_two_days();
    let host = env(&host);
    assert!(missed_row(&scenario, &host).is_some(), "five ticks missed");
    // A tick started four and a half hours ago, in this test's process, still runs.
    let started = chrono::Local::now() - chrono::TimeDelta::minutes(4 * 60 + 30);
    let stat = fs::read_to_string(format!("/proc/{}/stat", std::process::id())).unwrap();
    let ticks = stat
        .rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap()
        .to_owned();
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    let name = format!("steward-{}", started.format("%Y%m%dT%H%M%S%z"));
    let record = json!({
        "version": 2, "kind": "Steward tick", "repository": null, "name": name,
        "issue": null, "hostname": "factory", "process_id": std::process::id(),
        "process_start": format!("{}:{ticks}", boot.trim()),
        "harness": "claude", "model": null, "effort": null,
        "started_at": started.to_rfc3339(), "ended_at": null,
        "stages": [], "session_log": null, "outcome": null,
        "issue_branch": null, "pull_request": null
    });
    let path = scenario.path(&format!("{MACHINE}/{name}.command.json"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, record.to_string()).unwrap();

    assert_eq!(
        missed_row(&scenario, &host),
        None,
        "one tick missed before it started"
    );
}

#[test]
fn cron_jobs_list_a_steward_entry_for_the_machine_and_say_when_its_schedule_cannot_be_read() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "last-tick", &format!("{}\n", ago(10 * 60)));
    crontab_is(
        &scenario,
        "0 * * * * cd ~/work/widgets && thirdshift steward\n@reboot thirdshift steward\n",
    );
    entries_seen_at(
        &scenario,
        &[
            "0 * * * * cd ~/work/widgets && thirdshift steward",
            "@reboot thirdshift steward",
        ],
        chrono::Local::now() - chrono::TimeDelta::days(1),
    );
    let host = up_two_days();
    let host = env(&host);
    assert!(
        missed_row(&scenario, &host).is_some(),
        "the readable entry's ticks still count"
    );

    let json = scenario.run(&["cronjobs", "--json"]);
    assert_eq!(json.code, Some(0), "{}", json.stderr);
    let jobs: Value = serde_json::from_str(&json.stdout).unwrap();
    let jobs = jobs["jobs"].as_array().unwrap();
    for job in jobs {
        assert_eq!(job["command_kind"], "Steward tick", "{job:#}");
        assert_eq!(job["repository"], Value::Null, "{job:#}");
    }
    assert_eq!(jobs[0].get("schedule_note"), None, "{:#}", jobs[0]);
    let note = "thirdshift can't read this schedule (it runs only when the machine starts), \
                so Needs you can't tell when this steward misses ticks";
    assert_eq!(jobs[1]["schedule_note"], note, "{:#}", jobs[1]);
    let text = scenario.run(&["cronjobs"]);
    assert_eq!(
        text.stdout.lines().take(4).collect::<Vec<_>>(),
        [
            "Other",
            "0 * * * *  cd ~/work/widgets && thirdshift steward",
            "@reboot  thirdshift steward",
            &format!("  {note}"),
        ],
        "{}",
        text.stdout
    );

    crontab_is(
        &scenario,
        "@reboot thirdshift steward
",
    );
    assert_eq!(
        missed_row(&scenario, &host),
        None,
        "only an unreadable schedule"
    );
}

#[test]
fn an_unreadable_second_entry_does_not_hide_an_hourly_one_that_missed_its_ticks() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "last-tick", &format!("{}\n", ago(5 * 60)));
    crontab_is(
        &scenario,
        &format!("{HOURLY}\n@reboot thirdshift steward\n"),
    );
    entries_seen_at(
        &scenario,
        &[HOURLY],
        chrono::Local::now() - chrono::TimeDelta::days(1),
    );
    let host = up_two_days();
    let host = env(&host);
    let row = missed_row(&scenario, &host).expect("the hourly entry missed five ticks");
    assert_eq!(row["needs_you_kind"], "missed", "{row:#}");
}

/// The Fleet check lists Needs you rows by what `show` and `dismiss` take;
/// the steward's own missed ticks have no such selector, so it leaves them out.
#[test]
fn adding_an_unreadable_entry_keeps_prior_missed_ticks() {
    let scenario = scenario(CONFIG);
    write_fleet_file(&scenario, "last-tick", &format!("{}\n", ago(5 * 60)));
    crontab_is(&scenario, &format!("{HOURLY}\n"));
    entries_seen_at(
        &scenario,
        &[HOURLY],
        chrono::Local::now() - chrono::TimeDelta::days(1),
    );
    let host = up_two_days();
    let host = env(&host);
    assert!(missed_row(&scenario, &host).is_some());

    crontab_is(
        &scenario,
        &format!("{HOURLY}\n@reboot thirdshift steward\n"),
    );

    assert!(missed_row(&scenario, &host).is_some());
}

#[test]
fn a_failed_checkpoint_write_keeps_the_last_completed_tick() {
    let scenario = scenario(CONFIG);
    let previous = format!("{}\n", ago(5 * 60));
    write_fleet_file(&scenario, "last-tick", &previous);
    write_fleet_file(&scenario, "fleet.md", "# Fleet\n");
    fs::create_dir(scenario.path(&format!("{FLEET}/last-tick-ended"))).unwrap();
    scenario.agent_does(&returns("true", &quiet()));

    let failed = scenario.run(&["steward"]);

    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    assert_eq!(
        fleet_file(&scenario, "last-tick").as_deref(),
        Some(previous.as_str())
    );
}

#[test]
fn the_fleet_check_leaves_out_the_stewards_own_missed_ticks() {
    let scenario = scenario(CONFIG);
    crontab_is(&scenario, &format!("{HOURLY}\n"));
    write_fleet_file(&scenario, "last-tick", &format!("{}\n", ago(5 * 60)));
    entries_seen_at(
        &scenario,
        &[HOURLY],
        chrono::Local::now() - chrono::TimeDelta::days(1),
    );
    let host = up_two_days();
    let host = env(&host);
    assert!(missed_row(&scenario, &host).is_some(), "five ticks missed");

    let check = scenario.run_with_env(&["steward", "--check", "--json"], &host);

    let check: Value =
        serde_json::from_str(&check.stdout).unwrap_or_else(|_| panic!("{}", check.stderr));
    assert_eq!(check["needs_you"]["state"], "read", "{check:#}");
    assert!(
        !check.to_string().contains("steward:missed-ticks"),
        "{check:#}"
    );
}

#[test]
fn a_check_reads_the_activity_cutoff_and_missed_ticks_the_completion_start_changing_neither() {
    let paired = format!(
        "{CONFIG}\n[[console.fleet]]\nname = 'west'\naddress = 'http://west.example.test'\n"
    );
    let scenario = scenario(&paired);
    crontab_is(&scenario, &format!("{HOURLY}\n"));
    entries_seen_at(
        &scenario,
        &[HOURLY],
        chrono::Local::now() - chrono::TimeDelta::days(1),
    );
    let host = up_two_days();
    let host = env(&host);
    let now = chrono::Local::now();
    let at = |minutes: i64| now - chrono::TimeDelta::minutes(minutes);
    let shown = |minutes: i64| at(minutes).format("%Y-%m-%d %H:%M:%S").to_string();
    let iso = |minutes: i64| at(minutes).format("%Y-%m-%dT%H:%M:%S").to_string();
    // Three distinct times: the mirror, the Activity cutoff and the start.
    let mirror = format!("{}\n", shown(7 * 60));
    let (cutoff, started) = (shown(6 * 60), shown(5 * 60));
    let record = json!({"at": (at(5 * 60) + chrono::TimeDelta::seconds(30)).to_rfc3339(),
        "suspended_seconds": 0, "started": iso(5 * 60), "activity_after": iso(6 * 60)})
    .to_string();
    let legacy =
        r#"{"west":{"address":"http://west.example.test","through":"2000-01-01T00:00:00"}}"#;
    write_fleet_file(&scenario, "last-tick", &mirror);
    write_fleet_file(&scenario, "last-tick-ended", &record);
    write_fleet_file(&scenario, "machine-activity.json", legacy);
    let activity = scenario.path("home/.thirdshift/logs/acme/widgets/activity.log");
    fs::create_dir_all(activity.parent().unwrap()).unwrap();
    fs::write(
        &activity,
        format!(
            "{} Ticket run #4 failed: before the Activity cutoff\n\
             {} Ticket run #5 failed: after the Activity cutoff\n",
            shown(6 * 60 + 30),
            shown(6 * 60 - 30)
        ),
    )
    .unwrap();

    let text = scenario.run_with_env(&["steward", "--check"], &host);
    assert!(
        text.stdout
            .contains(&format!("since the Activity checkpoint at {cutoff}")),
        "{}",
        text.stdout
    );
    let json = scenario.run_with_env(&["steward", "--check", "--json"], &host);
    let check: Value =
        serde_json::from_str(&json.stdout).unwrap_or_else(|_| panic!("{}", json.stderr));
    assert_eq!(
        check["since"],
        json!({"at": cutoff, "last_tick": true}),
        "{check:#}"
    );
    let lines: Vec<_> = check["activity"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["text"].as_str().unwrap())
        .collect();
    assert_eq!(lines, ["Ticket run #5 failed: after the Activity cutoff"]);
    assert_eq!(check["machines"][0]["name"], "west", "{check:#}");

    let row = missed_row(&scenario, &host).expect("five ticks missed");
    assert_eq!(row["last_tick"], started.as_str(), "{row:#}");

    for (name, text) in [
        ("last-tick-ended", record.as_str()),
        ("last-tick", mirror.as_str()),
        ("machine-activity.json", legacy),
    ] {
        assert_eq!(fleet_file(&scenario, name).as_deref(), Some(text), "{name}");
    }
}
