//! Native process exits, referenced logs outside logs.dir, and health deadlines.
//! All viewers share this observer; the last viewer dropping stops it.
use std::collections::BTreeSet;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Result;
use notify::{Event, EventKind, RecursiveMode, Watcher};
use tokio::io::unix::AsyncFd;
use tokio::task::{JoinHandle, JoinSet};

use super::changes::{Notifier, Receiver};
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
    follow_with(notifier, changes, || {
        let config = UserConfig::load()?;
        Ok((config.logs_dir.clone(), status::watching(&config)?))
    })
}

/// `scan` returns logs.dir and what the live observation depends on.
fn follow_with(
    notifier: Notifier,
    mut changes: Receiver,
    scan: impl Fn() -> Result<(PathBuf, Watching)> + Send + Sync + 'static,
) -> Following {
    let scan = Arc::new(scan);
    Following(tokio::spawn(async move {
        let mut initial = true;
        let mut live = LiveFiles::default();
        loop {
            let seen = changes.borrow_and_update().commands;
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
            // A newly watched file or folder may have changed before its
            // watch began. The first scan also catches a process that had
            // already died when the scan observed it.
            if live.observe(&notifier, &logs, paths) || initial {
                initial = false;
                notifier.commands();
            }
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
                        if changes.borrow_and_update().commands != seen { break; }
                    }
                }
            }
            // Dropping JoinSet cancels every process wait and closes its fd.
        }
    }))
}

/// Live work's files outside logs.dir and the one watcher that wakes viewers
/// when they change. The watcher lives as long as the observer: replacing it
/// at each rescan would miss an append made while the rescan ran.
#[derive(Default)]
struct LiveFiles {
    watcher: Option<notify::RecommendedWatcher>,
    files: Arc<RwLock<BTreeSet<PathBuf>>>,
    folders: BTreeSet<PathBuf>,
}

impl LiveFiles {
    /// Watch `files` from now on. True when a file or folder is newly watched.
    fn observe(&mut self, notifier: &Notifier, logs: &Path, files: BTreeSet<PathBuf>) -> bool {
        if self.watcher.is_none() {
            self.watcher = Self::watcher(notifier.clone(), self.files.clone());
        }
        let mut added = false;
        if let Some(watcher) = &mut self.watcher {
            let folders: BTreeSet<_> = files
                .iter()
                .filter(|file| !file.starts_with(logs))
                .filter_map(|file| file.parent()?.ancestors().find(|folder| folder.is_dir()))
                .map(PathBuf::from)
                .collect();
            for folder in self.folders.difference(&folders) {
                let _ = watcher.unwatch(folder);
            }
            // Watching again is harmless and renews a recreated folder.
            for folder in &folders {
                if let Err(error) = watcher.watch(folder, RecursiveMode::NonRecursive) {
                    eprintln!(
                        "thirdshift Console: can't watch {}: {error}",
                        folder.display()
                    );
                }
            }
            added = !folders.is_subset(&self.folders);
            self.folders = folders;
        }
        let mut current = self.files.write().unwrap();
        added |= !files.is_subset(&current);
        *current = files;
        added
    }

    /// Wakes viewers for events on the files `files` holds when they arrive.
    fn watcher(
        changed: Notifier,
        files: Arc<RwLock<BTreeSet<PathBuf>>>,
    ) -> Option<notify::RecommendedWatcher> {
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
    use crate::console::changes::Revision;

    struct Fixture {
        temp: tempfile::TempDir,
        notices: Receiver,
        changes: watch::Sender<Revision>,
        scans: Arc<AtomicUsize>,
        _following: Following,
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
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        let session = temp.path().join("session.logs.jsonl");
        std::fs::write(&session, "{}\n").unwrap();
        let (notifier, notices) = Notifier::observed();
        let (changes, receiver) = watch::channel(Revision::default());
        let scans = Arc::new(AtomicUsize::new(0));
        let counted = scans.clone();
        let following = follow_with(notifier, receiver, move || {
            let paths = scan(counted.fetch_add(1, Ordering::SeqCst) + 1, &session);
            let paths = paths.into_iter().collect();
            Ok((
                logs.clone(),
                Watching {
                    paths,
                    ..Watching::default()
                },
            ))
        });
        Fixture {
            temp,
            notices,
            changes,
            scans,
            _following: following,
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
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(session)
                        .unwrap();
                    file.write_all(b"{}\n").unwrap();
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
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&nested)
                        .unwrap();
                    file.write_all(b"{}\n").unwrap();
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
