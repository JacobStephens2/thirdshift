//! Linux process identifiers shared by Command records and owner recovery.

use std::fmt;
use std::str::FromStr;

use anyhow::{Context, Result, ensure};

pub(crate) struct Identity {
    pub boot_id: String,
    pub start_ticks: u64,
}

impl fmt::Display for Identity {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}:{}", self.boot_id, self.start_ticks)
    }
}

impl FromStr for Identity {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (boot_id, ticks) = value
            .split_once(':')
            .context("missing process start ticks")?;
        Ok(Self {
            boot_id: parse_boot_id(boot_id)?,
            start_ticks: parse_ticks(ticks)?,
        })
    }
}

/// Pin the process before checking its start identity, so PID reuse cannot
/// redirect a Linux signal to an unrelated process.
pub(super) fn terminate(pid: u32, expected_start: &str) -> anyhow::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: pidfd_open takes a PID and flags, and returns an owned descriptor.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: a successful pidfd_open returned a new descriptor owned here.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    anyhow::ensure!(
        start(pid).as_deref() == Some(expected_start),
        "Command died or its process identity changed; no signal sent"
    );
    // SAFETY: the descriptor pins the verified process; a null siginfo and
    // zero flags request an ordinary SIGTERM, never a process-group signal.
    let sent = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            libc::SIGTERM,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if sent < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub(crate) fn start(pid: u32) -> Option<String> {
    let (state, start_ticks) = stat(pid).ok()?;
    if matches!(state, 'Z' | 'X') {
        return None;
    }
    let boot_id = boot_id().ok()?;
    Some(
        Identity {
            boot_id,
            start_ticks,
        }
        .to_string(),
    )
}

pub(crate) fn boot_id() -> Result<String> {
    parse_boot_id(std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim())
}

fn parse_boot_id(value: &str) -> Result<String> {
    ensure!(
        value.len() == 36
            && value.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            }),
        "invalid Linux boot ID"
    );
    Ok(value.to_ascii_lowercase())
}

pub(crate) fn start_ticks(pid: u32) -> Result<u64> {
    Ok(stat(pid)?.1)
}

fn stat(pid: u32) -> Result<(char, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // comm is parenthesized and can itself contain spaces and parentheses.
    let (_, fields) = stat.rsplit_once(") ").context("invalid process stat")?;
    let mut fields = fields.split_whitespace();
    let state = fields.next().context("missing process state")?.parse()?;
    let ticks = fields.nth(18).context("missing process start ticks")?; // field 22
    Ok((state, parse_ticks(ticks)?))
}

fn parse_ticks(value: &str) -> Result<u64> {
    ensure!(
        value.bytes().all(|byte| byte.is_ascii_digit()),
        "invalid process start ticks"
    );
    Ok(value.parse()?)
}
