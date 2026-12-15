//! Cumulative CPU accounting for one live Harness and the work it launched.

use std::collections::HashMap;

use super::tree::{descendants_of, host_processes};

#[derive(Default)]
pub(super) struct Snapshot {
    reaped_by_launcher: u64,
    descendants: HashMap<libc::pid_t, Process>,
}

struct Process {
    name: String,
    time: CpuTime,
}

struct CpuTime {
    started: u64,
    own_ms: u64,
    reaped_ms: u64,
}

#[derive(Default)]
pub(super) struct Usage {
    pub milliseconds: u64,
    active: HashMap<(libc::pid_t, u64), (String, u64)>,
}

impl Snapshot {
    pub(super) fn read(root: u32) -> Option<Self> {
        let (system, children) = host_processes();
        let root = libc::pid_t::try_from(root).ok()?;
        let reaped_by_launcher = cpu_time(root)?.reaped_ms;
        let descendants = descendants_of([root], &children)
            .into_iter()
            .filter(|&pid| pid != root)
            .filter_map(|pid| {
                let process = system.process(sysinfo::Pid::from_u32(pid as u32))?;
                let time = cpu_time(pid)?;
                let name = process.name().to_string_lossy();
                let name = name
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect();
                Some((pid, Process { name, time }))
            })
            .collect();
        Some(Self {
            reaped_by_launcher,
            descendants,
        })
    }

    fn total_ms(&self) -> u64 {
        self.reaped_by_launcher
            + self
                .descendants
                .values()
                .map(|process| process.time.own_ms + process.time.reaped_ms)
                .sum::<u64>()
    }
}

impl Usage {
    pub(super) fn add_sample(&mut self, previous: &Snapshot, current: &Snapshot) {
        let mut direct = 0;
        for (&pid, process) in &current.descendants {
            let old = previous
                .descendants
                .get(&pid)
                .filter(|old| old.time.started == process.time.started);
            let used = process
                .time
                .own_ms
                .saturating_sub(old.map_or(0, |old| old.time.own_ms));
            if used > 0 {
                direct += used;
                let (_, total) = self
                    .active
                    .entry((pid, process.time.started))
                    .or_insert_with(|| (process.name.clone(), 0));
                *total += used;
            }
        }
        // Reaped CPU migrates into the waiting parent's counters. Tree
        // totals capture work between samples without double-counting it.
        // Known live deltas also count when other processes leave the tree.
        let total = current.total_ms().saturating_sub(previous.total_ms());
        self.milliseconds += total.max(direct);
    }

    pub(super) fn busiest(&self) -> Option<(libc::pid_t, &str, usize)> {
        let (&(pid, _), (name, _)) = self
            .active
            .iter()
            .max_by_key(|(identity, (_, used))| (*used, **identity))?;
        Some((pid, name, self.active.len() - 1))
    }
}

#[cfg(target_os = "linux")]
fn cpu_time(pid: libc::pid_t) -> Option<CpuTime> {
    // SAFETY: sysconf queries a constant and takes no pointers.
    let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // The command is parenthesized and may contain spaces and parentheses.
    let (_, fields) = stat.rsplit_once(") ")?;
    let mut fields = fields.split_whitespace();
    // After the command, fields start at 3. CPU times are fields 14–17.
    let user = fields.nth(11)?.parse::<u64>().ok()?;
    let mut ticks = || fields.next()?.parse::<u64>().ok();
    let system = ticks()?;
    let child_user = ticks()?;
    let child_system = ticks()?;
    // Field 22 is the process's start time, which distinguishes reused PIDs.
    let started = fields.nth(4)?.parse().ok()?;
    let ms = |ticks: u64| ticks.saturating_mul(1_000).checked_div(hz);
    Some(CpuTime {
        started,
        own_ms: ms(user.saturating_add(system))?,
        reaped_ms: ms(child_user.saturating_add(child_system))?,
    })
}

#[cfg(target_os = "macos")]
fn cpu_time(pid: libc::pid_t) -> Option<CpuTime> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v1>::uninit();
    // SAFETY: RUSAGE_INFO_V1 selects the size and layout of rusage_info_v1.
    // The kernel fills that writable buffer on a successful call.
    let result =
        unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V1, usage.as_mut_ptr().cast()) };
    if result != 0 {
        return None;
    }
    // SAFETY: the successful kernel call initialized the requested structure.
    let usage = unsafe { usage.assume_init() };
    Some(CpuTime {
        started: usage.ri_proc_start_abstime,
        own_ms: usage.ri_user_time.saturating_add(usage.ri_system_time) / 1_000_000,
        reaped_ms: usage
            .ri_child_user_time
            .saturating_add(usage.ri_child_system_time)
            / 1_000_000,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn cpu_time(_: libc::pid_t) -> Option<CpuTime> {
    None
}
