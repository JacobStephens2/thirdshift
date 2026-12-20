use super::*;
use crate::config::UserConfig;
use crate::steward::activity::LocalRead;
use crate::steward::check::Section;

fn time(text: &str) -> NaiveDateTime {
    text.parse().unwrap()
}

fn record(directory: &Path, json: serde_json::Value) {
    fs::write(directory.join(TICK_ENDED), json.to_string()).unwrap();
}

fn published(directory: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(directory.join(TICK_ENDED)).unwrap()).unwrap()
}

#[test]
fn each_projection_answers_its_own_question_from_the_same_files() {
    let fleet = tempfile::tempdir().unwrap();
    let directory = fleet.path();
    record(
        directory,
        serde_json::json!({"at": "2026-12-15T10:01:00Z", "suspended_seconds": 7,
            "started": "2026-12-15T10:00:00", "activity_after": "2026-12-15T09:59:58"}),
    );
    fs::write(directory.join(LAST_TICK), "2026-12-15 08:00:00\n").unwrap();

    let completion = Completion::read(directory);
    let cutoff = completion.activity_cutoff().unwrap().unwrap();
    assert_eq!(cutoff.at, time("2026-12-15T09:59:58"));
    assert!(matches!(cutoff.stored, Stored::Checkpoint));
    let tick = completion.completed_tick();
    assert_eq!(tick.started, Some(time("2026-12-15T10:00:00")));
    assert_eq!(tick.ended.unwrap().suspended_seconds, Some(7));

    // An older record holds only the end: both fall back to the mirror.
    record(
        directory,
        serde_json::json!({"at": "2026-12-15T10:01:00Z", "suspended_seconds": 7}),
    );
    let completion = Completion::read(directory);
    let cutoff = completion.activity_cutoff().unwrap().unwrap();
    assert_eq!(cutoff.at, time("2026-12-15T08:00:00"));
    assert!(matches!(cutoff.stored, Stored::Mirror));
    assert_eq!(
        completion.completed_tick().started,
        Some(time("2026-12-15T08:00:00"))
    );
}

#[test]
fn a_damaged_record_or_mirror_matters_only_where_it_is_consulted() {
    let fleet = tempfile::tempdir().unwrap();
    let directory = fleet.path();
    fs::write(directory.join(TICK_ENDED), "{\n").unwrap();
    fs::write(directory.join(LAST_TICK), "2026-12-15 08:00:00\n").unwrap();

    let completion = Completion::read(directory);
    let cutoff = completion.activity_cutoff().unwrap().unwrap();
    assert_eq!(cutoff.at, time("2026-12-15T08:00:00"));
    let tick = completion.completed_tick();
    assert_eq!(tick.started, Some(time("2026-12-15T08:00:00")));
    assert!(tick.ended.is_none());
    assert!(Completion::for_tick(directory).is_err());

    fs::remove_file(directory.join(LAST_TICK)).unwrap();
    let error = Completion::read(directory).activity_cutoff().unwrap_err();
    assert!(
        format!("{error:#}").contains("invalid completion"),
        "{error:#}"
    );

    // A decoded record with its own cutoff never consults a bad mirror.
    fs::write(directory.join(LAST_TICK), "yesterday\n").unwrap();
    record(
        directory,
        serde_json::json!({"at": "2026-12-15T10:01:00Z", "suspended_seconds": 0,
            "started": "2026-12-15T10:00:00", "activity_after": "2026-12-15T09:59:58"}),
    );
    let (completion, _) = Completion::for_tick(directory).unwrap();
    assert!(completion.activity_cutoff().is_ok());
    record(
        directory,
        serde_json::json!({"at": "2026-12-15T10:01:00Z", "suspended_seconds": 0,
            "started": "2026-12-15T10:00:00"}),
    );
    let (completion, _) = Completion::for_tick(directory).unwrap();
    let error = completion.activity_cutoff().unwrap_err();
    assert!(format!("{error:#}").contains("last-tick"), "{error:#}");
    assert_eq!(
        completion.completed_tick().started,
        Some(time("2026-12-15T10:00:00"))
    );

    // A directory holds no completion.
    fs::remove_file(directory.join(TICK_ENDED)).unwrap();
    fs::create_dir(directory.join(TICK_ENDED)).unwrap();
    fs::remove_file(directory.join(LAST_TICK)).unwrap();
    let (completion, _) = Completion::for_tick(directory).unwrap();
    assert!(completion.activity_cutoff().unwrap().is_none());
}

#[test]
fn an_unread_local_window_keeps_its_saved_cutoff_or_the_recovery_hour() {
    let home = tempfile::tempdir().unwrap();
    let config = UserConfig::parse("", &home.path().join("config.toml"), home.path()).unwrap();
    let broken = config.logs_dir.join("acme/broken/activity.log");
    fs::create_dir_all(&broken).unwrap();
    let fleet = tempfile::tempdir().unwrap();
    let sampled = time("2026-12-15T10:00:08.900");
    let saved = time("2026-12-15T11:00:00");
    let started = Local::now();
    for (checkpoint, expected) in [(Some(saved), saved), (None, time("2026-12-15T09:00:07"))] {
        let _ = fs::remove_file(fleet.path().join(LAST_TICK));
        record(
            fleet.path(),
            serde_json::json!({"at": "2026-12-15T10:01:00Z", "suspended_seconds": 0,
                "activity_after": checkpoint}),
        );
        let (completion, mut pending) = Completion::for_tick(fleet.path()).unwrap();
        let read = LocalRead::at(
            &config,
            completion.activity_cutoff().as_ref().copied(),
            sampled,
        );
        assert!(matches!(read.section, Section::Unread { .. }));
        assert_eq!(read.progress.since, time("2026-12-15T09:00:07"));
        pending.advance_local(read.progress);
        pending.publish(started).unwrap();
        assert_eq!(
            published(fleet.path())["activity_after"],
            expected.format("%Y-%m-%dT%H:%M:%S").to_string()
        );
    }
}

#[test]
fn peer_cutoffs_import_only_without_a_map_and_keep_unread_machines() {
    let fleet = tempfile::tempdir().unwrap();
    let directory = fleet.path();
    let legacy = serde_json::json!({
        "west": {"address": "http://west", "through": "2026-12-15T08:00:00"},
        "east": {"address": "http://east", "through": "2026-12-15T07:00:00"},
    });
    fs::write(directory.join(LEGACY_PEERS), legacy.to_string()).unwrap();

    let (completion, mut pending) = Completion::for_tick(directory).unwrap();
    let cutoffs = completion.peer_cutoffs().unwrap();
    assert_eq!(
        cutoffs.since("west", "http://west"),
        Some(time("2026-12-15T08:00:00"))
    );
    assert_eq!(cutoffs.since("west", "http://moved"), None);
    pending.advance_peers(
        cutoffs,
        [PeerRead {
            name: "west",
            address: "http://moved",
            through: time("2026-12-15T10:00:00"),
        }],
    );
    pending.publish(Local::now()).unwrap();
    let map = &published(directory)["machine_activity"];
    assert_eq!(
        map["west"],
        serde_json::json!({"address": "http://moved", "through": "2026-12-15T10:00:00"})
    );
    assert_eq!(map["east"], legacy["east"]);

    // A map in the record, even an empty one, is authoritative.
    let mut empty = published(directory);
    empty["machine_activity"] = serde_json::json!({});
    record(directory, empty);
    let (completion, pending) = Completion::for_tick(directory).unwrap();
    assert_eq!(
        completion
            .peer_cutoffs()
            .unwrap()
            .since("east", "http://east"),
        None
    );
    // A tick that reads no Fleet keeps the map it loaded.
    pending.publish(Local::now()).unwrap();
    assert_eq!(
        published(directory)["machine_activity"],
        serde_json::json!({})
    );
}
