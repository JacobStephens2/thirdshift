//! The shared CLI stop path, including escaped process groups.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::progress;

const POLL: Duration = Duration::from_millis(100);
pub(super) const STOP_GRACE: Duration = Duration::from_secs(10);

/// Probe with signal 0; only ESRCH means gone. Permission denied counts as alive.
pub(crate) fn is_alive(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 sends nothing and has no memory-safety preconditions.
    let alive = unsafe { libc::kill(pid, 0) == 0 };
    alive || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Send one signal to one PID, never to a process group.
/// Use this instead of [`stop`] when the child must finish its own cleanup:
/// a Ticket run shares its process group and must finish its Failed run path.
/// Nonpositive PIDs are rejected with `InvalidInput`; OS errors are preserved.
pub(crate) fn signal(pid: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    if pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "signal requires a positive PID",
        ));
    }
    // SAFETY: kill has no memory-safety preconditions; a positive PID names
    // only one process, never a process group.
    if unsafe { libc::kill(pid, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Give each of the Harness's stop signals the existing grace period. Once
/// the CLI exits, skip the remaining grace periods but still kill its work.
pub(crate) fn stop(child: &mut Child, signals: &[libc::c_int]) {
    let pid = child.id() as libc::pid_t;
    let mut tree = ProcessTree::new(pid);
    tree.refresh(None);
    'signals: for &signal in signals {
        tree.signal(signal);
        let deadline = Instant::now() + STOP_GRACE;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                break 'signals;
            }
            thread::sleep(POLL);
        }
    }
    // Retain the first snapshot: the CLI may already have exited, leaving
    // its descendants reparented. Known descendants also seed this lookup
    // so their new children are found even when the CLI is gone.
    tree.refresh(None);
    tree.signal(libc::SIGKILL);
    let _ = child.wait();
}

/// Track the owned group and descendants seen during a bounded execution,
/// even if a process changes groups and outlives its original parent.
pub(super) struct OwnedGroup {
    group: libc::pid_t,
    tree: ProcessTree,
    next_snapshot: Instant,
}

impl OwnedGroup {
    pub(super) fn new(child: &Child) -> Self {
        let group = child.id() as libc::pid_t;
        Self {
            group,
            tree: ProcessTree::new(group),
            next_snapshot: Instant::now() + POLL,
        }
    }

    pub(super) fn observe(&mut self) {
        if Instant::now() >= self.next_snapshot {
            self.tree.refresh(Some(self.group));
            self.next_snapshot = Instant::now() + POLL;
        }
    }

    pub(super) fn kill(&mut self) {
        self.tree.refresh(Some(self.group));
        // SAFETY: the positive group ID comes from spawning our own child
        // as a group leader. The negative selector targets only that group.
        unsafe { libc::kill(-self.group, libc::SIGKILL) };
        for &pid in &self.tree.pids {
            if pid != self.group {
                let _ = signal(pid, libc::SIGKILL);
            }
        }
    }
}

struct ProcessTree {
    pids: BTreeSet<libc::pid_t>,
    groups: BTreeSet<libc::pid_t>,
}

impl ProcessTree {
    fn new(pid: libc::pid_t) -> Self {
        Self {
            pids: BTreeSet::from([pid]),
            groups: BTreeSet::from([pid]),
        }
    }

    fn refresh(&mut self, owned_group: Option<libc::pid_t>) {
        if let Err(error) = self.snapshot(owned_group) {
            progress::step(format_args!(
                "could not snapshot the session's process tree: {error:#}; \
                 stopping its known process groups"
            ));
        }
    }

    fn snapshot(&mut self, owned_group: Option<libc::pid_t>) -> Result<()> {
        // Separate -o flags and empty headers work on Linux and macOS.
        let output = Command::new("ps")
            .args(["-A", "-o", "pid=", "-o", "ppid=", "-o", "pgid="])
            .output()
            .context("could not run ps")?;
        if !output.status.success() {
            bail!(
                "ps exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let mut children = HashMap::<_, Vec<_>>::new();
        let mut groups = HashMap::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut fields = line.split_whitespace();
            let mut next = || -> Result<libc::pid_t> {
                fields
                    .next()
                    .context("missing ps field")?
                    .parse()
                    .context("invalid ps field")
            };
            let (pid, parent, group) = (next()?, next()?, next()?);
            children.entry(parent).or_default().push(pid);
            groups.insert(pid, group);
        }
        let mut pending: Vec<_> = self.pids.iter().copied().collect();
        if let Some(owned_group) = owned_group {
            pending.extend(
                groups
                    .iter()
                    .filter_map(|(&pid, &group)| (group == owned_group).then_some(pid)),
            );
        }
        let mut seen = BTreeSet::new();
        while let Some(pid) = pending.pop() {
            if !seen.insert(pid) {
                continue;
            }
            self.pids.insert(pid);
            if let Some(&group) = groups.get(&pid)
                && group > 0
            {
                self.groups.insert(group);
            }
            if let Some(children) = children.get(&pid) {
                pending.extend(children);
            }
        }
        Ok(())
    }

    fn signal(&self, signal: libc::c_int) {
        for &group in &self.groups {
            // SAFETY: kill has no memory-safety preconditions; groups are positive.
            unsafe { libc::kill(-group, signal) };
        }
    }
}
