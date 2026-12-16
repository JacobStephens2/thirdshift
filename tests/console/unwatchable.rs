//! One path the Console cannot watch under the logs directory must not delay
//! healthy Command updates, wake the Inbox, or repeat its error (#2523).
//! Linux only: inotify refuses a mode-000 directory part-way through a
//! recursive watch.
#![cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::*;

/// Mode-000 Security reproduction scratch, placed where the native
/// observer's walk reaches it before the healthy Command records.
struct Unreadable(PathBuf);

impl Unreadable {
    /// `None` when this user can read a mode-000 directory anyway (root).
    fn before_records(home: &Path) -> Option<Self> {
        let owner = home.join(".thirdshift/logs/acme");
        assert!(owner.join("widgets").is_dir());
        // Walks follow directory order, so keep a repository listed first.
        for attempt in 0..64 {
            let name = format!("gadgets-{attempt}");
            let repository = owner.join(&name);
            let work = repository.join("reproductions/reproduction-1/scratch/work/work");
            fs::create_dir_all(&work).unwrap();
            let order: Vec<_> = fs::read_dir(&owner)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            let position = |wanted: &str| order.iter().position(|name| name == wanted).unwrap();
            if position(&name) < position("widgets") {
                let unreadable = Self(work);
                unreadable.mode(0o000);
                if fs::read_dir(&unreadable.0).is_ok() {
                    eprintln!("skipped: this user can read mode-000 directories");
                    return None;
                }
                return Some(unreadable);
            }
            fs::remove_dir_all(&repository).unwrap();
        }
        panic!("no repository directory was listed before widgets");
    }

    fn mode(&self, mode: u32) {
        fs::set_permissions(&self.0, fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl Drop for Unreadable {
    fn drop(&mut self) {
        // Let the temporary home be removed.
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

/// The Inbox's change notices, each delivered whole or not at all.
struct Notices(mpsc::Receiver<String>);

impl Notices {
    fn open(console: &Console) -> Self {
        let response = reqwest::blocking::Client::builder()
            .timeout(None)
            .build()
            .unwrap()
            .get(format!("{}/events?local=true", console.address))
            .send()
            .unwrap();
        let (sender, notices) = mpsc::channel();
        std::thread::spawn(move || {
            let mut stream = BufReader::new(response);
            while let Some(notice) = next_sse_event(&mut stream) {
                if sender.send(notice).is_err() {
                    return;
                }
            }
        });
        Self(notices)
    }

    fn within(&self, wait: Duration) -> Option<String> {
        self.0.recv_timeout(wait).ok()
    }
}

fn configure_local(home: &Path) {
    fs::create_dir_all(home.join(".thirdshift")).unwrap();
    fs::write(
        home.join(".thirdshift/config.toml"),
        "[console]\nport = 0\n",
    )
    .unwrap();
}

/// Write a Command record the way thirdshift does: a rename over the old one.
fn replace_record(home: &Path, number: u64, record: &Value) {
    let dir = home.join(".thirdshift/logs/acme/widgets/commands/issue");
    let temporary = dir.join(format!(".{number}-fixture.command.json.tmp"));
    fs::write(&temporary, serde_json::to_vec(record).unwrap()).unwrap();
    fs::rename(
        &temporary,
        dir.join(format!("{number}-fixture.command.json")),
    )
    .unwrap();
}

/// A kept Chrome profile's lock: a link to a host and process that are gone.
fn dangling_lock(home: &Path) -> PathBuf {
    let profile = home.join(".thirdshift/logs/acme/widgets/browser/profile");
    fs::create_dir_all(&profile).unwrap();
    let lock = profile.join("SingletonLock");
    std::os::unix::fs::symlink("fixture-host-4242", &lock).unwrap();
    lock
}

fn lines(log: &Path, both: [&str; 2]) -> usize {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|line| both.iter().all(|part| line.contains(part)))
        .count()
}

/// Wait until the Console has logged each error `count` times.
fn logged(log: &Path, errors: &[[&str; 2]], count: usize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while errors.iter().any(|error| lines(log, *error) < count) {
        assert!(
            std::time::Instant::now() < deadline,
            "errors not logged {count} times:\n{}",
            fs::read_to_string(log).unwrap()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_unwatchable_directory_leaves_later_command_records_live() {
    let home = tempfile::tempdir().unwrap();
    configure_local(home.path());
    let mut fixture = record(home.path(), 81, Some("merged"), 0);
    let Some(_unreadable) = Unreadable::before_records(home.path()) else {
        return;
    };
    dangling_lock(home.path());
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home.path());
    let notices = Notices::open(&console);
    let first = notices.within(Duration::from_secs(5));
    assert!(first.is_some_and(|notice| notice.contains("event: commands")));
    // Startup's own notices must not stand in for the change below.
    while notices.within(Duration::from_secs(1)).is_some() {}
    fixture["issue"]["title"] = json!("Changed beside unreadable scratch");
    replace_record(home.path(), 81, &fixture);
    // Well short of the 60s recovery scan.
    let notice = notices.within(Duration::from_secs(20));
    assert!(
        notice.is_some_and(|notice| notice.contains("event: commands")),
        "a Command record change waited for the 60s recovery scan"
    );
    assert!(
        console
            .get("/")
            .text()
            .unwrap()
            .contains("Changed beside unreadable scratch")
    );
}

#[test]
fn persistent_watch_errors_are_reported_once_until_they_clear() {
    let home = tempfile::tempdir().unwrap();
    configure_local(home.path());
    record(home.path(), 81, Some("merged"), 0);
    let Some(unreadable) = Unreadable::before_records(home.path()) else {
        return;
    };
    let lock = dangling_lock(home.path());
    let log = home.path().join("console.stderr");
    let mut command = Console::command(
        Path::new(env!("CARGO_BIN_EXE_thirdshift")),
        home.path(),
        true,
    );
    command.env("THIRDSHIFT_RECOVERY_INTERVAL_MS", "1000");
    let console = Console::start_command_logging(command, fs::File::create(&log).unwrap().into());
    let notices = Notices::open(&console);
    let first = notices.within(Duration::from_secs(5));
    assert!(first.is_some_and(|notice| notice.contains("event: commands")));

    let scratch = "scratch/work/work";
    let errors = [
        ["filesystem observer", scratch],
        ["filesystem observer", "SingletonLock"],
    ];
    // First meeting the errors is a change; meeting them again is not.
    logged(&log, &errors, 1);
    std::thread::sleep(Duration::from_millis(500));
    while notices.within(Duration::ZERO).is_some() {}
    // Several recovery scans meet the same two errors.
    let notice = notices.within(Duration::from_millis(4500));
    assert!(
        notice.is_none(),
        "an unchanged watch error woke the Inbox: {notice:?}\n{}",
        fs::read_to_string(&log).unwrap()
    );
    let shown = fs::read_to_string(&log).unwrap();
    assert_eq!(lines(&log, ["can't watch", scratch]), 1, "{shown}");
    assert_eq!(lines(&log, ["filesystem observer", scratch]), 1, "{shown}");
    assert_eq!(
        lines(&log, ["filesystem observer", "SingletonLock"]),
        1,
        "{shown}"
    );

    // Repaired, then broken again: each error is reported once more.
    unreadable.mode(0o755);
    fs::remove_file(&lock).unwrap();
    // Enough recovery scans for the errors to clear.
    std::thread::sleep(Duration::from_millis(5000));
    unreadable.mode(0o000);
    dangling_lock(home.path());
    logged(&log, &errors, 2);
    // A further scan must not report them a third time.
    std::thread::sleep(Duration::from_millis(1500));
    let shown = fs::read_to_string(&log).unwrap();
    assert_eq!(lines(&log, ["filesystem observer", scratch]), 2, "{shown}");
    assert_eq!(
        lines(&log, ["filesystem observer", "SingletonLock"]),
        2,
        "{shown}"
    );
    // The repaired directory stays watched natively.
    assert_eq!(lines(&log, ["can't watch", scratch]), 1, "{shown}");
}

/// A deep tree with one unwatchable directory at the bottom, as another
/// account's watched log root can hold. Watching the rest of it must cost
/// about one walk, not one walk per level, or the Console stops answering.
#[test]
fn a_deep_tree_with_one_unwatchable_directory_does_not_stall_startup() {
    let home = tempfile::tempdir().unwrap();
    configure_local(home.path());
    let mut level = home.path().join(".thirdshift/logs/acme/deep");
    fs::create_dir_all(&level).unwrap();
    for _ in 0..300 {
        for side in 0..10 {
            fs::create_dir(level.join(format!("s{side}"))).unwrap();
        }
        level = level.join("c");
        fs::create_dir(&level).unwrap();
    }
    let refusing = Unreadable(level.join("x"));
    fs::create_dir(&refusing.0).unwrap();
    refusing.mode(0o000);
    if fs::read_dir(&refusing.0).is_ok() {
        eprintln!("skipped: this user can read mode-000 directories");
        return;
    }
    // Startup waits 10s for the Console's address; one walk takes well under 1s.
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home.path());
    assert!(console.get("/").status().is_success());
}
