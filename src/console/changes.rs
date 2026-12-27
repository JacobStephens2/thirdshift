//! One native filesystem observer for the Console, shared by all streams.
//! Watch directories so atomic replacements keep working. The slow fallback
//! recovers lost notifications.
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use notify::{Event, EventKind, RecursiveMode, Watcher};
use tokio::sync::watch;

use crate::github::{GitHub, QuotaWait};

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Revision {
    pub commands: u64,
    pub accounts: u64,
    pub styles: u64,
    pub scripts: u64,
    pub recovery: u64,
    executable: u64,
}

pub(super) type Receiver = watch::Receiver<Revision>;

#[derive(Clone)]
pub(super) struct Notifier {
    pending: watch::Sender<Revision>,
    following: Arc<Mutex<Weak<super::watching::Following>>>,
}

impl Notifier {
    pub fn commands(&self) {
        self.pending.send_modify(|revision| revision.commands += 1);
    }

    pub fn follow(&self, changes: Receiver) -> Arc<super::watching::Following> {
        let mut current = self.following.lock().unwrap();
        if let Some(following) = current.upgrade() {
            return following;
        }
        let following = Arc::new(super::watching::follow(self.clone(), changes));
        *current = Arc::downgrade(&following);
        following
    }
}

#[cfg(test)]
impl Notifier {
    /// A notifier whose notices the caller receives.
    pub fn observed() -> (Self, Receiver) {
        let (pending, notices) = watch::channel(Revision::default());
        let following = Arc::default();
        (Self { pending, following }, notices)
    }
}

#[derive(PartialEq)]
struct Registration {
    mode: RecursiveMode,
    created: Option<SystemTime>,
    inode: (u64, u64),
}

impl Registration {
    fn at(path: &std::path::Path, mode: RecursiveMode) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(Self {
            mode,
            created: metadata.created().ok(),
            inode: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
        })
    }
}

/// Errors already written to the system log, so a lasting one is written
/// once. Rounds end at recovery ticks: an error not met again since the
/// previous tick has cleared, and is written again if it comes back.
#[derive(Default)]
struct Reported {
    current: BTreeMap<ErrorSubject, String>,
    met: BTreeSet<ErrorSubject>,
}

/// What an error is about: its paths, or its message when it names none.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ErrorSubject {
    Paths(Vec<PathBuf>),
    Pathless(String),
}

impl Reported {
    /// Whether the error is new, changed, or back after clearing.
    fn fresh(&mut self, error: &notify::Error) -> bool {
        let message = error.to_string();
        let key = if error.paths.is_empty() {
            ErrorSubject::Pathless(message.clone())
        } else {
            ErrorSubject::Paths(error.paths.clone())
        };
        self.met.insert(key.clone());
        if self.current.get(&key) == Some(&message) {
            return false;
        }
        self.current.insert(key, message);
        true
    }

    fn round(&mut self) {
        let met = std::mem::take(&mut self.met);
        self.current.retain(|key, _| met.contains(key));
    }
}

/// One watcher's requested roots and the gaps in their coverage. A recursive
/// watch can cover healthy siblings even when one directory refuses.
#[derive(Default)]
pub(super) struct Registrations {
    roots: BTreeMap<PathBuf, Registration>,
    missing: bool,
    /// Each refusing path, with the registered path it belongs to and the
    /// mode to retry it with.
    refused: BTreeMap<PathBuf, (PathBuf, RecursiveMode)>,
    reported: BTreeMap<PathBuf, String>,
}

impl Registrations {
    pub(super) fn pending(&self) -> bool {
        self.missing || !self.refused.is_empty()
    }

    /// Return true if a new, replaced or previously refused directory gained
    /// a watch. Only retry earlier refusals, never a new one in the same scan.
    pub(super) fn reconcile<W: Watcher>(
        &mut self,
        watcher: &mut W,
        desired: &BTreeMap<PathBuf, RecursiveMode>,
        retry: bool,
    ) -> bool {
        let mut gained = false;
        // Release stale watches before spending any more of the watch limit.
        self.roots.retain(|path, old| {
            if desired.get(path) == Some(&old.mode) {
                // PollWatcher walks the path afresh. Re-registering it after
                // replacement would erase the snapshot it must compare against.
                if W::kind() == notify::WatcherKind::PollWatcher
                    || Registration::at(path, old.mode).as_ref() == Some(old)
                {
                    return true;
                }
            }
            let _ = watcher.unwatch(path);
            false
        });
        self.refused
            .retain(|_, (root, _)| self.roots.contains_key(root));
        if retry {
            for (path, (root, mode)) in std::mem::take(&mut self.refused) {
                if path == root || std::fs::symlink_metadata(&path).is_ok() {
                    gained |= self.watch_tree(watcher, &path, mode, &root);
                }
            }
        }
        for (path, mode) in desired {
            if !self.roots.contains_key(path)
                && let Some(registration) = Registration::at(path, *mode)
            {
                gained |= self.watch_tree(watcher, path, *mode, path);
                self.roots.insert(path.clone(), registration);
            }
        }
        // A folder can disappear between choosing it and reading its identity.
        self.missing = self.roots.len() != desired.len();
        self.reported
            .retain(|path, _| self.refused.contains_key(path));
        gained
    }

    /// Watch `path` within the registered `root`, keeping each refusal.
    fn watch_tree(
        &mut self,
        watcher: &mut impl Watcher,
        path: &std::path::Path,
        mode: RecursiveMode,
        root: &std::path::Path,
    ) -> bool {
        let refusals = register(watcher, path, mode);
        let gained = refusals.is_empty();
        for (refused, error) in refusals {
            let message = error.to_string();
            if self.reported.get(&refused) != Some(&message) {
                self.reported.insert(refused.clone(), message);
                eprintln!(
                    "thirdshift Console: can't watch {} (using 60s fallback): {error}",
                    refused.display()
                );
            }
            let retry = if refused == path {
                mode
            } else {
                RecursiveMode::Recursive
            };
            self.refused.insert(refused, (root.to_path_buf(), retry));
        }
        gained
    }
}

/// Watch `path`, or as much of its tree as allows it. A recursive watch
/// stops at the first directory that refuses, leaving later siblings
/// unwatched, so watch those beside the refusing one on their own.
/// Returns each refusing directory with its error.
fn register(
    watcher: &mut impl Watcher,
    path: &std::path::Path,
    mode: RecursiveMode,
) -> Vec<(PathBuf, notify::Error)> {
    let error = match watcher.watch(path, mode) {
        Ok(()) => return Vec::new(),
        Err(error) => error,
    };
    let refused = error
        .paths
        .first()
        .filter(|refused| refused.starts_with(path))
        .cloned()
        .unwrap_or_else(|| path.to_path_buf());
    // At the watch limit, later directories were never tried; retry the
    // whole tree once watches are free.
    if mode == RecursiveMode::NonRecursive || matches!(error.kind, notify::ErrorKind::MaxFilesWatch)
    {
        return vec![(path.to_path_buf(), error)];
    }
    if refused == path {
        return vec![(refused, error)];
    }
    beside(watcher, path, refused, error)
}

/// Watch the rest of `path` after its recursive watch stopped at `refused`.
/// The walk is depth-first and keeps what it watched, so `path` and each
/// directory on the way down to `refused` are already watched recursively.
/// Walking them again would cost one walk per level of a deep tree, so only
/// the directories beside that way are watched afresh.
fn beside(
    watcher: &mut impl Watcher,
    path: &std::path::Path,
    refused: PathBuf,
    error: notify::Error,
) -> Vec<(PathBuf, notify::Error)> {
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(_) => return vec![(refused, error)],
    };
    let mut error = Some(error);
    let mut refusals = Vec::new();
    // Symbolic links are not followed, so a link cycle cannot recurse.
    for entry in entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
    {
        let child = entry.path();
        if child != refused && refused.starts_with(&child) {
            let error = error.take().expect("one directory leads to the refusal");
            refusals.extend(beside(watcher, &child, refused.clone(), error));
        } else if child != refused {
            refusals.extend(register(watcher, &child, RecursiveMode::Recursive));
        }
    }
    // The refusing directory itself, or one reached through a link.
    refusals.extend(error.map(|error| (refused, error)));
    refusals
}

struct Paths {
    root: PathBuf,
    logs: PathBuf,
    other_logs: Vec<PathBuf>,
    executable: PathBuf,
    assets: Option<PathBuf>,
    quota_warning: Mutex<Option<String>>,
    /// Errors from either watcher's events, chiefly recovery-scan errors.
    errors: Mutex<Reported>,
}

impl Paths {
    fn new(root: PathBuf, logs: PathBuf, executable: PathBuf) -> Self {
        Self {
            root: observed_path(&root),
            logs: observed_path(&logs),
            other_logs: Vec::new(),
            executable: observed_path(&executable),
            assets: None,
            quota_warning: Mutex::new(None),
            errors: Mutex::default(),
        }
    }

    /// The home folder `.thirdshift` is in.
    fn home(&self) -> &std::path::Path {
        self.root.parent().unwrap_or(&self.root)
    }

    fn notice(&self, result: notify::Result<Event>, revision: &mut Revision) {
        let event = match result {
            Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
            Ok(event) if !event.need_rescan() => event,
            result => {
                // Each recovery scan meets a lasting error again. Only a new
                // one may have hidden a change.
                if let Err(error) = result {
                    if !self.errors.lock().unwrap().fresh(&error) {
                        return;
                    }
                    eprintln!("thirdshift Console: filesystem observer: {error}");
                }
                revision.commands += 1;
                revision.accounts += 1;
                revision.executable += 1;
                if self.assets.is_some() {
                    revision.styles += 1;
                    revision.scripts += 1;
                }
                return;
            }
        };
        for path in event.paths {
            if crate::logs::github::bookkeeping(&path, &self.logs) {
                continue;
            }
            // Parent-directory mtimes change for unrelated children and our
            // own account/log writes. File events carry the actual change.
            if matches!(
                event.kind,
                EventKind::Modify(notify::event::ModifyKind::Metadata(_))
            ) && path.is_dir()
            {
                continue;
            }
            if let Some(directory) = &self.assets
                && (path.starts_with(directory) || directory.starts_with(&path))
            {
                match path.extension().and_then(|ext| ext.to_str()) {
                    Some("js") => revision.scripts += 1,
                    Some("css" | "woff2" | "woff" | "otf" | "ttf") => revision.styles += 1,
                    _ if path == *directory
                        || path.is_dir()
                        || matches!(
                            event.kind,
                            EventKind::Remove(notify::event::RemoveKind::Folder)
                        ) =>
                    {
                        revision.styles += 1;
                        revision.scripts += 1;
                    }
                    _ => {}
                }
            }
            if path == self.root.join("config.toml") || self.root.starts_with(&path) {
                revision.commands += 1;
                revision.accounts += 1;
            }
            // An answer under a Steward question in the Open threads takes
            // its row out of Needs you.
            let open_threads = crate::steward::open_threads(self.home());
            if path == open_threads || Some(path.as_path()) == open_threads.parent() {
                revision.commands += 1;
            }
            if path == self.root.join("console-accounts.json") {
                revision.accounts += 1;
            }
            if path == self.root.join("github-quota.json") {
                // Identity-cache bookkeeping shares this file with waits.
                // Wake readers only when their displayed quota state changes.
                let current = quota_warning();
                let mut previous = self.quota_warning.lock().unwrap();
                if *previous != current {
                    *previous = current;
                    revision.commands += 1;
                }
            }
            if path.starts_with(&self.logs)
                || self.logs.starts_with(&path)
                || self
                    .other_logs
                    .iter()
                    .any(|root| path.starts_with(root) || root.starts_with(&path))
                || path.starts_with(self.root.join("console"))
            {
                revision.commands += 1;
            }
            if path == self.executable {
                revision.executable += 1;
            }
        }
    }

    /// Clear event errors the previous recovery scan did not meet again.
    /// Scans start at ticks, so the previous one has finished by the next.
    fn end_error_round(&self) {
        self.errors.lock().unwrap().round();
    }

    fn watches(&self) -> BTreeMap<PathBuf, RecursiveMode> {
        let mut paths = BTreeMap::new();
        for (path, recursive) in [
            (self.root.clone(), RecursiveMode::NonRecursive),
            (self.root.join("console"), RecursiveMode::Recursive),
            (
                crate::steward::fleet_directory(self.home()),
                RecursiveMode::NonRecursive,
            ),
            (self.logs.clone(), RecursiveMode::Recursive),
            (
                self.executable.parent().unwrap().to_path_buf(),
                RecursiveMode::NonRecursive,
            ),
        ]
        .into_iter()
        .chain(
            self.other_logs
                .iter()
                .map(|path| (path.clone(), RecursiveMode::Recursive)),
        )
        .chain(
            self.assets
                .iter()
                .map(|path| (path.clone(), RecursiveMode::Recursive)),
        ) {
            // An absent log root is normal. Observe its nearest existing parent
            // until it is created, then move the recursive watch onto the root.
            let ancestor = path.ancestors().find(|path| path.is_dir()).unwrap();
            let mode = if ancestor == path {
                recursive
            } else {
                RecursiveMode::NonRecursive
            };
            paths
                .entry(ancestor.to_path_buf())
                .and_modify(|old| {
                    if mode == RecursiveMode::Recursive {
                        *old = mode;
                    }
                })
                .or_insert(mode);
            // Retain a parent watch when the root itself is replaced.
            if ancestor == path
                && let Some(parent) = path.parent()
            {
                paths
                    .entry(parent.to_path_buf())
                    .or_insert(RecursiveMode::NonRecursive);
            }
        }
        paths
    }
}

fn quota_warning() -> Option<String> {
    QuotaWait::warning(&GitHub::new().quota_waits().unwrap_or_default())
}

// Native backends may report canonical paths.
// Resolve the existing ancestor so roots created later use the same spelling.
pub(super) fn observed_path(path: &std::path::Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(canonical) = ancestor.canonicalize() {
            return canonical.join(path.strip_prefix(ancestor).unwrap());
        }
    }
    path.to_path_buf()
}

pub(super) fn observe(
    config: &crate::config::UserConfig,
    executable: &super::restart::Executable,
    assets: &super::assets::Development,
) -> Result<(Receiver, Notifier, tokio::task::JoinHandle<()>)> {
    let mut paths = Paths::new(
        crate::config::home()?.join(".thirdshift"),
        config.logs_dir.clone(),
        executable.path.clone(),
    );
    paths.quota_warning = Mutex::new(quota_warning());
    paths.assets = assets.directory().map(PathBuf::from);
    paths.other_logs = crate::logs::accounts::discover(config)
        .logs
        .into_iter()
        .skip(1)
        .map(|source| observed_path(&source.root))
        .collect();
    let paths = Arc::new(RwLock::new(paths));
    let (pending, mut notifications) = watch::channel(Revision::default());
    let notifier = Notifier {
        pending: pending.clone(),
        following: Arc::default(),
    };
    let observed = paths.clone();
    let enqueue = move |event| {
        pending.send_if_modified(|revision| {
            let before = *revision;
            observed.read().unwrap().notice(event, revision);
            before != *revision
        });
    };
    let mut watcher = notify::recommended_watcher(enqueue.clone())?;
    // Recovery compares metadata rather than making every viewer render again
    // each minute. Its scan runs on notify's thread and never reads contents.
    let mut recovery =
        notify::PollWatcher::new(enqueue, notify::Config::default().with_manual_polling())?;
    let mut watched = Registrations::default();
    let mut recovered = Registrations::default();
    let desired = paths.read().unwrap().watches();
    watched.reconcile(&mut watcher, &desired, false);
    recovered.reconcile(&mut recovery, &desired, false);
    let (sender, changes) = watch::channel(Revision::default());
    let source_changes = notifier.clone();
    let observer = tokio::spawn(async move {
        let mut previous = Revision::default();
        let mut recovery_tick =
            tokio::time::interval(super::timing("THIRDSHIFT_RECOVERY_INTERVAL_MS", 60));
        recovery_tick.tick().await;
        loop {
            let fallback = tokio::select! {
                _ = recovery_tick.tick() => true,
                result = notifications.changed() => {
                    if result.is_err() { return; }
                    false
                }
            };
            // Coalesce an atomic save and bursts of log appends into one notice.
            if !fallback {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if fallback {
                paths.read().unwrap().end_error_round();
            }
            let revision = *notifications.borrow_and_update();
            if (fallback || revision.accounts != previous.accounts)
                && let Ok(Ok(config)) =
                    tokio::task::spawn_blocking(crate::config::UserConfig::load).await
            {
                let mut paths = paths.write().unwrap();
                paths.logs = observed_path(&config.logs_dir);
                let sources = crate::logs::accounts::discover(&config)
                    .logs
                    .into_iter()
                    .skip(1)
                    .map(|source| observed_path(&source.root))
                    .collect::<Vec<_>>();
                if paths.other_logs != sources {
                    paths.other_logs = sources;
                    source_changes.commands();
                }
            }
            let desired = paths.read().unwrap().watches();
            watched.reconcile(&mut watcher, &desired, fallback);
            recovered.reconcile(&mut recovery, &desired, fallback);
            if fallback && let Err(error) = recovery.poll() {
                eprintln!("thirdshift Console: filesystem recovery: {error}");
            }
            if revision.commands != previous.commands {
                // Clock-driven notices also advance the displayed quota state.
                *paths.read().unwrap().quota_warning.lock().unwrap() = quota_warning();
            }
            sender.send_if_modified(|current| {
                let before = *current;
                if fallback {
                    current.recovery += 1;
                }
                if revision.commands != previous.commands {
                    current.commands += 1;
                }
                // Session expiry follows wall time even when no file changes.
                if fallback || revision.accounts != previous.accounts {
                    current.accounts += 1;
                }
                if revision.executable != previous.executable {
                    current.executable += 1;
                }
                if revision.styles != previous.styles {
                    current.styles += 1;
                }
                if revision.scripts != previous.scripts {
                    current.scripts += 1;
                }
                *current != before
            });
            previous = revision;
        }
    });
    Ok((changes, notifier, observer))
}

#[cfg(test)]
pub(super) use tests::Refusing;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_detects_a_command_in_a_replaced_log_root() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join(".thirdshift");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let paths = Paths::new(root.clone(), logs.clone(), home.join("thirdshift"));
        let marker = root.join("poll-marker");
        let (tx, rx) = std::sync::mpsc::channel();
        let mut poller = notify::PollWatcher::new(
            move |event| tx.send(event).unwrap(),
            notify::Config::default().with_manual_polling(),
        )
        .unwrap();
        let mut registrations = Registrations::default();
        registrations.reconcile(&mut poller, &paths.watches(), false);
        std::fs::rename(&logs, home.join("old")).unwrap();
        std::fs::create_dir(&logs).unwrap();
        std::fs::write(logs.join("new.command.json"), "{}").unwrap();
        std::fs::write(&marker, "").unwrap();
        registrations.reconcile(&mut poller, &paths.watches(), true);
        poller.poll().unwrap();

        let mut revision = Revision::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let event = rx
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            let reached_marker = event.as_ref().is_ok_and(|e| e.paths.contains(&marker));
            paths.notice(event, &mut revision);
            if reached_marker {
                break;
            }
        }
        poller.unwatch(&root).unwrap();
        for event in rx.try_iter() {
            paths.notice(event, &mut revision);
        }
        assert!(revision.commands > 0);
    }

    #[test]
    fn canonical_backend_events_match_paths_under_a_symlinked_home() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let root = alias.join(".thirdshift");
        std::fs::create_dir(&root).unwrap();
        // The log root need not exist yet. Canonical events must still match
        // paths beneath the symlinked home.
        let paths = Paths::new(root.clone(), root.join("logs"), alias.join("thirdshift"));
        let canonical = real.canonicalize().unwrap().join(".thirdshift");
        let mut revision = Revision::default();
        for file in [
            "config.toml",
            "console-accounts.json",
            "logs/new.command.json",
        ] {
            paths.notice(
                Ok(Event::new(EventKind::Any).add_path(canonical.join(file))),
                &mut revision,
            );
        }
        assert_eq!(revision.accounts, 2);
        assert_eq!(revision.commands, 2);
    }

    #[test]
    fn directory_metadata_alone_does_not_invalidate_the_inbox() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".thirdshift");
        std::fs::create_dir(&root).unwrap();
        let paths = Paths::new(
            root.clone(),
            root.join("logs"),
            temp.path().join("thirdshift"),
        );
        let mut revision = Revision::default();
        for path in [
            temp.path().canonicalize().unwrap(),
            root.canonicalize().unwrap(),
        ] {
            paths.notice(
                Ok(
                    Event::new(EventKind::Modify(notify::event::ModifyKind::Metadata(
                        notify::event::MetadataKind::WriteTime,
                    )))
                    .add_path(path),
                ),
                &mut revision,
            );
        }
        assert!(revision == Revision::default());
    }

    /// Refuses one path, as inotify refuses a mode-000 directory, and
    /// counts the attempts to watch it.
    pub(crate) struct Refusing {
        target: PathBuf,
        refusals: usize,
        pub attempts: usize,
        pub removals: usize,
    }

    impl Refusing {
        pub fn at(target: &std::path::Path, refusals: usize) -> Self {
            Self {
                target: target.to_path_buf(),
                refusals,
                attempts: 0,
                removals: 0,
            }
        }
    }

    impl Watcher for Refusing {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            unreachable!()
        }

        fn watch(&mut self, path: &std::path::Path, _: RecursiveMode) -> notify::Result<()> {
            if path != self.target {
                return Ok(());
            }
            self.attempts += 1;
            if self.attempts > self.refusals {
                return Ok(());
            }
            let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
            Err(notify::Error::io(denied).add_path(path.to_path_buf()))
        }

        fn unwatch(&mut self, path: &std::path::Path) -> notify::Result<()> {
            if path == self.target {
                self.removals += 1;
            }
            Ok(())
        }

        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::NullWatcher
        }
    }

    #[test]
    fn a_refused_root_is_retried_at_recovery_ticks_not_at_every_wake() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".thirdshift");
        std::fs::create_dir_all(root.join("logs")).unwrap();
        let paths = Paths::new(
            root.clone(),
            root.join("logs"),
            temp.path().join("thirdshift"),
        );
        let mut watcher = Refusing::at(&paths.logs, 3);
        let mut registrations = Registrations::default();
        let desired = paths.watches();
        for _ in 0..3 {
            registrations.reconcile(&mut watcher, &desired, false);
            assert!(registrations.pending());
        }
        assert_eq!(watcher.attempts, 1);
        for _ in 0..2 {
            assert!(!registrations.reconcile(&mut watcher, &desired, true));
        }
        assert_eq!(watcher.attempts, 3);
        // Repaired: one retry succeeds and no more are needed.
        assert!(registrations.reconcile(&mut watcher, &desired, true));
        assert!(!registrations.pending());
        assert!(!registrations.reconcile(&mut watcher, &desired, true));
        assert!(!registrations.reconcile(&mut watcher, &desired, false));
        assert_eq!(watcher.attempts, 4);
    }

    /// Stands in for inotify at its watch limit: a recursive watch of the
    /// logs root stops at `logs/a`, before reaching `logs/b`.
    struct Limited {
        full: bool,
        logs: PathBuf,
        attempts: usize,
        watched: Vec<PathBuf>,
    }

    impl Watcher for Limited {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            unreachable!()
        }

        fn watch(&mut self, path: &std::path::Path, _: RecursiveMode) -> notify::Result<()> {
            if path == self.logs {
                self.attempts += 1;
            }
            if self.full && path.starts_with(&self.logs) {
                return Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)
                    .add_path(self.logs.join("a")));
            }
            self.watched.push(path.to_path_buf());
            Ok(())
        }

        fn unwatch(&mut self, _: &std::path::Path) -> notify::Result<()> {
            Ok(())
        }

        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::NullWatcher
        }
    }

    #[test]
    fn later_siblings_are_watched_once_the_watch_limit_eases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".thirdshift");
        std::fs::create_dir_all(root.join("logs/a")).unwrap();
        std::fs::create_dir_all(root.join("logs/b")).unwrap();
        let paths = Paths::new(
            root.clone(),
            root.join("logs"),
            temp.path().join("thirdshift"),
        );
        let mut watcher = Limited {
            full: true,
            logs: paths.logs.clone(),
            attempts: 0,
            watched: Vec::new(),
        };
        let mut registrations = Registrations::default();
        let desired = paths.watches();
        registrations.reconcile(&mut watcher, &desired, false);
        assert!(registrations.pending());
        assert!(!registrations.reconcile(&mut watcher, &desired, false));
        assert_eq!(watcher.attempts, 1);
        watcher.full = false;
        assert!(registrations.reconcile(&mut watcher, &desired, true));
        assert!(!registrations.pending());
        assert!(!registrations.reconcile(&mut watcher, &desired, true));
        assert_eq!(watcher.attempts, 2);
        assert!(
            watcher.watched.contains(&paths.logs),
            "the logs tree stays on the 60s fallback: {:?}",
            watcher.watched
        );
    }

    #[test]
    fn a_lasting_error_is_fresh_once_and_again_after_it_clears() {
        let error = || {
            let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
            notify::Error::io(missing).add_path(PathBuf::from("/logs/SingletonLock"))
        };
        let mut reported = Reported::default();
        assert!(reported.fresh(&error()));
        reported.round();
        assert!(!reported.fresh(&error()));
        reported.round();
        assert!(!reported.fresh(&error()));
        // A round without it clears it.
        reported.round();
        reported.round();
        assert!(reported.fresh(&error()));
    }
}
