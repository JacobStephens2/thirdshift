//! The shared CLI stop path, including escaped process groups.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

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
    tree.refresh();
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
    tree.refresh();
    tree.signal(libc::SIGKILL);
    let _ = child.wait();
}

/// End a deadline-bound read without launching helper processes or waiting
/// for a graceful exit.
pub(crate) fn kill_owned_group(child: &mut Child) {
    OwnedGroup::new(child).kill(child);
    let _ = child.wait();
}

/// Track the owned group and descendants seen during a bounded execution,
/// even if a process changes groups and outlives its original parent.
pub(super) struct OwnedGroup {
    group: libc::pid_t,
    descendants: HashMap<libc::pid_t, u64>,
    next_snapshot: Instant,
}

impl OwnedGroup {
    pub(super) fn new(child: &Child) -> Self {
        let group = child.id() as libc::pid_t;
        Self {
            group,
            descendants: HashMap::new(),
            next_snapshot: Instant::now() + POLL,
        }
    }

    pub(super) fn observe(&mut self, launcher_running: bool) {
        if Instant::now() >= self.next_snapshot {
            self.snapshot(launcher_running);
            self.next_snapshot = Instant::now() + POLL;
        }
    }

    pub(super) fn kill(&mut self, child: &mut Child) {
        self.snapshot(!matches!(child.try_wait(), Ok(Some(_))));
        // SAFETY: the positive group ID comes from spawning our own child
        // as a group leader. The negative selector targets only that group.
        unsafe { libc::kill(-self.group, libc::SIGKILL) };
        // The launcher can move to another group, even before any snapshot.
        let _ = child.kill();
        for &pid in self.descendants.keys() {
            let _ = signal(pid, libc::SIGKILL);
        }
    }

    fn snapshot(&mut self, launcher_running: bool) {
        let (system, children) = host_processes();
        let mut starts = HashMap::new();
        let mut roots = Vec::new();
        if launcher_running {
            roots.push(self.group);
        }
        for (&id, process) in system.processes() {
            let pid = id.as_u32() as libc::pid_t;
            if pid <= 0 || pid == self.group {
                continue;
            }
            let start = process.start_time();
            starts.insert(pid, start);
            // SAFETY: a positive PID selects one process and getpgid only queries it.
            let group = unsafe { libc::getpgid(pid) };
            if group == self.group || self.descendants.get(&pid) == Some(&start) {
                roots.push(pid);
            }
        }
        self.descendants = descendants_of(roots, &children)
            .into_iter()
            .filter_map(|pid| starts.get(&pid).map(|&start| (pid, start)))
            .collect();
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

    fn refresh(&mut self) {
        if let Err(error) = self.snapshot() {
            progress::step(format_args!(
                "could not snapshot the session's process tree: {error:#}; \
                 stopping its known process groups"
            ));
        }
    }

    fn snapshot(&mut self) -> Result<()> {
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
        self.pids = descendants_of(self.pids.iter().copied(), &children);
        for pid in &self.pids {
            if let Some(&group) = groups.get(pid)
                && group > 0
            {
                self.groups.insert(group);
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

type Children = HashMap<libc::pid_t, Vec<libc::pid_t>>;

pub(super) fn host_processes() -> (System, Children) {
    // Read the host process table directly so a CLI on PATH cannot hold
    // up deadline checks or stopping the owned work.
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    let mut children = Children::new();
    for (&pid, process) in system.processes() {
        if let Some(parent) = process.parent() {
            children
                .entry(parent.as_u32() as libc::pid_t)
                .or_default()
                .push(pid.as_u32() as libc::pid_t);
        }
    }
    (system, children)
}

/// The live processes of `root`'s tree with their names, `root` first and
/// the rest by pid.
pub(super) fn named(root: u32) -> Vec<(libc::pid_t, String)> {
    let Ok(root) = libc::pid_t::try_from(root) else {
        return Vec::new();
    };
    let (system, children) = host_processes();
    let mut pids: Vec<_> = descendants_of([root], &children).into_iter().collect();
    pids.sort_by_key(|&pid| (pid != root, pid));
    pids.into_iter()
        .filter_map(|pid| {
            let process = system.process(sysinfo::Pid::from_u32(pid as u32))?;
            let name = process
                .name()
                .to_string_lossy()
                .chars()
                .filter(|character| !character.is_control())
                .collect();
            Some((pid, name))
        })
        .collect()
}

pub(super) fn descendants_of(
    roots: impl IntoIterator<Item = libc::pid_t>,
    children: &Children,
) -> BTreeSet<libc::pid_t> {
    let mut pending: Vec<_> = roots.into_iter().collect();
    let mut seen = BTreeSet::new();
    while let Some(pid) = pending.pop() {
        if seen.insert(pid)
            && let Some(children) = children.get(&pid)
        {
            pending.extend(children);
        }
    }
    seen
}
