//! The Connection wait: how long a running Command keeps trying GitHub,
//! through `gh` or `git`, while a dropped connection keeps it from being
//! reached, before the failure is taken as final.
//!
//! One outage, from the first failure to connect until GitHub answers
//! again, waits at most [`limit`] in all, however many calls share it, so
//! nested retries never multiply the wait. Only failures to connect wait: an
//! answer from GitHub, even one refusing the request, ends the outage and
//! keeps its own handling. Callers decide what may be tried again: a read
//! always, a write only when the request never left, or after a read shows
//! it did not take effect.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::process::Interruption;
use crate::{interrupt, progress};

/// How long one outage may last before the Command gives up on it.
const LIMIT: Duration = Duration::from_secs(15 * 60);

/// The shortest and longest time between tries, before the test override.
const FIRST_DELAY: Duration = Duration::from_secs(1);
const LONGEST_DELAY: Duration = Duration::from_secs(30);

static ACTIVE: AtomicBool = AtomicBool::new(false);
static OUTAGE: Mutex<Option<Outage>> = Mutex::new(None);

/// The outage in progress: when it began, and when it last said so.
#[derive(Clone, Copy)]
struct Outage {
    since: Instant,
    announced: Option<Instant>,
}

/// A failure to reach GitHub, as `gh` or `git` reported it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    /// What went wrong, in fixed words, never the tool's own diagnostics,
    /// which can carry private evidence.
    pub cause: Cause,
    /// Whether the request may have reached GitHub. One that never left,
    /// such as on a refused connection or a name that does not resolve,
    /// cannot have taken effect.
    pub maybe_sent: bool,
}

/// Why GitHub could not be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cause {
    Refused,
    Reset,
    TimedOut,
    Unresolved,
    Unreachable,
    Closed,
}

impl std::fmt::Display for Cause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Refused => "connection refused",
            Self::Reset => "connection reset",
            Self::TimedOut => "connection timed out",
            Self::Unresolved => "name did not resolve",
            Self::Unreachable => "network unreachable",
            Self::Closed => "connection closed",
        })
    }
}

impl Failure {
    const fn not_sent(cause: Cause) -> Self {
        Self {
            cause,
            maybe_sent: false,
        }
    }

    const fn unknown(cause: Cause) -> Self {
        Self {
            cause,
            maybe_sent: true,
        }
    }

    /// The connection failure `gh`'s `stderr` reports, if that is why it
    /// failed. An HTTP status means GitHub answered, so it is never one.
    pub(crate) fn of_gh(stderr: &[u8]) -> Option<Self> {
        let stderr = String::from_utf8_lossy(stderr);
        if crate::github::http_status(&stderr).is_some() {
            return None;
        }
        let stderr = stderr.trim().to_ascii_lowercase();
        let dialing = stderr.contains("dial tcp") || stderr.contains("dial udp");
        if stderr.contains("error connecting to")
            || stderr.contains("no such host")
            || stderr.contains("temporary failure in name resolution")
            || stderr.contains("server misbehaving")
        {
            Some(Self::not_sent(Cause::Unresolved))
        } else if stderr.contains("connection refused") {
            Some(Self::not_sent(Cause::Refused))
        } else if stderr.contains("network is unreachable") || stderr.contains("no route to host") {
            Some(Self::not_sent(Cause::Unreachable))
        } else if (dialing && stderr.contains("timeout"))
            || stderr.contains("tls handshake timeout")
        {
            Some(Self::not_sent(Cause::TimedOut))
        } else if dialing {
            Some(Self::not_sent(Cause::Refused))
        } else if stderr.contains("connection reset") || stderr.contains("broken pipe") {
            Some(Self::unknown(Cause::Reset))
        } else if stderr.contains("i/o timeout")
            || stderr.contains("client.timeout exceeded")
            || stderr.contains("context deadline exceeded")
            || stderr.contains("timeout awaiting response headers")
        {
            Some(Self::unknown(Cause::TimedOut))
        } else if stderr == "eof" || stderr.ends_with(": eof") || stderr.contains("unexpected eof")
        {
            Some(Self::unknown(Cause::Closed))
        } else {
            None
        }
    }

    /// The connection failure `git`'s `stderr` reports, if that is why it
    /// failed. A failed login, a missing repository or ref, or an HTTP
    /// status GitHub answered with is never one, whatever else git adds.
    pub(crate) fn of_git(stderr: &[u8]) -> Option<Self> {
        let stderr = String::from_utf8_lossy(stderr).to_ascii_lowercase();
        if [
            "authentication failed",
            "could not read username",
            "could not read password",
            "repository not found",
            "permission denied",
            "couldn't find remote ref",
            "does not appear to be a git repository",
            "returned error: ",
            "rpc failed; http ",
        ]
        .iter()
        .any(|answered| stderr.contains(answered))
        {
            return None;
        }
        let connecting = stderr.contains("failed to connect to")
            || stderr.contains("couldn't connect to server")
            || stderr.contains("ssh: connect to host");
        if stderr.contains("could not resolve host")
            || stderr.contains("could not resolve hostname")
        {
            Some(Self::not_sent(Cause::Unresolved))
        } else if stderr.contains("network is unreachable") || stderr.contains("no route to host") {
            Some(Self::not_sent(Cause::Unreachable))
        } else if connecting && stderr.contains("timed out") {
            Some(Self::not_sent(Cause::TimedOut))
        } else if connecting || stderr.contains("connection refused") {
            Some(Self::not_sent(Cause::Refused))
        } else if stderr.contains("connection reset") {
            Some(Self::unknown(Cause::Reset))
        } else if stderr.contains("connection timed out") || stderr.contains("operation timed out")
        {
            Some(Self::unknown(Cause::TimedOut))
        } else if [
            "rpc failed; curl ",
            "error in the http2 framing layer",
            "expected flush after ref listing",
            "early eof",
            "the remote end hung up unexpectedly",
            "unexpected disconnect while reading sideband packet",
            "ssl_read",
            "gnutls_handshake",
            "gnutls_recv",
        ]
        .iter()
        .any(|dropped| stderr.contains(dropped))
        {
            Some(Self::unknown(Cause::Closed))
        } else {
            None
        }
    }
}

/// A Command has started: from now on, failures to connect wait.
pub(crate) fn begin() {
    ACTIVE.store(true, Ordering::Relaxed);
}

/// Whether failures to connect wait, as they do once a Command has begun.
pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// How long one outage may last: fifteen minutes, or
/// `THIRDSHIFT_CONNECTION_WAIT_MS` for tests.
pub(crate) fn limit() -> Duration {
    std::env::var("THIRDSHIFT_CONNECTION_WAIT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(LIMIT)
}

/// GitHub answered: an outage in progress is over.
pub(crate) fn reached() {
    let ended = OUTAGE.lock().unwrap().take();
    if let Some(outage) = ended
        && outage.announced.is_some()
    {
        progress::step(format!(
            "GitHub reachable again after {}",
            progress::duration(outage.since.elapsed())
        ));
    }
}

/// Start the outage `cause` shows, or go on with the one in progress, and
/// wait before another try of a call that first failed to connect at
/// `first_failure`. True means try again; false means fail with the
/// original cause: no Command is running, the [`limit`] has passed since
/// the outage or the call's first failure, whichever was earlier, or an
/// interrupt ended a completion wait. An interrupt ends an ordinary wait
/// with `interrupted`. Counting from the call's first failure bounds a
/// write whose checking reads reach GitHub, and so end the outage, between
/// its tries, while time the call spent before it, such as in a Quota wait
/// or a Self-merge gate, is not charged to the wait.
pub(crate) fn wait(
    first_failure: Instant,
    cause: &str,
    interruption: Interruption,
) -> Result<bool> {
    if !active() {
        return Ok(false);
    }
    let since = {
        let mut outage = OUTAGE.lock().unwrap();
        outage
            .get_or_insert(Outage {
                since: Instant::now(),
                announced: None,
            })
            .since
            .min(first_failure)
    };
    let limit = limit();
    let now = Instant::now();
    let elapsed = now.saturating_duration_since(since);
    let Some(delay) = delay(elapsed, limit) else {
        progress::step(format!(
            "GitHub could not be reached for {} ({cause}); the Connection wait is over",
            progress::duration(elapsed)
        ));
        return Ok(false);
    };
    let announce = {
        let mut outage = OUTAGE.lock().unwrap();
        let outage = outage.get_or_insert(Outage {
            since,
            announced: None,
        });
        let due = outage
            .announced
            .is_none_or(|last| now.saturating_duration_since(last) >= longest_delay(limit));
        if due {
            outage.announced = Some(now);
        }
        due
    };
    if announce {
        progress::step(format!(
            "GitHub could not be reached ({cause}); trying again for up to {} more",
            progress::duration(limit.saturating_sub(elapsed))
        ));
    }
    let until = now + delay;
    loop {
        if interrupt::requested() {
            return match interruption {
                Interruption::Ordinary => interruption.check().map(|()| false),
                Interruption::Completion => {
                    progress::step("interrupted: the Connection wait is over");
                    Ok(false)
                }
            };
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(true);
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

/// The time to wait before the next try, `elapsed` into an outage that may
/// last `limit`, or none once it has lasted that long. It starts at a second
/// and grows with the outage, up to a thirtieth of the limit, so a short
/// drop costs little and a long one asks little of GitHub.
fn delay(elapsed: Duration, limit: Duration) -> Option<Duration> {
    let left = limit.checked_sub(elapsed).filter(|left| !left.is_zero())?;
    Some(
        (elapsed / 4)
            .max(FIRST_DELAY)
            .min(longest_delay(limit))
            .min(left),
    )
}

/// The longest time between tries: a thirtieth of the limit, at most thirty
/// seconds, or `THIRDSHIFT_CONNECTION_RETRY_MS` for tests.
fn longest_delay(limit: Duration) -> Duration {
    std::env::var("THIRDSHIFT_CONNECTION_RETRY_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or_else(|| (limit / 30).clamp(Duration::from_millis(1), LONGEST_DELAY))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn a_drop_is_tried_again_soon_then_less_often_until_the_limit() {
        let mut elapsed = Duration::ZERO;
        let mut delays = Vec::new();
        while let Some(delay) = delay(elapsed, LIMIT) {
            delays.push(delay);
            elapsed += delay;
        }
        assert_eq!(delays[0], Duration::from_secs(1));
        let (_, growing) = delays.split_last().unwrap();
        assert!(
            growing.windows(2).all(|pair| pair[0] <= pair[1]),
            "only the last try is cut short by the limit: {delays:?}"
        );
        assert!(delays.iter().all(|delay| *delay <= Duration::from_secs(30)));
        assert_eq!(elapsed, 15 * MINUTE, "the last try comes at the limit");
        assert!(delays.len() < 60, "{} tries in 15 minutes", delays.len());
        assert!(
            delays
                .iter()
                .take_while(|delay| delay.as_secs() < 2)
                .count()
                >= 3,
            "a short drop is tried again within seconds: {delays:?}"
        );
    }

    #[test]
    fn an_outage_that_lasted_the_limit_waits_no_more() {
        assert_eq!(delay(LIMIT, LIMIT), None);
        assert_eq!(delay(LIMIT + MINUTE, LIMIT), None);
        assert_eq!(
            delay(LIMIT - Duration::from_millis(5), LIMIT),
            Some(Duration::from_millis(5))
        );
    }

    #[test]
    fn a_short_test_limit_shortens_every_delay() {
        let limit = Duration::from_millis(300);
        assert_eq!(
            delay(Duration::ZERO, limit),
            Some(Duration::from_millis(10))
        );
    }

    #[test]
    fn a_call_whose_reads_reach_github_between_tries_still_waits_only_the_limit() {
        if crate::test_support::ran_in_isolated_child(|_, command| {
            command.env("THIRDSHIFT_CONNECTION_WAIT_MS", "300");
        }) {
            return;
        }
        assert!(
            !wait(Instant::now(), "test", Interruption::Ordinary).unwrap(),
            "no Command is running, so nothing waits"
        );
        begin();
        let first_try = Instant::now();
        let mut tries = 0;
        while wait(first_try, "test", Interruption::Ordinary).unwrap() {
            tries += 1;
            // A checking read reached GitHub, ending the outage.
            reached();
        }
        assert!(tries > 1, "{tries}");
        assert!(first_try.elapsed() >= Duration::from_millis(300));
        assert!(first_try.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn gh_failures_to_connect_are_told_from_answers() {
        for (stderr, failure) in [
            (
                "error connecting to api.github.com\ncheck your internet connection or https://githubstatus.com",
                Some(Failure::not_sent(Cause::Unresolved)),
            ),
            (
                "Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: no such host",
                Some(Failure::not_sent(Cause::Unresolved)),
            ),
            (
                "Get \"https://api.github.com/x\": dial tcp 140.82.112.6:443: connect: connection refused",
                Some(Failure::not_sent(Cause::Refused)),
            ),
            (
                "Get \"https://api.github.com/x\": dial tcp 140.82.112.6:443: i/o timeout",
                Some(Failure::not_sent(Cause::TimedOut)),
            ),
            (
                "net/http: TLS handshake timeout",
                Some(Failure::not_sent(Cause::TimedOut)),
            ),
            (
                "dial tcp 140.82.112.6:443: connect: network is unreachable",
                Some(Failure::not_sent(Cause::Unreachable)),
            ),
            (
                "Put \"https://api.github.com/x\": read tcp 10.0.0.2:5000->140.82.112.6:443: read: connection reset by peer",
                Some(Failure::unknown(Cause::Reset)),
            ),
            (
                "Post \"https://api.github.com/graphql\": context deadline exceeded (Client.Timeout exceeded while awaiting headers)",
                Some(Failure::unknown(Cause::TimedOut)),
            ),
            (
                "Get \"https://api.github.com\": EOF",
                Some(Failure::unknown(Cause::Closed)),
            ),
            ("gh: Bad credentials (HTTP 401)", None),
            (
                "gh: Resource not accessible by integration (HTTP 403)",
                None,
            ),
            ("GraphQL: API rate limit exceeded (HTTP 403)", None),
            ("gh: Bad Gateway (HTTP 502)", None),
            ("gh: Not Found (HTTP 404)", None),
            (
                "Pull request is not mergeable: the base branch policy prohibits the merge",
                None,
            ),
            (
                "To get started with GitHub CLI, please run: gh auth login",
                None,
            ),
            ("unexpected end of JSON input", None),
            ("", None),
        ] {
            assert_eq!(Failure::of_gh(stderr.as_bytes()), failure, "{stderr}");
        }
    }

    #[test]
    fn git_failures_to_connect_are_told_from_answers() {
        for (stderr, failure) in [
            (
                "fatal: unable to access 'https://github.com/a/b/': Could not resolve host: github.com",
                Some(Failure::not_sent(Cause::Unresolved)),
            ),
            (
                "fatal: unable to access 'https://github.com/a/b/': Failed to connect to github.com port 443 after 3 ms: Couldn't connect to server",
                Some(Failure::not_sent(Cause::Refused)),
            ),
            (
                "fatal: unable to access 'https://github.com/a/b/': Failed to connect to github.com port 443: Connection timed out",
                Some(Failure::not_sent(Cause::TimedOut)),
            ),
            (
                "ssh: connect to host github.com port 22: Connection refused\nfatal: Could not read from remote repository.",
                Some(Failure::not_sent(Cause::Refused)),
            ),
            (
                "error: RPC failed; curl 56 OpenSSL SSL_read: Connection reset by peer, errno 104\nfatal: the remote end hung up unexpectedly",
                Some(Failure::unknown(Cause::Reset)),
            ),
            (
                "error: RPC failed; curl 18 transfer closed with outstanding read data remaining\nfatal: early EOF",
                Some(Failure::unknown(Cause::Closed)),
            ),
            (
                "remote: Invalid username or password.\nfatal: Authentication failed for 'https://github.com/a/b/'",
                None,
            ),
            (
                "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
                None,
            ),
            (
                "fatal: unable to access 'https://github.com/a/b/': The requested URL returned error: 502",
                None,
            ),
            (
                "error: RPC failed; HTTP 403 curl 22 The requested URL returned error: 403\nfatal: the remote end hung up unexpectedly",
                None,
            ),
            (
                " ! [rejected]        issue-7 -> issue-7 (stale info)\nerror: failed to push some refs",
                None,
            ),
            ("fatal: couldn't find remote ref absent", None),
            ("", None),
        ] {
            assert_eq!(Failure::of_git(stderr.as_bytes()), failure, "{stderr}");
        }
    }
}
