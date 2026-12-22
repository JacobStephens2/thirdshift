//! Classification for GitHub read-only recovery policies. Unknown
//! failures remain causal errors, never successful empty observations.

use std::cell::Cell;
use std::fmt;
use std::process::ExitStatus;
use std::time::Instant;

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Bound the GitHub reads of one CI observation, including its PR gate.
/// Each nested read shares the same cutoff, including reads that use their
/// own GitHub instance.
pub(crate) fn before<T>(
    cutoff: Instant,
    observe: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    struct Restore(Option<Instant>);
    impl Drop for Restore {
        fn drop(&mut self) {
            DEADLINE.set(self.0);
        }
    }
    let _restore =
        Restore(DEADLINE.replace(Some(deadline().map_or(cutoff, |outer| outer.min(cutoff)))));
    check_deadline()?;
    let result = observe()?;
    check_deadline()?;
    Ok(result)
}

pub(super) fn deadline() -> Option<Instant> {
    DEADLINE.get()
}

pub(super) fn check_deadline() -> anyhow::Result<()> {
    crate::process::Interruption::Ordinary.check()?;
    if deadline_passed() {
        return Err(crate::process::TimedOut.into());
    }
    Ok(())
}

pub(super) fn deadline_passed() -> bool {
    deadline().is_some_and(|cutoff| Instant::now() >= cutoff)
}

/// An explicit quota response ends transport recovery and resumes the
/// Command's quota policy.
pub(super) fn defer_to_quota_policy() {
    DEADLINE.set(None);
}

/// A non-success API response, retaining gh's original diagnostics. This
/// carries evidence only: the caller owns whether and when to retry it.
#[derive(Debug)]
pub(super) struct ReadFailure {
    pub command: String,
    pub stderr: String,
    /// Private record diagnostics may contain evidence. Classify the raw
    /// stderr, but expose only this status in errors and retry progress.
    pub private_status: Option<ExitStatus>,
}

impl fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.private_status {
            Some(status) => write!(f, "{} failed ({status})", self.command),
            None => write!(f, "{} failed: {}", self.command, self.stderr),
        }
    }
}

impl std::error::Error for ReadFailure {}

impl ReadFailure {
    pub(super) fn http_status(&self) -> Option<u16> {
        http_status(&self.stderr)
    }
}

pub(super) fn http_status(stderr: &str) -> Option<u16> {
    stderr
        .split("HTTP ")
        .skip(1)
        .find_map(|tail| tail.get(..3).and_then(|code| code.parse().ok()))
}

pub(crate) fn is_transient(error: &anyhow::Error) -> bool {
    if let Some(error) = error.downcast_ref::<serde_json::Error>() {
        return error.is_eof();
    }
    let Some(failure) = error.downcast_ref::<ReadFailure>() else {
        return false;
    };
    let stderr = failure.stderr.trim().to_ascii_lowercase();
    // Quota exhaustion belongs to quota-aware deferral, not a short retry.
    // gh can report GraphQL quota errors with or without an HTTP status.
    if super::quota::Limit::of(&[], stderr.as_bytes()).is_some() {
        return false;
    }
    // gh reports HTTP status in stderr. Prefer it to incidental prose, so
    // an authentication or validation failure mentioning EOF stays permanent.
    if let Some(status) = failure.http_status() {
        return status == 429 || (500..600).contains(&status);
    }
    if stderr == "eof" || stderr.ends_with(": eof") {
        return true;
    }
    [
        "unexpected end of json input",
        "unexpected eof",
        "error connecting to ",
        "connection reset",
        "connection refused",
        "network is unreachable",
        "no such host",
        "temporary failure in name resolution",
        "tls handshake timeout",
        "i/o timeout",
        "context deadline exceeded",
    ]
    .iter()
    .any(|message| stderr.contains(message))
}
