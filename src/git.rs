//! Running `git` in a directory.

use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};

use crate::process::{self, Control, Interruption};
use crate::progress;

#[cfg(test)]
mod execution_tests;
mod transport;

/// `git` bound to a working directory. Output is captured, never passed
/// through, so stdout stays reserved for the PR URL.
pub struct Git {
    dir: PathBuf,
    interruption: Interruption,
}

impl Git {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Git {
            dir: dir.into(),
            interruption: Interruption::Ordinary,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// An independent view for finishing work in the same directory. It
    /// ignores recorded interruption without changing this or other views.
    pub fn completion(&self) -> Self {
        Git {
            dir: self.dir.clone(),
            interruption: Interruption::Completion,
        }
    }

    /// Run `git <args>` and return its trimmed stdout. If it exits non-zero,
    /// fail with git's own `error:` or `fatal:` line, if it wrote one, then
    /// the last lines of its stderr and of its stdout, where a hook's
    /// explanation can end up. While it fails on a lock file another git
    /// holds, or on a ref another git moved meanwhile, as when a Spec run's
    /// Tickets fetch or create worktrees from one Launch directory at once,
    /// it is run again, for up to [`LOCK_WAIT`]. An `ls-remote` or `fetch`
    /// that fails to reach origin in transport is run again, up to
    /// [`TRANSPORT_ATTEMPTS`] times in all, after a progress line each time.
    pub fn run(&self, args: &[&str]) -> Result<String> {
        self.run_checked(args, || Ok(()))
    }

    /// Run `git <args>` and return its raw stdout, failing exactly as
    /// [`Git::run`] does. Neither decoded nor trimmed, so a NUL-delimited
    /// listing (`-z`) keeps every byte of every name.
    pub fn run_bytes(&self, args: &[&str]) -> Result<Vec<u8>> {
        let output = self.retried_output(args)?;
        command_result(args, &output).map(|_| output.stdout)
    }

    /// Read a file from a commit tree, resolving symlinks within that tree.
    pub(crate) fn committed_file(&self, commit: &str, path: &str) -> Result<Vec<u8>> {
        let args = [
            "cat-file",
            "--batch=%(objecttype)",
            "--follow-symlinks",
            "-z",
        ];
        let object = format!("{commit}:{path}\0");
        let output = self.output_with_input(&args, Some(object.as_bytes()))?;
        if !output.status.success() {
            command_result(&args, &output)?;
        }
        // For our single request, only a resolved blob has this header.
        // Missing objects and links outside the tree have separate records.
        let contents = output
            .stdout
            .strip_prefix(b"blob\n")
            .and_then(|record| record.strip_suffix(b"\n"))
            .context("path does not resolve to a file in the commit")?;
        Ok(contents.to_vec())
    }

    /// Keep a caller's authority check around every subprocess, including
    /// retries. A completed helper cannot authorize its next command attempt.
    pub(crate) fn run_checked(
        &self,
        args: &[&str],
        check: impl Fn() -> Result<()>,
    ) -> Result<String> {
        let output = self.retried_output_checked(args, &check)?;
        command_result(args, &output)
    }

    /// A destructive transition has different authority before and after
    /// success. Failed attempts (including execution errors) still need an
    /// outcome check before retrying, with the original failure preserved.
    pub(crate) fn run_transition(
        &self,
        args: &[&str],
        before: impl Fn() -> Result<()>,
        after: impl Fn(&Result<Output>) -> Result<()>,
    ) -> Result<String> {
        let output = Self::retry_output(|| {
            before()?;
            let result = self.output(args);
            if let Err(authority) = after(&result) {
                let failure = match &result {
                    Ok(output) => command_result(args, output).err(),
                    Err(error) => Some(anyhow::anyhow!("{error:#}")),
                };
                return match failure {
                    Some(failure) => Err(authority).context(format!("{failure:#}")),
                    None => Err(authority),
                };
            }
            result
        })?;
        command_result(args, &output)
    }

    /// A probe's trimmed stdout, or no answer for a completed nonzero exit.
    /// Interruption and transport failures remain errors, never absence.
    pub fn run_optional(&self, args: &[&str]) -> Result<Option<String>> {
        let output = self.retried_output(args)?;
        Ok(output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
    }

    fn retried_output(&self, args: &[&str]) -> Result<Output> {
        self.retried_output_checked(args, &|| Ok(()))
    }

    fn retried_output_checked(
        &self,
        args: &[&str],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Output> {
        let attempt = || {
            Self::retry_output(|| {
                check()?;
                let result = self.output(args);
                check()?;
                result
            })
        };
        if let Some(push) = Push::of(args) {
            return self.push_confirmed(&push, &attempt, check);
        }
        if !reads_remote(args) {
            return attempt();
        }
        // A read of origin that cannot connect waits for the connection
        // while a Command runs. Otherwise, as on an HTTP 5xx, a read a
        // dropped connection failed is tried again after one then two
        // seconds. Other mutations never are.
        let mut tried = 1;
        let mut first_failure = None;
        loop {
            let output = attempt()?;
            if output.status.success() {
                crate::connection::reached();
                return Ok(output);
            }
            if let Some(failure) = crate::connection::Failure::of_git(&output.stderr)
                && crate::connection::active()
            {
                if crate::connection::wait(
                    *first_failure.get_or_insert_with(Instant::now),
                    &format!("{}: {}", command_name(args), failure.cause),
                    self.interruption,
                )? {
                    continue;
                }
                return Ok(output);
            }
            crate::connection::reached();
            if tried == TRANSPORT_ATTEMPTS || !transport::is_transient(&output.stderr) {
                return Ok(output);
            }
            let cause = command_result(args, &output).unwrap_err();
            let cause = format!("{cause:#}");
            let cause = cause.lines().next().unwrap_or_default();
            progress::step(format_args!(
                "{cause} (attempt {tried}/{TRANSPORT_ATTEMPTS}); retrying in {tried}s"
            ));
            self.interruption
                .pause(Duration::from_secs(u64::from(tried)))?;
            tried += 1;
        }
    }

    /// Push as `attempt` does. When it cannot connect while a Command runs,
    /// whether or not the request left, read origin's ref: a push that took
    /// effect succeeded, one origin shows not taken is sent again within the
    /// Connection wait counted from its first failure, and anything else
    /// keeps the failure for the caller.
    fn push_confirmed(
        &self,
        push: &Push,
        attempt: &dyn Fn() -> Result<Output>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Output> {
        let mut first_failure = None;
        loop {
            let output = attempt()?;
            let Some(failure) = crate::connection::Failure::of_git(&output.stderr)
                .filter(|_| !output.status.success() && crate::connection::active())
            else {
                crate::connection::reached();
                return Ok(output);
            };
            let first_failure = *first_failure.get_or_insert_with(Instant::now);
            let Ok(remote) = self.remote_ref(&push.reference, check) else {
                return Ok(output);
            };
            if remote == push.target {
                progress::step(format_args!(
                    "the push to {} took effect, though the connection lost its answer",
                    push.reference
                ));
                return Ok(Output {
                    status: std::os::unix::process::ExitStatusExt::from_raw(0),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                });
            }
            if !push.expected.allows(remote.as_deref())
                || !crate::connection::wait(
                    first_failure,
                    &format!("git push to {}: {}", push.reference, failure.cause),
                    self.interruption,
                )?
            {
                return Ok(output);
            }
        }
    }

    /// The commit origin's `reference` names, as origin itself answers.
    fn remote_ref(
        &self,
        reference: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Option<String>> {
        let args = ["ls-remote", "origin", reference];
        let output = self.retried_output_checked(&args, check)?;
        let listed = command_result(&args, &output)?;
        Ok(listed.lines().find_map(|line| {
            let (commit, name) = line.split_once('\t')?;
            (name == reference).then(|| commit.to_string())
        }))
    }

    fn retry_output(attempt: impl Fn() -> Result<Output>) -> Result<Output> {
        let deadline = Instant::now() + LOCK_WAIT;
        let mut output = attempt()?;
        while !output.status.success() && held_lock(&output.stderr) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            output = attempt()?;
        }
        Ok(output)
    }

    /// The repository's common git directory, the one its worktrees share.
    pub fn common_dir(&self) -> Result<PathBuf> {
        Ok(self.dir.join(self.run(&["rev-parse", "--git-common-dir"])?))
    }

    /// The checkout's top level, administrative and common directories and
    /// verified HEAD, read by one process because spawning git is the cost
    /// of observing them. Each is trimmed as [`Git::run`] trims. Output that
    /// is not four lines, as from a path with a newline in it, is observed
    /// again one value per process, so no path is guessed at.
    pub fn checkout_location(&self) -> Result<CheckoutLocation> {
        let observed = self.run(&[
            "rev-parse",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
            "--verify",
            "HEAD",
        ])?;
        let [root, admin, common, head] = match observed.lines().collect::<Vec<_>>()[..] {
            [root, admin, common, head] => {
                [root, admin, common, head].map(|line| line.trim().to_string())
            }
            _ => [
                self.run(&["rev-parse", "--show-toplevel"])?,
                self.run(&["rev-parse", "--absolute-git-dir"])?,
                self.run(&["rev-parse", "--git-common-dir"])?,
                self.run(&["rev-parse", "--verify", "HEAD"])?,
            ],
        };
        Ok(CheckoutLocation {
            root: PathBuf::from(root),
            admin: PathBuf::from(admin),
            common: self.dir.join(common),
            head,
        })
    }

    /// Wait for, then hold until the file returned is dropped, a lock on the
    /// file `name` in the repository's common git directory, which every Run
    /// from one Launch directory shares. Ordinary acquisition stops for a
    /// recorded interruption; completion acquisition keeps waiting. Contention
    /// is polled every 100 ms without a deadline, and the file is never removed.
    pub fn lock(&self, name: &str) -> Result<File> {
        self.lock_checked(name, &|| Ok(()))
    }

    fn lock_checked(&self, name: &str, check: &dyn Fn() -> Result<()>) -> Result<File> {
        let common = self
            .dir
            .join(self.run_checked(&["rev-parse", "--git-common-dir"], check)?);
        let path = common.join(name);
        check()?;
        self.interruption.check()?;
        let file = File::create(&path).with_context(|| format!("can't open {}", path.display()))?;
        loop {
            self.interruption.check()?;
            check()?;
            match file.try_lock() {
                Ok(()) => {
                    self.interruption.check()?;
                    return Ok(file);
                }
                Err(TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(TryLockError::Error(error)) => {
                    return Err(error).with_context(|| format!("can't lock {}", path.display()));
                }
            }
        }
    }

    /// Keep fetch's local connectivity check away from incomplete or
    /// disappearing Worktree heads. Acquisition and disposal take this
    /// after the worktree ownership lock; fetch takes only this lock.
    pub fn lock_worktree_refs(&self) -> Result<File> {
        self.lock("thirdshift-worktree-refs.lock")
    }

    /// Whether origin has the branch `branch`, as origin itself answers.
    pub fn on_origin(&self, branch: &str) -> Result<bool> {
        self.on_origin_checked(branch, || Ok(()))
    }

    pub(crate) fn on_origin_checked(
        &self,
        branch: &str,
        check: impl Fn() -> Result<()>,
    ) -> Result<bool> {
        let reference = format!("refs/heads/{branch}");
        let found = self.run_checked(&["ls-remote", "--heads", "origin", &reference], check)?;
        Ok(!found.is_empty())
    }

    /// Fetch origin without automatic maintenance: worktree disposal must
    /// pass ownership inspection, never a fetch's implicit pruning.
    pub fn fetch(&self, branches: &[&str]) -> Result<()> {
        self.fetch_checked(branches, || Ok(()))
    }

    /// An acquired operation rechecks ownership after waiting for refs and
    /// before the fetch can change them. The refs lock remains local to fetch.
    pub(crate) fn fetch_checked(
        &self,
        branches: &[&str],
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let _lock = self.lock_checked("thirdshift-worktree-refs.lock", &check)?;
        let mut args = vec!["fetch", "--no-auto-maintenance", "origin"];
        args.extend_from_slice(branches);
        self.run_checked(&args, check)?;
        Ok(())
    }

    /// Push `branch` to origin without local hooks: sessions and CI check
    /// the work, and a rejecting hook must not strand Failed run salvage.
    /// The caller proves `expected_head` is an ancestor of the pinned `head`.
    /// The lease guards deletion/replacement; it never authorizes discarding history.
    pub(crate) fn push_checked(
        &self,
        branch: &str,
        head: &str,
        expected_head: Option<&str>,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let lease = format!(
            "--force-with-lease=refs/heads/{branch}:{}",
            expected_head.unwrap_or("")
        );
        let refspec = format!("{head}:refs/heads/{branch}");
        progress::step(format_args!("pushing {branch}"));
        self.run_checked(&["push", "--no-verify", &lease, "origin", &refspec], check)?;
        origin_matched(branch, head);
        Ok(())
    }

    /// Whether a merge is in progress in this directory.
    pub fn merge_in_progress(&self) -> Result<bool> {
        self.succeeds(&["rev-parse", "-q", "--verify", "MERGE_HEAD"])
    }

    /// Run `git <args>` and report whether it exited zero, for commands whose
    /// exit status is the answer. Only a completed nonzero exit is false;
    /// interruption and transport failures remain errors.
    pub fn succeeds(&self, args: &[&str]) -> Result<bool> {
        Ok(self.output(args)?.status.success())
    }

    fn output(&self, args: &[&str]) -> Result<Output> {
        self.output_with_input(args, None)
    }

    fn output_with_input(&self, args: &[&str], input: Option<&[u8]>) -> Result<Output> {
        #[cfg(not(test))]
        let mut command = std::process::Command::new("git");
        #[cfg(test)]
        let mut command = crate::test_support::git_command();
        process::output(
            command.args(args).current_dir(&self.dir),
            input,
            Control {
                name: &format!("git {}", args.join(" ")),
                interruption: self.interruption,
                stop: &|child| process::stop(child, &[libc::SIGTERM]),
            },
        )
    }
}

fn command_result(args: &[&str], output: &Output) -> Result<String> {
    if !output.status.success() {
        let tail = [error_first(&output.stderr), last_lines(&output.stdout)].concat();
        let mut message = format!("git {} failed", args.join(" "));
        if !tail.is_empty() {
            message = format!("{message}: {}", tail.join("\n"));
        }
        bail!(message);
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// When origin's branch was last confirmed to match the local work, during
/// this Command, and at which head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OriginMatch {
    pub head: String,
    pub at: DateTime<Utc>,
}

/// The last [`OriginMatch`] of each branch, by branch name.
static ORIGIN_MATCHED: std::sync::Mutex<BTreeMap<String, OriginMatch>> =
    std::sync::Mutex::new(BTreeMap::new());

/// Origin's `branch` was just confirmed to be the local work's `head`.
pub(crate) fn origin_matched(branch: &str, head: &str) {
    ORIGIN_MATCHED.lock().unwrap().insert(
        branch.to_string(),
        OriginMatch {
            head: head.to_string(),
            at: Utc::now(),
        },
    );
}

/// When origin's `branch` was last confirmed to match the local work during
/// this Command, if it was.
pub(crate) fn last_origin_match(branch: &str) -> Option<OriginMatch> {
    ORIGIN_MATCHED.lock().unwrap().get(branch).cloned()
}

/// Where a checkout is, as [`Git::checkout_location`] reads it.
pub struct CheckoutLocation {
    pub root: PathBuf,
    pub admin: PathBuf,
    pub common: PathBuf,
    pub head: String,
}

/// How many times a read of origin is run while it fails in transport.
const TRANSPORT_ATTEMPTS: u32 = 3;

/// `git` and its command, as progress lines name a call.
fn command_name(args: &[&str]) -> String {
    let command = args.iter().find(|arg| !arg.starts_with('-')).unwrap_or(&"");
    format!("git {command}")
}

/// One ref a `git push` to origin sets or deletes, from a full commit, as
/// thirdshift's own pushes do: what origin shows once it took effect, and
/// what it may show for the push to be sent again.
#[derive(Debug, PartialEq, Eq)]
struct Push {
    reference: String,
    /// The commit the ref names once the push took effect; none to delete.
    target: Option<String>,
    expected: Expected,
}

/// What origin's ref may name for a push that did not take effect to be
/// sent again: its lease's, or, without one, anything but the target.
#[derive(Debug, PartialEq, Eq)]
enum Expected {
    Any,
    Lease(Option<String>),
}

impl Expected {
    fn allows(&self, remote: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Lease(expected) => expected.as_deref() == remote,
        }
    }
}

impl Push {
    /// The push `args` make, when it is one ref from a full commit, or a
    /// deletion, to origin. Anything else has no read to settle it.
    fn of(args: &[&str]) -> Option<Self> {
        let ("push", rest) = args.split_first().map(|(first, rest)| (*first, rest))? else {
            return None;
        };
        let full = |name: &str| {
            if name.starts_with("refs/") {
                name.to_string()
            } else {
                format!("refs/heads/{name}")
            }
        };
        let commit = |name: &str| {
            (matches!(name.len(), 40 | 64) && name.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .then(|| name.to_string())
        };
        let mut lease = None;
        let mut delete = false;
        let mut positional = Vec::new();
        for arg in rest {
            if let Some(value) = arg.strip_prefix("--force-with-lease=") {
                lease = Some(value);
            } else if matches!(*arg, "--delete" | "-d") {
                delete = true;
            } else if !arg.starts_with('-') {
                positional.push(*arg);
            }
        }
        let ["origin", refspec] = positional[..] else {
            return None;
        };
        let (target, destination) = match refspec.split_once(':') {
            None if delete => (None, refspec),
            Some(("", destination)) if !delete => (None, destination),
            Some((source, destination)) if !delete => (Some(commit(source)?), destination),
            _ => return None,
        };
        let reference = full(destination);
        let expected = match lease {
            None => Expected::Any,
            Some(lease) => {
                let (leased, value) = lease.split_once(':')?;
                if full(leased) != reference {
                    return None;
                }
                Expected::Lease(match value {
                    "" => None,
                    value => Some(commit(value)?),
                })
            }
        };
        Some(Self {
            reference,
            target,
            expected,
        })
    }
}

/// Whether `args` is a git command that only reads a remote, such as
/// origin, over the network: `ls-remote` or `fetch`, after any of git's own
/// options such as `-c`.
fn reads_remote(args: &[&str]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            "-c" | "-C" => {
                args.next();
            }
            option if option.starts_with('-') => {}
            command => return matches!(command, "ls-remote" | "fetch"),
        }
    }
    false
}

/// How long [`Git::run`] keeps trying a command that fails on a lock file
/// or on a ref another git moved meanwhile.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// Whether git's `stderr` says it failed because a lock file, such as
/// `config.lock` or a ref's, already exists, or because another git moved a
/// ref between reading and updating it, as two fetches of one branch can,
/// in older git's wording or git 2.52's.
fn held_lock(stderr: &[u8]) -> bool {
    let stderr = String::from_utf8_lossy(stderr);
    stderr.contains(".lock': File exists")
        || stderr.contains("could not lock config file")
        || (stderr.contains("cannot lock ref") && stderr.contains("but expected"))
        || stderr.contains("incorrect old value provided")
}

/// The most lines of each stream a failure reports.
const MAX_LINES: usize = 10;

/// The last `MAX_LINES` non-empty lines of `stream`, trimmed.
fn last_lines(stream: &[u8]) -> Vec<String> {
    let mut lines = non_empty_lines(stream);
    lines.drain(..lines.len().saturating_sub(MAX_LINES));
    lines
}

/// The lines of a failed git's `stderr` to report, `MAX_LINES` at most: the
/// first line starting `error:` or `fatal:`, which says what went wrong,
/// then the last of the others. With no such line, its last lines. So a
/// reader of the first line alone, as of a child Run's cause, reads git's
/// error and not a banner such as a fetch's `From <url>`.
fn error_first(stderr: &[u8]) -> Vec<String> {
    let mut lines = non_empty_lines(stderr);
    let error = lines
        .iter()
        .position(|line| line.starts_with("error:") || line.starts_with("fatal:"))
        .map(|at| lines.remove(at));
    let others = MAX_LINES - usize::from(error.is_some());
    lines.drain(..lines.len().saturating_sub(others));
    error.into_iter().chain(lines).collect()
}

/// The non-empty lines of `stream`, trimmed.
fn non_empty_lines(stream: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stream)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect()
}

#[cfg(test)]
mod tests {

    use super::*;

    /// A repository in a temp directory, with an identity and one commit, and
    /// a bare repository beside it as its `origin`. No global or system
    /// config is read.
    pub(super) fn repo_with_origin() -> (tempfile::TempDir, Git) {
        let temp = tempfile::TempDir::new().unwrap();
        let isolated = |dir: &Path, args: &[&str]| {
            let status = crate::test_support::git_command()
                .args(args)
                .current_dir(dir)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        isolated(temp.path(), &["init", "-q", "--bare", "origin.git"]);
        isolated(temp.path(), &["init", "-q", "-b", "main", "work"]);
        let work = temp.path().join("work");
        for (key, value) in [
            ("user.name", "Test Runner"),
            ("user.email", "runner@example.com"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
            ("remote.origin.url", "../origin.git"),
        ] {
            isolated(&work, &["config", key, value]);
        }
        isolated(&work, &["commit", "-q", "--allow-empty", "-m", "Initial"]);
        (temp, Git::new(work))
    }

    #[test]
    fn a_failure_includes_a_hooks_output_and_gits_own_error() {
        let (_temp, git) = repo_with_origin();
        let hook = git.dir().join(".git/hooks/pre-push");
        crate::test_support::write_executable(&hook, "#!/bin/sh\necho 'hook says no'\nexit 1\n");

        let error = git
            .run(&["push", "origin", "main"])
            .unwrap_err()
            .to_string();

        assert!(error.contains("hook says no"), "{error}");
        assert!(error.contains("failed to push some refs"), "{error}");
    }

    #[test]
    fn a_failure_starts_with_gits_own_error_line() {
        let (_temp, git) = repo_with_origin();
        let alias = "alias.fetch-main=!printf '%s\\n' \
                     'From https://github.com/acme/widgets' \
                     ' * branch            main       -> FETCH_HEAD' \
                     '   93d8147..8cf48f0  main       -> origin/main' \
                     'error: some local refs could not be updated' \
                     'error: try again' >&2; \
                     echo fetched; exit 1";

        let error = git
            .run(&["-c", alias, "fetch-main"])
            .unwrap_err()
            .to_string();

        let lines: Vec<&str> = error.lines().collect();
        assert!(
            lines[0].ends_with(" fetch-main failed: error: some local refs could not be updated"),
            "{error}"
        );
        assert_eq!(
            lines[1..],
            [
                "From https://github.com/acme/widgets",
                "* branch            main       -> FETCH_HEAD",
                "93d8147..8cf48f0  main       -> origin/main",
                "error: try again",
                "fetched",
            ]
        );
    }

    #[test]
    fn a_failure_includes_stdout() {
        let (_temp, git) = repo_with_origin();

        let error = git
            .run(&["-c", "alias.fail=!echo $((6 * 7)); exit 1", "fail"])
            .unwrap_err()
            .to_string();

        assert!(error.ends_with(": 42"), "{error}");
    }

    #[test]
    fn a_failure_keeps_only_the_last_lines_of_a_stream() {
        let (_temp, git) = repo_with_origin();

        let error = git
            .run(&["-c", "alias.fail=!seq 1 100; exit 1", "fail"])
            .unwrap_err()
            .to_string();

        assert!(error.contains("\n100"), "{error}");
        assert!(!error.contains("\n50\n"), "{error}");
    }

    #[test]
    fn gits_own_error_line_is_kept_however_many_lines_follow_it() {
        let (_temp, git) = repo_with_origin();

        let error = git
            .run(&[
                "-c",
                "alias.fail=!{ echo 'fatal: no'; seq 1 100; } >&2; exit 1",
                "fail",
            ])
            .unwrap_err()
            .to_string();

        let lines: Vec<&str> = error.lines().collect();
        assert!(lines[0].ends_with(" fail failed: fatal: no"), "{error}");
        assert_eq!(
            lines[1..],
            ["92", "93", "94", "95", "96", "97", "98", "99", "100"]
        );
    }

    #[test]
    fn a_lock_another_git_holds_is_waited_for() {
        let commands: [(&str, &[&str]); 2] = [
            (".git/config.lock", &["config", "thirdshift.test", "yes"]),
            (
                ".git/refs/heads/other.lock",
                &["update-ref", "refs/heads/other", "HEAD"],
            ),
        ];
        for (lock, args) in commands {
            let (_temp, git) = repo_with_origin();
            let lock = git.dir().join(lock);
            std::fs::write(&lock, "").unwrap();
            let released = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                std::fs::remove_file(lock).unwrap();
            });

            let result = git.run(args);

            released.join().unwrap();
            result.unwrap();
        }
    }

    #[test]
    fn a_ref_another_git_moved_meanwhile_is_tried_again() {
        // The race as older git words it, then as git 2.52 does.
        for error in [
            "error: cannot lock ref 'refs/remotes/origin/main': is at 1 but expected 2",
            "error: fetching ref refs/remotes/origin/main failed: incorrect old value provided",
        ] {
            let (temp, git) = repo_with_origin();
            let moved = temp.path().join("moved");
            let alias = format!(
                "alias.race=!test -f {0} && exit 0; touch {0}; echo \"{error}\" >&2; exit 1",
                moved.display()
            );

            git.run(&["-c", &alias, "race"]).unwrap();
        }
    }

    #[test]
    fn a_fetch_still_reports_a_missing_required_ref() {
        let (_temp, git) = repo_with_origin();
        git.run(&["push", "--no-verify", "origin", "main"]).unwrap();

        let error = git.fetch(&["absent"]).unwrap_err().to_string();

        assert!(error.contains("couldn't find remote ref absent"), "{error}");
    }

    #[test]
    fn a_fetch_still_reports_a_transport_failure() {
        let (_temp, git) = repo_with_origin();
        git.run(&["config", "remote.origin.url", "../absent.git"])
            .unwrap();

        let error = git.fetch(&["main"]).unwrap_err().to_string();

        assert!(
            error.contains("does not appear to be a git repository"),
            "{error}"
        );
    }

    #[test]
    fn a_fetch_still_reports_a_missing_required_object() {
        let (temp, git) = repo_with_origin();
        let initial = git.run(&["rev-parse", "HEAD"]).unwrap();
        git.run(&["commit", "-q", "--allow-empty", "-m", "Required commit"])
            .unwrap();
        let required = git.run(&["rev-parse", "HEAD"]).unwrap();
        git.run(&["push", "--no-verify", "origin", "main"]).unwrap();
        git.run(&["reset", "--hard", &initial]).unwrap();
        for objects in [
            git.dir().join(".git/objects"),
            temp.path().join("origin.git/objects"),
        ] {
            std::fs::remove_file(objects.join(&required[..2]).join(&required[2..])).unwrap();
        }

        let error = git.fetch(&["main"]).unwrap_err().to_string();

        assert!(
            error.contains("git fetch") && error.contains("failed"),
            "{error}"
        );
        assert!(error.contains(&required), "{error}");
    }

    /// Make origin's `pack` side (`uploadpack`, which serves `ls-remote` and
    /// `fetch`, or `receivepack`, which serves `push`) write `stderr` and
    /// fail its first `fails` connections. The file returned counts them.
    pub(super) fn origin_fails(
        temp: &tempfile::TempDir,
        git: &Git,
        pack: &str,
        fails: u32,
        stderr: &str,
    ) -> PathBuf {
        let count = temp.path().join(format!("{pack}-connections"));
        let script = temp.path().join(pack);
        let serve = if pack == "uploadpack" {
            "upload-pack"
        } else {
            "receive-pack"
        };
        crate::test_support::write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 n=$(($(cat '{count}' 2>/dev/null || echo 0) + 1))\n\
                 echo $n > '{count}'\n\
                 if [ $n -le {fails} ]; then printf '%s\\n' '{stderr}' >&2; exit 128; fi\n\
                 exec git {serve} \"$@\"\n",
                count = count.display(),
            ),
        );
        git.run(&[
            "config",
            &format!("remote.origin.{pack}"),
            &script.display().to_string(),
        ])
        .unwrap();
        count
    }

    fn connections(count: &Path) -> u32 {
        std::fs::read_to_string(count)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    pub(super) const DROPPED_STREAM: &str =
        "error: RPC failed; curl 16 Error in the HTTP2 framing layer";

    #[test]
    fn an_ls_remote_a_dropped_stream_failed_is_run_again() {
        let (temp, git) = repo_with_origin();
        git.run(&["push", "--no-verify", "origin", "main"]).unwrap();
        let count = origin_fails(&temp, &git, "uploadpack", 1, DROPPED_STREAM);

        assert!(git.on_origin("main").unwrap());
        assert_eq!(connections(&count), 2);
    }

    #[test]
    fn a_fetch_a_dropped_stream_failed_is_run_again() {
        let (temp, git) = repo_with_origin();
        git.run(&["push", "--no-verify", "origin", "main"]).unwrap();
        let count = origin_fails(&temp, &git, "uploadpack", 1, DROPPED_STREAM);

        git.fetch(&["main"]).unwrap();

        assert_eq!(connections(&count), 2);
        git.run(&["rev-parse", "--verify", "FETCH_HEAD"]).unwrap();
    }

    #[test]
    fn a_read_of_origin_failing_in_transport_throughout_fails_with_the_last_cause() {
        let (temp, git) = repo_with_origin();
        let count = origin_fails(&temp, &git, "uploadpack", 3, DROPPED_STREAM);
        let started = Instant::now();

        let error = git.on_origin("main").unwrap_err().to_string();

        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(connections(&count), 3);
        assert!(
            error.starts_with(&format!(
                "git ls-remote --heads origin refs/heads/main failed: {DROPPED_STREAM}"
            )),
            "{error}"
        );
    }

    #[test]
    fn a_read_of_origin_failing_permanently_is_run_once() {
        for stderr in [
            "fatal: Authentication failed for https://github.com/acme/widgets/",
            "remote: Repository not found.",
            "fatal: something nobody has classified",
        ] {
            let (temp, git) = repo_with_origin();
            let count = origin_fails(&temp, &git, "uploadpack", 3, stderr);

            let error = git.fetch(&["main"]).unwrap_err().to_string();

            assert_eq!(connections(&count), 1, "{stderr}");
            assert!(error.contains(stderr), "{error}");
        }
    }

    #[test]
    fn a_fetch_of_a_missing_ref_over_protocol_v0_is_run_once() {
        let (temp, git) = repo_with_origin();
        git.run(&["push", "--no-verify", "origin", "main"]).unwrap();
        git.run(&["config", "protocol.version", "0"]).unwrap();
        let count = origin_fails(&temp, &git, "uploadpack", 0, "");
        let error = git.fetch(&["absent"]).unwrap_err().to_string();
        assert_eq!(connections(&count), 1, "{error}");
    }

    #[test]
    fn a_push_failing_in_transport_is_attempted_once() {
        let (temp, git) = repo_with_origin();
        let count = origin_fails(&temp, &git, "receivepack", 1, DROPPED_STREAM);
        let head = git.run(&["rev-parse", "HEAD"]).unwrap();

        let error = git
            .push_checked("main", &head, None, || Ok(()))
            .unwrap_err()
            .to_string();

        assert_eq!(connections(&count), 1);
        assert!(error.contains(DROPPED_STREAM), "{error}");
    }

    /// A receive-pack for origin that, on its first connection, runs
    /// `first` against origin, then fails as a dropped connection does.
    fn first_push_lost(temp: &tempfile::TempDir, git: &Git, first: &str) -> PathBuf {
        let count = temp.path().join("receivepack-connections");
        let script = temp.path().join("receivepack");
        crate::test_support::write_executable(
            &script,
            &format!(
                "#!/bin/sh\n\
                 n=$(($(cat '{count}' 2>/dev/null || echo 0) + 1))\n\
                 echo $n > '{count}'\n\
                 if [ $n -eq 1 ]; then\n\
                   git --git-dir=\"$1\" {first}\n\
                   echo 'error: RPC failed; curl 56 Recv failure: Connection reset by peer' >&2\n\
                   exit 128\n\
                 fi\n\
                 exec git receive-pack \"$@\"\n",
                count = count.display(),
            ),
        );
        git.run(&[
            "config",
            "remote.origin.receivepack",
            &script.display().to_string(),
        ])
        .unwrap();
        count
    }

    fn in_a_command(command: &mut std::process::Command) {
        command
            .env("THIRDSHIFT_CONNECTION_WAIT_MS", "60000")
            .env("THIRDSHIFT_CONNECTION_RETRY_MS", "20");
    }

    #[test]
    fn a_push_whose_answer_was_lost_is_settled_by_reading_origin() {
        if crate::test_support::ran_in_isolated_child(|_, command| in_a_command(command)) {
            return;
        }
        crate::connection::begin();
        let (temp, git) = repo_with_origin();
        let head = git.run(&["rev-parse", "HEAD"]).unwrap();
        git.run(&["push", "--no-verify", "origin", "HEAD:refs/heads/objects"])
            .unwrap();
        let count = first_push_lost(&temp, &git, &format!("update-ref refs/heads/main {head}"));

        git.push_checked("main", &head, None, || Ok(())).unwrap();

        assert_eq!(connections(&count), 1, "the push was sent again");
        assert_eq!(last_origin_match("main").unwrap().head, head);
    }

    #[test]
    fn a_deletion_whose_answer_was_lost_is_settled_by_reading_origin() {
        if crate::test_support::ran_in_isolated_child(|_, command| in_a_command(command)) {
            return;
        }
        crate::connection::begin();
        let (temp, git) = repo_with_origin();
        let head = git.run(&["rev-parse", "HEAD"]).unwrap();
        git.run(&["push", "--no-verify", "origin", "HEAD:refs/heads/reserved"])
            .unwrap();
        let count = first_push_lost(&temp, &git, "update-ref -d refs/heads/reserved");

        git.run(&[
            "push",
            "--no-verify",
            &format!("--force-with-lease=refs/heads/reserved:{head}"),
            "origin",
            ":refs/heads/reserved",
        ])
        .unwrap();

        assert_eq!(connections(&count), 1);
        assert!(!git.on_origin("reserved").unwrap());
    }

    #[test]
    fn a_push_that_could_not_connect_is_sent_again_once_origin_shows_it_did_not_take_effect() {
        if crate::test_support::ran_in_isolated_child(|_, command| in_a_command(command)) {
            return;
        }
        crate::connection::begin();
        let (temp, git) = repo_with_origin();
        let head = git.run(&["rev-parse", "HEAD"]).unwrap();
        let count = origin_fails(
            &temp,
            &git,
            "receivepack",
            4,
            "ssh: connect to host github.com port 22: Connection refused",
        );

        git.push_checked("main", &head, None, || Ok(())).unwrap();

        assert_eq!(connections(&count), 5);
        assert!(git.on_origin("main").unwrap());
    }

    #[test]
    fn a_push_whose_ref_someone_else_moved_keeps_its_failure() {
        if crate::test_support::ran_in_isolated_child(|_, command| in_a_command(command)) {
            return;
        }
        crate::connection::begin();
        let (temp, git) = repo_with_origin();
        let first = git.run(&["rev-parse", "HEAD"]).unwrap();
        git.run(&["push", "--no-verify", "origin", "main"]).unwrap();
        git.run(&["commit", "-q", "--allow-empty", "-m", "Elsewhere"])
            .unwrap();
        let elsewhere = git.run(&["rev-parse", "HEAD"]).unwrap();
        git.run(&["push", "--no-verify", "origin", "HEAD:refs/heads/objects"])
            .unwrap();
        git.run(&["reset", "-q", "--hard", &first]).unwrap();
        git.run(&["commit", "-q", "--allow-empty", "-m", "Ours"])
            .unwrap();
        let ours = git.run(&["rev-parse", "HEAD"]).unwrap();
        let count = first_push_lost(
            &temp,
            &git,
            &format!("update-ref refs/heads/main {elsewhere}"),
        );

        let error = git
            .push_checked("main", &ours, Some(&first), || Ok(()))
            .unwrap_err();

        assert_eq!(connections(&count), 1);
        assert!(
            format!("{error:#}").contains("Connection reset"),
            "{error:#}"
        );
    }

    #[test]
    fn a_push_from_a_full_commit_or_a_deletion_names_what_settles_it() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            Push::of(&[
                "push",
                "--no-verify",
                "--force-with-lease=refs/heads/issue-7:",
                "origin",
                &format!("{commit}:refs/heads/issue-7"),
            ]),
            Some(Push {
                reference: "refs/heads/issue-7".into(),
                target: Some(commit.into()),
                expected: Expected::Lease(None),
            })
        );
        assert_eq!(
            Push::of(&[
                "push",
                "--no-verify",
                &format!("--force-with-lease=refs/heads/thirdshift/pickup/7:{commit}"),
                "origin",
                ":refs/heads/thirdshift/pickup/7",
            ]),
            Some(Push {
                reference: "refs/heads/thirdshift/pickup/7".into(),
                target: None,
                expected: Expected::Lease(Some(commit.into())),
            })
        );
        assert_eq!(
            Push::of(&["push", "--no-verify", "origin", "--delete", "issue-7"]),
            Some(Push {
                reference: "refs/heads/issue-7".into(),
                target: None,
                expected: Expected::Any,
            })
        );
        for args in [
            &["push", "origin", "main"][..],
            &["push", "origin", "HEAD:refs/heads/main"],
            &["push", "elsewhere", &format!("{commit}:refs/heads/main")],
            &["push", "origin", "a:refs/heads/a", "b:refs/heads/b"],
            &[
                "push",
                "--force-with-lease=refs/heads/other:",
                "origin",
                &format!("{commit}:refs/heads/main"),
            ],
            &["fetch", "origin", "main"],
        ] {
            assert_eq!(Push::of(args), None, "{args:?}");
        }
    }

    #[test]
    fn only_ls_remote_and_fetch_read_a_remote() {
        assert!(reads_remote(&["ls-remote", "--heads", "origin"]));
        assert!(reads_remote(&[
            "-c",
            "http.version=HTTP/2",
            "fetch",
            "origin"
        ]));
        assert!(!reads_remote(&["push", "origin", "main"]));
        assert!(!reads_remote(&["-c", "alias.fetch=x", "status"]));
        assert!(!reads_remote(&["rev-parse", "--verify", "fetch"]));
    }

    #[test]
    fn a_failure_with_nothing_on_either_stream_says_only_that_git_failed() {
        let (_temp, git) = repo_with_origin();

        let error = git
            .run(&["-c", "alias.fail=!exit 1", "fail"])
            .unwrap_err()
            .to_string();

        assert_eq!(error, "git -c alias.fail=!exit 1 fail failed");
    }
}
