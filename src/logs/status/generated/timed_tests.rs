//! The timed rows without a Command, observed at fixed capture times around
//! each threshold: a Reservation's 24-hour crossing and the missed Steward
//! ticks' grace deadline.
//!
//! Each test runs in a child test process of its own, whose `PATH` holds a
//! fake `crontab` reading `$HOME/crontab`, and whose clock is UTC on a
//! machine booted the day before that never slept.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{FirstSeen, Timed};
use crate::config::UserConfig;
use crate::logs::reading::Snapshot;

const FIXTURE: &str = "THIRDSHIFT_TIMED_ROWS_FIXTURE";
const HOURLY: &str = "0 * * * * thirdshift steward >> ~/steward.log 2>&1";
const DAILY: &str = "30 6 * * * thirdshift steward >> ~/steward.log 2>&1";

/// The fixture root inside the child process. In the parent, runs the
/// calling test in a child and returns `None`.
fn isolated() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os(FIXTURE) {
        return Some(root.into());
    }
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    fs::create_dir(&bin).unwrap();
    fs::create_dir(root.path().join("home")).unwrap();
    fs::create_dir(root.path().join("logs")).unwrap();
    let crontab = bin.join("crontab");
    fs::write(
        &crontab,
        "#!/bin/sh\n[ \"$1\" = -l ] || exit 99\ncat \"$HOME/crontab\"\n",
    )
    .unwrap();
    fs::set_permissions(&crontab, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(FIXTURE, root.path())
        .env("HOME", root.path().join("home"))
        .env("PATH", path)
        .env("TZ", "UTC")
        .env("THIRDSHIFT_TEST_BOOTED_AT", "2026-12-14T00:00:00+00:00")
        .env("THIRDSHIFT_TEST_SUSPENDED_SECONDS", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    None
}

fn config(root: &Path) -> UserConfig {
    let mut config = UserConfig::parse("", &root.join("config.toml"), root).unwrap();
    config.logs_dir = root.join("logs");
    config
}

fn at(text: &str) -> DateTime<Local> {
    Local
        .from_local_datetime(&NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f").unwrap())
        .unwrap()
}

fn observe(root: &Path, now: &str, first_seen: FirstSeen) -> Timed {
    let config = config(root);
    let snapshot = Snapshot::for_user(&config, at(now)).unwrap();
    Timed::observe(&config, &snapshot, first_seen)
}

fn selectors(timed: &Timed) -> Vec<String> {
    timed
        .reservations()
        .iter()
        .map(|row| row.selector().to_owned())
        .collect()
}

fn owner(host: &str, started: Option<&str>) -> serde_json::Value {
    json!({"host": host, "launch": "/srv/widgets", "process": 42, "started": started})
}

/// Retain three reservations that blocked work on `acme/widgets`: one held
/// since `started` by a host this one can't test, one whose owner is this
/// host, and one whose start isn't known. Returns the first's selector.
fn reservations(root: &Path, started: &str) -> String {
    let here = crate::host::name().unwrap();
    let pid = std::process::id();
    let local = json!({
        "host": here,
        "launch": "/srv/widgets",
        "process": pid,
        "started": "2026-12-01T08:00:00Z",
        "process_identity": crate::logs::process_identity::start(pid).unwrap(),
    });
    let observation = |number: u32, owner| {
        json!({
            "reference": format!("refs/thirdshift/reservations/{number}"),
            "sha": format!("{number:040}"),
            "owner": owner,
        })
    };
    let directory = root.join("logs/acme/widgets");
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("reservations.json"),
        json!({
            "repository": "acme/widgets",
            "launch": "/srv/widgets",
            "observations": [
                observation(7, owner("elsewhere.invalid", Some(started))),
                observation(8, local),
                observation(9, owner("elsewhere.invalid", None)),
            ],
        })
        .to_string(),
    )
    .unwrap();
    // Its Dismissal names the stored identity of that exact ref and SHA.
    format!(
        "reservation:{:x}",
        Sha256::digest(format!(
            "acme/widgets\0refs/thirdshift/reservations/7\0{:040}",
            7
        ))
    )
}

fn crontab(root: &Path, lines: &[&str]) {
    fs::write(root.join("home/crontab"), lines.join("\n") + "\n").unwrap();
}

fn entries_seen(root: &Path) -> PathBuf {
    root.join("logs")
        .join(crate::logs::MACHINE)
        .join("steward-entries.json")
}

/// Status first read the crontab's `entries` at `seen`, in the record's
/// older shape that kept one time for all of them.
fn seen_at(root: &Path, entries: &[&str], seen: &str) {
    let path = entries_seen(root);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        json!({"entries": entries, "seen": {"at": seen, "suspended_seconds": 0}}).to_string(),
    )
    .unwrap();
}

#[test]
fn a_reservation_is_due_only_once_held_strictly_over_a_day() {
    let Some(root) = isolated() else { return };
    let selector = reservations(&root, "2026-12-14T12:00:00Z");

    let crossing = observe(&root, "2026-12-15 12:00:00", FirstSeen::ReadOnly);
    assert!(selectors(&crossing).is_empty(), "exactly a day is not over");
    assert_eq!(crossing.next_change(), Some(at("2026-12-15 12:00:00.001")));

    let after = observe(&root, "2026-12-15 12:00:00.001", FirstSeen::ReadOnly);
    assert_eq!(selectors(&after), [selector]);
    assert_eq!(after.next_change(), None, "only the due one could change");
    let row = &after.reservations()[0];
    assert_eq!(row.started_at(), "2026-12-14T12:00:00+00:00");
    assert_eq!(
        row.to_value()["release_command"],
        "git -C '/srv/widgets' push --no-verify --force-with-lease=\
         refs/thirdshift/reservations/7:0000000000000000000000000000000000000007 \
         origin :refs/thirdshift/reservations/7"
    );
    assert!(row.dismissal().is_none());
}

#[test]
fn missed_ticks_are_due_at_the_third_ticks_grace_deadline() {
    let Some(root) = isolated() else { return };
    crontab(&root, &[HOURLY]);
    // Ticks due at eleven, twelve and one, none completing.
    seen_at(&root, &[HOURLY], "2026-12-15T10:20:00+00:00");

    let before = observe(&root, "2026-12-15 13:00:59.999", FirstSeen::ReadOnly);
    assert!(before.missed_ticks().is_none());
    assert_eq!(before.next_change(), Some(at("2026-12-15 13:01:00")));

    let deadline = observe(&root, "2026-12-15 13:01:00", FirstSeen::ReadOnly);
    let row = deadline.missed_ticks().expect("three ticks missed");
    assert_eq!(row.selector(), "steward:missed-ticks");
    assert_eq!(row.started_at(), "2026-12-15T10:20:00+00:00");
    assert_eq!(row.to_value()["schedule"], "0 * * * *");
    assert_eq!(row.to_value()["last_tick"], json!(null));
    assert_eq!(deadline.next_change(), None);
}

#[test]
fn the_earliest_of_both_kinds_wakes_the_console() {
    let Some(root) = isolated() else { return };
    reservations(&root, "2026-12-14T12:00:00Z");
    crontab(&root, &[HOURLY]);
    seen_at(&root, &[HOURLY], "2026-12-15T10:20:00+00:00");

    let reservation_first = observe(&root, "2026-12-15 11:30:00", FirstSeen::ReadOnly);
    assert_eq!(
        reservation_first.next_change(),
        Some(at("2026-12-15 12:00:00.001"))
    );

    let ticks_next = observe(&root, "2026-12-15 12:30:00", FirstSeen::ReadOnly);
    assert_eq!(ticks_next.reservations().len(), 1);
    assert_eq!(ticks_next.next_change(), Some(at("2026-12-15 13:01:00")));

    // A reservation crossing after the ticks' deadline leaves the ticks
    // first, until the steward's entries were first read later still.
    reservations(&root, "2026-12-14T14:00:00Z");
    let later = observe(&root, "2026-12-15 12:30:00", FirstSeen::ReadOnly);
    assert!(later.reservations().is_empty());
    assert_eq!(later.next_change(), Some(at("2026-12-15 13:01:00")));
    seen_at(&root, &[HOURLY], "2026-12-15T12:20:00+00:00");
    let reservation_again = observe(&root, "2026-12-15 12:30:00", FirstSeen::ReadOnly);
    assert_eq!(
        reservation_again.next_change(),
        Some(at("2026-12-15 14:00:00.001"))
    );
}

#[test]
fn a_read_only_observation_records_no_steward_entries() {
    let Some(root) = isolated() else { return };
    crontab(&root, &[HOURLY]);
    let path = entries_seen(&root);

    let fresh = observe(&root, "2026-12-15 10:20:00", FirstSeen::ReadOnly);
    assert!(!path.exists(), "nothing recorded");
    // Unrecorded entries count as first read at the capture time.
    assert_eq!(fresh.next_change(), Some(at("2026-12-15 13:01:00")));

    seen_at(&root, &[HOURLY], "2026-12-15T10:20:00+00:00");
    let before = fs::read(&path).unwrap();
    crontab(&root, &[HOURLY, DAILY]);
    let changed = observe(&root, "2026-12-15 13:01:00", FirstSeen::ReadOnly);
    assert_eq!(fs::read(&path).unwrap(), before, "byte-for-byte intact");
    assert!(
        changed.missed_ticks().is_some(),
        "the unchanged entry keeps its first read"
    );

    observe(&root, "2026-12-15 13:01:00", FirstSeen::Record);
    let recorded: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(recorded[HOURLY]["at"], "2026-12-15T10:20:00Z");
    assert_eq!(recorded[DAILY]["at"], "2026-12-15T13:01:00Z");
    assert_eq!(recorded[DAILY]["suspended_seconds"], 0);
}
