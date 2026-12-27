//! Native process exits, referenced logs outside logs.dir, and health deadlines.
//! All viewers share this observer; the last viewer dropping stops it.
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Result;
use notify::{Event, EventKind, RecursiveMode, Watcher};
use tokio::io::unix::AsyncFd;
use tokio::task::{JoinHandle, JoinSet};

use super::changes::{Notifier, Receiver, Registrations};
use crate::config::UserConfig;
use crate::logs::status::{self, Process, Watching};

pub(super) struct Following(JoinHandle<()>);

impl Drop for Following {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
impl Following {
    pub(super) fn idle() -> Self {
        Self(tokio::spawn(std::future::pending()))
    }
}

pub(super) fn follow(notifier: Notifier, changes: Receiver) -> Following {
    follow_with(notifier, changes, LiveFiles::watcher, || {
        let config = UserConfig::load()?;
        Ok((config.logs_dir.clone(), status::watching(&config)?))
    })
}

/// `scan` returns logs.dir and what the live observation depends on.
fn follow_with<W: Watcher + Send + 'static>(
    notifier: Notifier,
    mut changes: Receiver,
    make_watcher: impl Fn(&LiveFiles, Notifier) -> Option<W> + Send + 'static,
    scan: impl Fn() -> Result<(PathBuf, Watching)> + Send + Sync + 'static,
) -> Following {
    let scan = Arc::new(scan);
    Following(tokio::spawn(async move {
        let mut live = LiveFiles::default();
        let mut watcher = None;
        loop {
            let seen = *changes.borrow_and_update();
            let result = tokio::task::spawn_blocking({
                let scan = scan.clone();
                move || scan()
            })
            .await;
            let (logs, watching) = match result {
                Ok(Ok(watching)) => watching,
                error => {
                    eprintln!("thirdshift Console: can't follow live work: {error:?}");
                    if changes.changed().await.is_err() {
                        return;
                    }
                    continue;
                }
            };
            let paths: BTreeSet<_> = watching
                .paths
                .iter()
                .map(|path| super::changes::observed_path(path))
                .collect();
            let logs = super::changes::observed_path(&logs);
            if watcher.is_none() {
                watcher = make_watcher(&live, notifier.clone());
            }
            let pending = live.observe(&notifier, watcher.as_mut(), &logs, paths);
            let mut processes = JoinSet::new();
            let mut pids = BTreeSet::new();
            for process in watching.processes {
                if pids.insert(process.pid) {
                    processes.spawn(exited(process));
                }
            }
            let deadline = async {
                match watching.deadline {
                    Some(delay) => tokio::time::sleep(delay).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    _ = processes.join_next(), if !processes.is_empty() => {
                        notifier.commands();
                        break;
                    }
                    _ = &mut deadline => {
                        notifier.commands();
                        break;
                    }
                    result = changes.changed() => {
                        if result.is_err() { return; }
                        let current = *changes.borrow_and_update();
                        if current.commands != seen.commands
                            || (current.recovery != seen.recovery && pending)
                        {
                            break;
                        }
                    }
                }
            }
            // Dropping JoinSet cancels every process wait and closes its fd.
        }
    }))
}

/// The live observer keeps its watcher across scans. Replacing it
/// at each rescan would miss an append made while the rescan ran.
#[derive(Default)]
struct LiveFiles {
    files: Arc<RwLock<BTreeSet<PathBuf>>>,
    registrations: Registrations,
    started: bool,
}

impl LiveFiles {
    /// Publish the new file filter and return whether a recovery scan is needed.
    fn observe(
        &mut self,
        notifier: &Notifier,
        watcher: Option<&mut impl Watcher>,
        logs: &Path,
        files: BTreeSet<PathBuf>,
    ) -> bool {
        let folders: BTreeMap<_, _> = files
            .iter()
            .filter(|file| !file.starts_with(logs))
            .filter_map(|file| file.parent()?.ancestors().find(|folder| folder.is_dir()))
            .map(|folder| (folder.to_path_buf(), RecursiveMode::NonRecursive))
            .collect();
        let pending = watcher.is_none() && !folders.is_empty();
        let gained =
            watcher.is_some_and(|watcher| self.registrations.reconcile(watcher, &folders, true));
        // Publish the filter before waking viewers. Any append from this
        // point on can wake them through the watcher itself.
        let added = {
            let mut current = self.files.write().unwrap();
            let added = !files.is_subset(&current);
            *current = files;
            added
        };
        // The first scan also catches a process that had already died.
        if !self.started || added || gained {
            self.started = true;
            notifier.commands();
        }
        pending || self.registrations.pending()
    }

    /// Wakes viewers for events on the files `files` holds when they arrive.
    fn watcher(&self, changed: Notifier) -> Option<notify::RecommendedWatcher> {
        let files = self.files.clone();
        notify::recommended_watcher(move |result: notify::Result<Event>| match result {
            Ok(event) if matches!(event.kind, EventKind::Access(_)) => {}
            Ok(event) if !event.need_rescan() => {
                let files = files.read().unwrap();
                if event.paths.iter().any(|path| {
                    files
                        .iter()
                        .any(|file| file == path || file.starts_with(path))
                }) {
                    changed.commands();
                }
            }
            _ => changed.commands(),
        })
        .ok()
    }
}

async fn exited(mut process: Process) {
    let prepared = tokio::task::spawn_blocking(move || {
        let descriptor = exit_descriptor(process.pid);
        let live = process.live();
        (process, descriptor, live)
    })
    .await;
    let Ok((selected, descriptor, live)) = prepared else {
        return;
    };
    if !live {
        return;
    }
    process = selected;
    if let Ok(descriptor) = descriptor
        && let Ok(descriptor) = AsyncFd::new(descriptor)
        && descriptor.readable().await.is_ok()
    {
        return;
    }
    // Older kernels or restricted process notifications: sample only this
    // process identity, never the store or accounts, until it exits.
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let checked = tokio::task::spawn_blocking(move || (process.live(), process)).await;
        let Ok((live, selected)) = checked else {
            return;
        };
        if !live {
            return;
        }
        process = selected;
    }
}

fn exit_descriptor(pid: u32) -> std::io::Result<OwnedFd> {
    // SAFETY: pidfd_open returns a new close-on-exec descriptor owned here.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::watch;

    use super::*;
    use crate::console::changes::{Refusing, Revision};

    fn append(session: &Path) {
        std::fs::OpenOptions::new()
            .append(true)
            .open(session)
            .unwrap()
            .write_all(b"{}\n")
            .unwrap();
    }

    #[test]
    fn a_recovered_watch_delivers_the_append_made_during_the_gap() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("external");
        std::fs::create_dir(&folder).unwrap();
        let session = folder.join("session.logs.jsonl");
        std::fs::write(&session, "{}\n").unwrap();
        let mut watcher = Refusing::at(&folder, 2);
        let mut live = LiveFiles::default();
        let (notifier, mut notices) = Notifier::observed();
        let mut scan = |watcher: &mut Refusing| {
            live.observe(
                &notifier,
                Some(watcher),
                &temp.path().join("logs"),
                BTreeSet::from([session.clone()]),
            );
            notices.borrow_and_update().commands
        };
        assert_eq!(scan(&mut watcher), 1);
        append(&session);
        assert_eq!(scan(&mut watcher), 1);
        assert_eq!(scan(&mut watcher), 2, "no catch-up after watch recovery");
        assert_eq!(scan(&mut watcher), 2);
        assert_eq!(watcher.attempts, 3);
    }

    #[test]
    fn replacing_a_watched_folder_at_the_same_path_catches_up_once() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("external");
        let session = folder.join("session.logs.jsonl");
        let mut watcher = Refusing::at(&folder, 0);
        let mut live = LiveFiles::default();
        let (notifier, notices) = Notifier::observed();
        let logs = temp.path().join("logs");
        let paths = BTreeSet::from([session.clone()]);
        live.observe(&notifier, Some(&mut watcher), &logs, paths.clone());
        assert_eq!(notices.borrow().commands, 1);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&session, "{}\n").unwrap();
        live.observe(&notifier, Some(&mut watcher), &logs, paths.clone());
        assert_eq!(notices.borrow().commands, 2);
        std::fs::rename(&folder, temp.path().join("old")).unwrap();
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&session, "{}\n").unwrap();
        append(&session);
        live.observe(&notifier, Some(&mut watcher), &logs, paths.clone());
        assert_eq!(notices.borrow().commands, 3);
        live.observe(&notifier, Some(&mut watcher), &logs, paths);
        assert_eq!(watcher.attempts, 2);
        assert_eq!(watcher.removals, 1);
        live.observe(&notifier, Some(&mut watcher), &logs, BTreeSet::new());
        assert_eq!(watcher.removals, 2);
        assert_eq!(notices.borrow().commands, 3);
    }

    #[test]
    fn recovery_rescans_only_while_a_live_watch_is_pending() {
        run(async {
            let mut fixture = follow_using(
                |_, _, folder| Some(Refusing::at(folder, 1)),
                |_, session| vec![session.to_path_buf()],
            );
            fixture.notice().await;
            append(&fixture.temp.path().join("session.logs.jsonl"));
            fixture
                .changes
                .send_modify(|revision| revision.recovery += 1);
            fixture.notice().await;
            fixture
                .changes
                .send_modify(|revision| revision.recovery += 1);
            // The receiver processes the last revision before observing closure.
            drop(fixture.changes);
            (&mut fixture.following.0).await.unwrap();
            assert_eq!(fixture.scans.load(Ordering::SeqCst), 2);
            assert_eq!(fixture.notices.borrow().commands, 2);
        });
    }

    struct Fixture {
        temp: tempfile::TempDir,
        notices: Receiver,
        changes: watch::Sender<Revision>,
        scans: Arc<AtomicUsize>,
        following: Following,
    }

    impl Fixture {
        async fn notice(&mut self) {
            tokio::time::timeout(Duration::from_secs(10), self.notices.changed())
                .await
                .expect("no Commands notice within 10 seconds")
                .unwrap();
        }

        /// Another change makes the observer scan again.
        fn rescan(&self) {
            self.changes.send_modify(|revision| revision.commands += 1);
        }
    }

    /// `scan` receives the 1-based scan number and a session log outside
    /// logs.dir; it returns the paths the observation depends on.
    fn follow(scan: impl Fn(usize, &Path) -> Vec<PathBuf> + Send + Sync + 'static) -> Fixture {
        follow_using(|live, notifier, _| live.watcher(notifier), scan)
    }

    fn follow_using<W: Watcher + Send + 'static>(
        watch: impl Fn(&LiveFiles, Notifier, &Path) -> Option<W> + Send + 'static,
        scan: impl Fn(usize, &Path) -> Vec<PathBuf> + Send + Sync + 'static,
    ) -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().to_owned();
        let logs = temp.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        let session = temp.path().join("session.logs.jsonl");
        std::fs::write(&session, "{}\n").unwrap();
        let (notifier, notices) = Notifier::observed();
        let (changes, receiver) = watch::channel(Revision::default());
        let scans = Arc::new(AtomicUsize::new(0));
        let counted = scans.clone();
        let following = follow_with(
            notifier,
            receiver,
            move |live, notifier| watch(live, notifier, &folder),
            move || {
                let paths = scan(counted.fetch_add(1, Ordering::SeqCst) + 1, &session);
                let paths = paths.into_iter().collect();
                Ok((
                    logs.clone(),
                    Watching {
                        paths,
                        ..Watching::default()
                    },
                ))
            },
        );
        Fixture {
            temp,
            notices,
            changes,
            scans,
            following,
        }
    }

    fn run(test: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test);
    }

    #[test]
    fn a_session_append_during_a_rescan_wakes_viewers() {
        run(async {
            let mut fixture = follow(|scan, session| {
                if scan == 2 {
                    append(session);
                }
                vec![session.to_path_buf()]
            });
            // The first scan always announces itself.
            fixture.notice().await;
            fixture.rescan();
            fixture.notice().await;
            assert_eq!(fixture.scans.load(Ordering::SeqCst), 2);
        });
    }

    #[test]
    fn a_newly_watched_session_wakes_viewers() {
        run(async {
            let mut fixture = follow(|scan, session| {
                if scan == 1 {
                    Vec::new()
                } else {
                    vec![session.to_path_buf()]
                }
            });
            fixture.notice().await;
            fixture.rescan();
            // A viewer may have read the log before its watch began.
            fixture.notice().await;
            assert_eq!(fixture.scans.load(Ordering::SeqCst), 2);
        });
    }

    #[test]
    fn an_append_in_a_newly_watched_folder_during_a_rescan_wakes_viewers() {
        run(async {
            let mut fixture = follow(|scan, session| {
                let nested = session.parent().unwrap().join("new/session.logs.jsonl");
                if scan == 2 {
                    append(&nested);
                }
                vec![nested]
            });
            fixture.notice().await; // first scan
            let folder = fixture.temp.path().join("new");
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("session.logs.jsonl"), "{}\n").unwrap();
            fixture.notice().await; // the folder's creation, seen on its watched parent
            fixture.rescan();
            fixture.notice().await; // the append made while that folder's watch was pending
            assert_eq!(fixture.scans.load(Ordering::SeqCst), 2);
        });
    }
}
