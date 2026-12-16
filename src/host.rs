//! This machine, as the OS names it.

/// The hostname, or `None` if the OS won't say.
pub fn name() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the pointer and length describe `buffer`, which outlives the call.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if result != 0 {
        return None;
    }
    let end = buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len());
    Some(String::from_utf8_lossy(&buffer[..end]).into_owned()).filter(|name| !name.is_empty())
}

/// When this machine last started, to the second.
pub(crate) fn booted() -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
    use anyhow::Context as _;
    let stat = std::fs::read_to_string("/proc/stat")?;
    let seconds: i64 = stat
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .context("no boot time")?
        .parse()?;
    chrono::DateTime::from_timestamp(seconds, 0)
        .filter(|_| seconds > 0)
        .context("invalid boot time")
}

/// How long this machine has been suspended since it started: the time
/// its boot clock counted and its monotonic clock, which stops while the
/// machine sleeps, did not. `None` when either clock can't be read.
pub(crate) fn suspended() -> Option<std::time::Duration> {
    let read = |clock| -> Option<std::time::Duration> {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: the pointer is to `time`, which outlives the call.
        if unsafe { libc::clock_gettime(clock, &mut time) } != 0 {
            return None;
        }
        Some(std::time::Duration::new(
            time.tv_sec.try_into().ok()?,
            time.tv_nsec.try_into().ok()?,
        ))
    };
    // Read the monotonic clock first: the boot clock read after it can only
    // be later, so the difference never goes below the true suspension.
    let awake = read(libc::CLOCK_MONOTONIC)?;
    Some(read(libc::CLOCK_BOOTTIME)?.saturating_sub(awake))
}
