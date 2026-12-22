//! Origin reservation recovery through scheduled Passes and the shared Inbox.
mod support;

use std::process::{Command, Output};
use support::Scenario;

const REFERENCES: [&str; 4] = [
    "refs/heads/thirdshift/pickup/7",
    "refs/heads/thirdshift/pickup/ci-red",
    "refs/thirdshift/reservations/8",
    "refs/thirdshift/reservations/release",
];

fn hostname() -> String {
    let output = std::process::Command::new("hostname").output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn dead_pid() -> u32 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

fn reserve(scenario: &Scenario, reference: &str, host: &str, pid: u32, started: &str) -> String {
    let owner = format!("{host}Launch: /old/checkout\nProcess: {pid}\nStarted: {started}");
    reserve_with_owner(scenario, reference, &owner)
}

fn reserve_with_owner(scenario: &Scenario, reference: &str, owner: &str) -> String {
    let tree = scenario.launch_git(&["mktree"]);
    let message = format!("thirdshift Pickup reservation for test\n\n{owner}");
    let sha = scenario.launch_git(&["commit-tree", tree.trim(), "-m", &message]);
    scenario.launch_git(&[
        "push",
        "-q",
        "origin",
        &format!("{}:{reference}", sha.trim()),
    ]);
    sha.trim().into()
}

fn linux_identity(pid: u32) -> (String, u64) {
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    (
        boot_id.trim().to_owned(),
        support::linux_process_start_ticks(pid),
    )
}

fn reserve_local(
    scenario: &Scenario,
    reference: &str,
    pid: u32,
    started: &str,
    boot_id: &str,
    ticks: u64,
) -> String {
    reserve_with_owner(
        scenario,
        reference,
        &format!(
            "Host: {}\nProcess: {pid}\nStarted: {started}\nProcess identity: {boot_id}:{ticks}",
            hostname()
        ),
    )
}

fn pickup_through(scenario: &Scenario, wrapper: &mut Command) -> Output {
    let pickup = scenario.command(&["pickup"]);
    wrapper
        .arg(pickup.get_program())
        .args(pickup.get_args())
        .current_dir(pickup.get_current_dir().unwrap())
        .env_clear()
        .envs(
            pickup
                .get_envs()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        )
        .output()
        .unwrap()
}

#[test]
fn a_pickup_reservation_records_its_commands_linux_process_identity() {
    let scenario = Scenario::new();
    scenario.issue_is(7, "OPEN");
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.agent_does(&format!(
        "touch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.1; done\nexit 3\n",
        scenario.path("started").display(),
        scenario.path("release").display(),
    ));
    let held = scenario.run_until(&["pickup"], &[], "started");
    let commit = scenario.origin_git(&["show", "-s", "--format=%B", REFERENCES[0]]);
    let pid = commit
        .lines()
        .find_map(|line| line.strip_prefix("Process: "))
        .unwrap()
        .parse()
        .unwrap();
    let (boot_id, ticks) = linux_identity(pid);
    let identity = format!("Process identity: {boot_id}:{ticks}");
    assert!(commit.lines().any(|line| line == identity), "{commit}");

    std::fs::write(scenario.path("release"), "").unwrap();
    held.finish();
}

#[test]
fn pickup_rejects_unreadable_identity_before_publication() {
    let scenario = Scenario::new();
    scenario.issue_is(7, "OPEN");
    scenario.issue_labelled(7, &["ready-for-agent"]);
    scenario.agent_does("exit 3\n");
    let capture = scenario.path("reservation-commit");
    scenario.repo_has_hook(
        &scenario.origin_dir(),
        "pre-receive",
        &format!(
            r#"#!/bin/sh
while read -r old new ref; do
    if [ "$ref" = refs/heads/thirdshift/pickup/7 ] && [ "$new" != 0000000000000000000000000000000000000000 ]; then
        git show -s --format=%B "$new" > '{}'
    fi
done
exit 0
"#,
            capture.display()
        ),
    );

    let empty_boot_id = scenario.path("empty-boot-id");
    std::fs::write(&empty_boot_id, "").unwrap();
    let result = pickup_through(
        &scenario,
        Command::new("bwrap").args([
            "--bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--ro-bind",
            empty_boot_id.to_str().unwrap(),
            "/proc/sys/kernel/random/boot_id",
            "--",
        ]),
    );
    let stderr = String::from_utf8_lossy(&result.stderr);

    assert!(
        !capture.exists(),
        "published reservation without a boot ID: {stderr}"
    );
    assert!(
        scenario.claude_calls().is_empty(),
        "Pickup dispatched an agent"
    );
    assert!(!result.status.success(), "{stderr}");
    assert!(
        stderr.contains("could not read Linux process identity for reservation"),
        "{stderr}"
    );
}

#[test]
fn a_clock_step_cannot_release_a_matching_live_linux_owner() {
    let scenario = Scenario::new();
    let reference = REFERENCES[0];
    let pid = std::process::id();
    let (boot_id, ticks) = linux_identity(pid);
    let boot = std::fs::read_to_string("/proc/stat").unwrap();
    let boot_seconds: i64 = boot
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .unwrap()
        .parse()
        .unwrap();
    // Offset the recorded wall time instead of changing the machine clock.
    let started = chrono::DateTime::from_timestamp(boot_seconds - 120, 0).unwrap();
    let sha = reserve_local(
        &scenario,
        reference,
        pid,
        &started.to_string(),
        &boot_id,
        ticks,
    );

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario
            .launch_git(&["ls-remote", "origin", reference])
            .trim(),
        format!("{sha}\t{reference}"),
        "clock step released the live reservation: {}",
        result.stderr
    );
}

#[test]
#[ignore = "requires permission to configure a Linux time namespace"]
fn a_pass_keeps_a_live_owner_in_another_time_namespace() {
    let scenario = Scenario::new();
    let pid = std::process::id();
    let (boot_id, ticks) = linux_identity(pid);
    let started = chrono::Utc::now().to_rfc3339();
    let reference = REFERENCES[0];
    let sha = reserve_local(&scenario, reference, pid, &started, &boot_id, ticks);
    let result = pickup_through(
        &scenario,
        Command::new("unshare").args(["--time", "--fork", "--boottime", "60", "--"]),
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        scenario
            .launch_git(&["ls-remote", "origin", reference])
            .trim(),
        format!("{sha}\t{reference}")
    );
}

#[test]
fn a_pass_releases_dead_local_owners_of_every_reservation_kind_and_logs_the_blocked_work() {
    let scenario = Scenario::new();
    let host = format!("Host: {}\n", hostname());
    let pid = dead_pid();
    let started = chrono::Utc::now().to_rfc3339();
    for reference in REFERENCES {
        reserve(&scenario, reference, &host, pid, &started);
    }

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let activity =
        std::fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    for reference in REFERENCES {
        assert!(
            scenario
                .launch_git(&["ls-remote", "--refs", "origin", reference])
                .is_empty(),
            "dead owner still holds {reference}: {}",
            result.stderr
        );
        for log in [&result.stderr, &activity] {
            assert!(
                log.contains(&format!("released orphaned reservation {reference}")),
                "{log}"
            );
            assert!(log.contains(&format!("Process: {pid}")), "{log}");
            assert!(log.contains(&format!("Started: {started}")), "{log}");
        }
    }
    assert!(activity.contains("Base branch CI"), "{activity}");
    assert!(activity.contains("Release run"), "{activity}");
}

#[test]
fn an_unreadable_inbox_observation_does_not_prevent_orphan_recovery() {
    let scenario = Scenario::new();
    reserve(
        &scenario,
        REFERENCES[0],
        &format!("Host: {}\n", hostname()),
        dead_pid(),
        &chrono::Utc::now().to_rfc3339(),
    );
    let root = scenario.path("home/.thirdshift/logs/acme/widgets");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("reservations.json"), "invalid JSON").unwrap();

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        scenario
            .launch_git(&["ls-remote", "origin", REFERENCES[0]])
            .is_empty(),
        "{}",
        result.stderr
    );
    assert!(result.stderr.contains("warning:"), "{}", result.stderr);
}

fn reservation_rows(scenario: &Scenario) -> Vec<serde_json::Value> {
    let result = scenario.run(&["status", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let status: serde_json::Value = serde_json::from_str(&result.stdout).unwrap();
    status["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["source"] == "reservation")
        .cloned()
        .collect()
}

#[test]
fn an_old_untestable_reservation_that_skips_work_waits_for_manual_release_and_can_be_dismissed() {
    for (host, pid) in [
        ("Host: retired-host\n".to_owned(), dead_pid()),
        (String::new(), dead_pid()),
        (format!("Host: {}\n", hostname()), std::process::id()),
    ] {
        let scenario = Scenario::new();
        scenario.issue_is(7, "OPEN");
        scenario.issue_labelled(7, &["ready-for-agent"]);
        let started = (chrono::Utc::now() - chrono::Duration::hours(25)).to_rfc3339();
        let reference = REFERENCES[0];
        let sha = reserve(&scenario, reference, &host, pid, &started);

        let skipped = scenario.run(&["pickup"]);
        assert_eq!(skipped.code, Some(0), "{}", skipped.stderr);
        assert!(
            skipped.stderr.contains("reserved by another run"),
            "{}",
            skipped.stderr
        );
        let skipped_again = scenario.run(&["pickup"]);
        assert_eq!(skipped_again.code, Some(0), "{}", skipped_again.stderr);
        let rows = reservation_rows(&scenario);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["group"], "needs you");
        assert_eq!(rows[0]["reservation"]["reference"], reference);
        assert_eq!(rows[0]["reservation"]["sha"], sha);
        // The version 2 shape: no issue, and a Dismissal that is null until one is made.
        assert!(rows[0].get("issue").is_none(), "{rows:?}");
        assert!(rows[0]["dismissal"].is_null(), "{rows:?}");
        assert!(
            rows[0]["release_command"]
                .as_str()
                .unwrap()
                .contains(&format!("--force-with-lease={reference}:{sha}"))
        );
        let selector = rows[0]["selector"].as_str().unwrap();
        let dismissed = scenario.run(&["dismiss", selector, "--json"]);
        assert_eq!(dismissed.code, Some(0), "{}", dismissed.stderr);
        let rows = reservation_rows(&scenario);
        assert_eq!(rows[0]["group"], "resolved");
        let undo = scenario.run(&["dismiss", selector, "--undo", "--json"]);
        assert_eq!(undo.code, Some(0), "{}", undo.stderr);
        assert_eq!(reservation_rows(&scenario)[0]["group"], "needs you");

        if host.is_empty() {
            let replacement = scenario.origin_git(&["rev-parse", "main"]);
            scenario.origin_git(&["update-ref", reference, replacement.trim(), &sha]);
        } else {
            scenario.origin_git(&["update-ref", "-d", reference, &sha]);
        }
        assert!(reservation_rows(&scenario).is_empty());
    }
}

#[test]
fn live_local_foreign_legacy_and_young_owners_are_retained_without_an_inbox_warning() {
    for (host, pid, started) in [
        (
            format!("Host: {}\n", hostname()),
            std::process::id(),
            chrono::Utc::now().to_rfc3339(),
        ),
        (
            "Host: remote\n".into(),
            dead_pid(),
            chrono::Utc::now().to_rfc3339(),
        ),
        (String::new(), dead_pid(), chrono::Utc::now().to_rfc3339()),
    ] {
        let scenario = Scenario::new();
        scenario.issue_labelled(7, &["ready-for-agent"]);
        let sha = reserve(&scenario, REFERENCES[0], &host, pid, &started);
        let result = scenario.run(&["pickup"]);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert_eq!(
            scenario.origin_git(&["rev-parse", REFERENCES[0]]).trim(),
            sha
        );
        assert!(reservation_rows(&scenario).is_empty());
    }
}

#[test]
fn pid_reuse_and_reboot_release_reservations_even_when_started_appears_in_the_future() {
    let scenario = Scenario::new();
    let pid = std::process::id();
    let (boot_id, ticks) = linux_identity(pid);
    let other_boot = if boot_id == "9265d3ff-46ed-4d31-905c-3ebc43048758" {
        "33b2e274-622e-44cd-b96c-94890dbe77b5"
    } else {
        "9265d3ff-46ed-4d31-905c-3ebc43048758"
    };
    // A backward clock step can put the recorded Started after both the boot
    // and the process currently using this PID.
    let started = (chrono::Utc::now() + chrono::Duration::minutes(2)).to_rfc3339();
    reserve_local(&scenario, REFERENCES[0], pid, &started, &boot_id, ticks - 1);
    reserve_local(&scenario, REFERENCES[1], pid, &started, other_boot, ticks);

    let result = scenario.run(&["pickup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    for reference in &REFERENCES[..2] {
        assert!(
            scenario
                .launch_git(&["ls-remote", "origin", reference])
                .is_empty(),
            "{reference}: {}",
            result.stderr
        );
    }
}

#[test]
fn a_moved_reservation_loses_its_release_lease_and_warns_without_deleting_the_new_owner() {
    let scenario = Scenario::new();
    let reference = REFERENCES[0];
    let pid = std::process::id();
    let (boot_id, ticks) = linux_identity(pid);
    let old = reserve_local(
        &scenario,
        reference,
        pid,
        &chrono::Utc::now().to_rfc3339(),
        &boot_id,
        ticks + 1,
    );
    let replacement = scenario.origin_git(&["rev-parse", "main"]);
    let git = std::process::Command::new("which")
        .arg("git")
        .output()
        .unwrap();
    let git = String::from_utf8(git.stdout).unwrap();
    support::write_executable(
        &scenario.path("bin/git"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*--force-with-lease={reference}:{old}*)\n  '{}' --git-dir '{}' update-ref '{reference}' '{}' '{old}' || exit $?\n;;\nesac\nexec '{}' \"$@\"\n",
            git.trim(),
            scenario.origin_dir().display(),
            replacement.trim(),
            git.trim()
        ),
    );
    let result = scenario.run(&["pickup"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.origin_git(&["rev-parse", reference]), replacement);
    assert!(
        result
            .stderr
            .contains("warning: could not release orphaned reservation"),
        "{}",
        result.stderr
    );
    let activity =
        std::fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert!(
        activity.contains("warning: could not release orphaned reservation"),
        "{activity}"
    );
}

#[test]
fn every_command_limited_pass_and_the_review_author_pass_recovers_before_selecting_work() {
    for args in [
        vec!["fix", "base", "main"],
        vec!["review", "--author", "alice"],
        vec!["triage"],
        vec!["architect"],
        vec!["secure"],
    ] {
        let scenario = Scenario::new();
        if matches!(args[0], "architect" | "secure") {
            scenario.issue_is(9, "OPEN");
            scenario.issue_labelled(9, &["ready-for-agent"]);
        }
        reserve(
            &scenario,
            REFERENCES[0],
            &format!("Host: {}\n", hostname()),
            dead_pid(),
            &chrono::Utc::now().to_rfc3339(),
        );
        let result = scenario.run(&args);
        assert_eq!(result.code, Some(0), "{args:?}: {}", result.stderr);
        assert!(
            scenario
                .launch_git(&["ls-remote", "origin", REFERENCES[0]])
                .is_empty(),
            "{args:?}: {}",
            result.stderr
        );
    }
}
