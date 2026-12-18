use super::*;

fn time(text: &str) -> NaiveDateTime {
    text.parse().unwrap()
}

fn log(home: &Path, contents: &str) -> UserConfig {
    let config = UserConfig::parse(
        "[steward]\nignore = ['known flake']\n",
        &home.join("config.toml"),
        home,
    )
    .unwrap();
    let directory = config.logs_dir.join("acme/widgets");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("activity.log"), contents).unwrap();
    config
}

fn messages(read: &Read) -> Vec<&str> {
    let Section::Read { facts } = &read.section else {
        panic!("expected an Activity read, got {:?}", read.section);
    };
    facts.iter().map(|line| line.text.as_str()).collect()
}

#[test]
fn activity_windows_defer_the_open_second_and_count_only_filtered_lines_in_the_window() {
    let home = tempfile::tempdir().unwrap();
    let config = log(
        home.path(),
        "2026-12-15 09:59:54 Ticket run #1 merged at the checkpoint\n\
         2026-12-15 09:59:57 Pickup run skipped: no Ready issue\n\
         2026-12-15 09:59:58 Ticket run #2 failed: known flake\n\
         2026-12-15 09:59:59 Ticket run #3 merged in the last closed second\n\
         2026-12-15 10:00:00 Ticket run #4 started in the open second\n\
         2026-12-15 10:00:00 Pickup run skipped: no Ready issue\n",
    );
    let first = Read::at(
        &config,
        Ok(Some(time("2026-12-15T09:59:54"))),
        time("2026-12-15T10:00:00.700"),
    );
    assert_eq!(first.since, time("2026-12-15T09:59:54"));
    assert_eq!(
        first.acknowledged_through(),
        Some(time("2026-12-15T09:59:59"))
    );
    assert_eq!(
        messages(&first),
        ["Ticket run #3 merged in the last closed second"]
    );
    assert_eq!(first.left_out, 2);

    let second = Read::at(
        &config,
        Ok(first.acknowledged_through()),
        time("2026-12-15T10:00:01.200"),
    );
    assert_eq!(
        messages(&second),
        ["Ticket run #4 started in the open second"]
    );
    assert_eq!(second.left_out, 1);

    let quiet = Read::at(
        &config,
        Ok(second.acknowledged_through()),
        time("2026-12-15T10:00:03"),
    );
    assert!(messages(&quiet).is_empty());
    assert_eq!(
        quiet.acknowledged_through(),
        Some(time("2026-12-15T10:00:02"))
    );
}

#[test]
fn a_clock_rollback_reads_the_hour_ending_at_the_last_closed_second() {
    let home = tempfile::tempdir().unwrap();
    let config = log(
        home.path(),
        "2026-12-15 09:00:07 Ticket run #5 merged at the start\n\
         2026-12-15 09:00:08 Ticket run #6 merged in the repeated hour\n\
         2026-12-15 10:00:07 Ticket run #7 merged in the last closed second\n\
         2026-12-15 10:00:08 Ticket run #8 started in the open second\n",
    );
    let sampled = time("2026-12-15T10:00:08.900");
    for saved in [None, Some(time("2026-12-15T11:00:00"))] {
        let read = Read::at(&config, Ok(saved), sampled);
        assert_eq!(read.since, time("2026-12-15T09:00:07"));
        assert_eq!(
            read.acknowledged_through(),
            Some(time("2026-12-15T10:00:07"))
        );
        assert_eq!(
            messages(&read),
            [
                "Ticket run #6 merged in the repeated hour",
                "Ticket run #7 merged in the last closed second",
            ]
        );
    }
}

#[test]
fn an_unread_local_window_keeps_its_saved_cutoff_or_the_recovery_hour() {
    let home = tempfile::tempdir().unwrap();
    let config = log(home.path(), "");
    let broken = config.logs_dir.join("acme/broken/activity.log");
    fs::create_dir_all(&broken).unwrap();
    let sampled = time("2026-12-15T10:00:08.900");
    let saved = time("2026-12-15T11:00:00");
    for (checkpoint, expected) in [(Some(saved), saved), (None, time("2026-12-15T09:00:07"))] {
        let read = LocalRead::at(&config, home.path(), Ok(checkpoint), sampled);
        assert!(matches!(read.section, Section::Unread { .. }));
        assert_eq!(read.since.unwrap().at, time("2026-12-15T09:00:07"));
        assert_eq!(read.checkpoint, expected);
    }
}
