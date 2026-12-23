//! Test harness: runs the compiled `thirdshift` binary against real git and
//! fake `gh`, `claude` and `codex` executables, and, for email, a stand-in for Resend
//! ([`resend::ResendStandIn`]).
//!
//! Layout of a scenario's temp root:
//!
//! ```text
//! origin.git/        bare repo standing in for github.com/<owner>/<repo>;
//!                    it rejects non-fast-forward pushes, so no rebase or
//!                    force-push can reach it
//! home/              $HOME: .gitconfig with identity, the insteadOf rule and
//!                    auto maintenance off
//! home/.thirdshift/  the User config, config.toml, if the test writes one
//! home/.config/      $XDG_CONFIG_HOME, where an install receipt would be
//! installed/         a copy of thirdshift, if the test runs one to replace it
//! bin/               fake gh, claude and codex, first on PATH
//! tmp/               $TMPDIR, so leftover temp directories are visible
//! work/<repo>/       the launch clone, origin https://github.com/<owner>/<repo>.git
//! gh-state.json      fake GitHub state
//! claude-script.sh   what the fake agent does this test
//! claude-script.sh.<n>  what it does in the n-th session instead, if present
//! claude-script.sh.issue-<i>    what it does in sessions for issue <i>, if
//!                    present, taking precedence over the two above
//! claude-script.sh.issue-<i>.<k>  what it does in the k-th session for issue
//!                    <i>, if present, taking precedence over all the rest
//! claude-calls.json  what the fake agent was asked to do
//! claude-calls.json.after-result.<n>  stream lines the n-th session emits
//!                    after its closing result
//! claude-calls.json.final-message.<n>  the n-th session's final message
//! codex-calls.json   what the fake agent was asked to do on Codex, whose
//!                    sessions take the same scripts
//! codex-calls.json.final-message.<n>, codex-calls.json.error.<n>  the n-th
//!                    Codex session's final message, and the error it
//!                    failed with
//! gh-calls.json      every gh command run, by thirdshift or the fake agent
//! ```

#![allow(dead_code)]

#[path = "../../src/test_support/guidance.rs"]
pub mod guidance;

#[path = "../../src/test_support/executable.rs"]
mod executable;
pub use executable::write_executable;

pub mod clock;
pub mod concurrency;
pub mod fakes;
pub mod resend;
pub mod scoring;
pub mod session_trace;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Read field 22 of proc stat independently of the code under test.
pub(crate) fn linux_process_start_ticks(pid: u32) -> u64 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    stat.rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap()
        .parse()
        .unwrap()
}

use serde_json::{Value, json};
use tempfile::TempDir;

/// Copy an executable through a child process, as with [`write_executable`].
pub fn copy_executable(source: &Path, path: &Path) {
    let status = Command::new("cp").arg(source).arg(path).status().unwrap();
    assert!(status.success(), "could not copy {}", source.display());
}

fn terminal_attributes(fd: &impl std::os::fd::AsRawFd) -> libc::termios {
    // SAFETY: tcgetattr fills a valid termios using the open terminal descriptor.
    let mut attributes = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::tcgetattr(fd.as_raw_fd(), &mut attributes) },
        0,
        "tcgetattr: {}",
        std::io::Error::last_os_error()
    );
    attributes
}

fn same_terminal_attributes(saved: &libc::termios, restored: &libc::termios) -> bool {
    saved.c_iflag == restored.c_iflag
        && saved.c_oflag == restored.c_oflag
        && saved.c_cflag == restored.c_cflag
        && saved.c_lflag == restored.c_lflag
        && saved.c_cc == restored.c_cc
        // SAFETY: both termios values came from tcgetattr.
        && unsafe {
            libc::cfgetispeed(saved) == libc::cfgetispeed(restored)
                && libc::cfgetospeed(saved) == libc::cfgetospeed(restored)
        }
}

pub const OWNER: &str = "acme";
pub const REPO: &str = "widgets";

/// Every Factory skill, by the name a session finds it under.
pub const FACTORY_SKILLS: [&str; 13] = [
    "thirdshift-triage",
    "thirdshift-to-questionnaire",
    "thirdshift-implement",
    "thirdshift-verify-ui",
    "thirdshift-code-review",
    "thirdshift-pr",
    "thirdshift-tdd",
    "thirdshift-resolving-merge-conflicts",
    "thirdshift-improve-codebase-architecture",
    "thirdshift-to-spec",
    "thirdshift-to-tickets",
    "thirdshift-codebase-design",
    "thirdshift-security-audit",
];

/// How long a test waits for a Run to reach a point, such as starting the
/// agent or showing a prompt, before it gives the Run up as hung. A Run that
/// exits without reaching the point fails its test at once, so only a hung
/// Run waits this long: on a busy machine a Run that is getting there can
/// take many times what it takes on an idle one (#200).
pub const WAIT_BOUND: Duration = Duration::from_secs(120);

/// The file in a scenario's root a session touches once it is waiting for
/// the copy of thirdshift its Run was started from to be replaced.
const COPY_IN_USE: &str = "copy-in-use";

/// The file in a scenario's root that says the copy has been replaced.
const COPY_REPLACED: &str = "copy-replaced";
const BWRAP_WITHOUT_USER_NAMESPACES: &str =
    "#!/bin/sh\necho 'bwrap: No permissions to create new namespace' >&2\nexit 1\n";

pub mod check;
pub mod child_lifetime;

pub struct Scenario {
    /// Ends what the scenario's Runs started, before the temp root goes.
    runs: child_lifetime::OwnedRuns,
    /// Removes the root after Run cleanup, even if the harness is killed.
    root_owner: child_lifetime::ScenarioRoot,
    /// Fallback cleanup if starting the root guardian fails.
    _temp_dir: TempDir,
    /// The temp root's path with symlinks resolved, as git reports it: on
    /// macOS the temp directory is under `/var`, a symlink to `/private/var`.
    root: PathBuf,
    triage_tools: OnceLock<PathBuf>,
}

/// What typing into thirdshift on a terminal does: wait until the terminal
/// shows `prompt`, then type `line` and Enter, or with [`CTRL_C`] press
/// Ctrl-C instead.
pub type Keystrokes<'a> = (&'a str, &'a str);

/// A `line` of [`Keystrokes`] that presses Ctrl-C.
pub const CTRL_C: &str = "\x03";

pub enum TerminalWait<'a> {
    Prompt(&'a str),
    CheckReady,
}

pub enum TerminalInput<'a> {
    Line(&'a str),
    Bytes(&'a [u8]),
    Signal(libc::c_int),
    Inspect(&'a dyn Fn(u32)),
}

pub struct TerminalStep<'a> {
    wait: TerminalWait<'a>,
    input: TerminalInput<'a>,
}

impl<'a> TerminalStep<'a> {
    pub fn line(prompt: &'a str, line: &'a str) -> Self {
        Self {
            wait: TerminalWait::Prompt(prompt),
            input: TerminalInput::Line(line),
        }
    }

    pub fn bytes(prompt: &'a str, bytes: &'a [u8]) -> Self {
        Self {
            wait: TerminalWait::Prompt(prompt),
            input: TerminalInput::Bytes(bytes),
        }
    }

    pub fn signal(prompt: &'a str, signal: libc::c_int) -> Self {
        Self {
            wait: TerminalWait::Prompt(prompt),
            input: TerminalInput::Signal(signal),
        }
    }

    /// Inspect the fixture-owned child's lifetime once it reaches a prompt.
    pub fn inspect(prompt: &'a str, inspect: &'a dyn Fn(u32)) -> Self {
        Self {
            wait: TerminalWait::Prompt(prompt),
            input: TerminalInput::Inspect(inspect),
        }
    }

    pub fn interrupt_check(signal: libc::c_int) -> Self {
        Self {
            wait: TerminalWait::CheckReady,
            input: TerminalInput::Signal(signal),
        }
    }
}

impl<'a> From<Keystrokes<'a>> for TerminalStep<'a> {
    fn from((prompt, line): Keystrokes<'a>) -> Self {
        if line == CTRL_C {
            Self::bytes(prompt, line.as_bytes())
        } else {
            Self::line(prompt, line)
        }
    }
}

/// How a command run on a terminal ended.
pub struct TerminalResult {
    /// What it wrote to stdout, which is not the terminal.
    pub stdout: String,
    /// Everything the terminal showed, stderr and the echoed keystrokes,
    /// with the terminal's `\r\n` as `\n` and progress lines unstamped.
    pub stderr: String,
    /// `None` if a signal ended it.
    pub code: Option<i32>,
    /// The User config it left, if any.
    pub user_config: Option<String>,
    /// Every saved terminal attribute was restored, including echo.
    pub terminal_restored: bool,
}

/// Never leave a terminal command waiting for input after an assertion fails.
struct TerminalCommand(Child);

impl std::ops::Deref for TerminalCommand {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for TerminalCommand {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for TerminalCommand {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// An event on an issue's timeline that a Pickup run reads to tell whether
/// the issue has settled or been handed back after a Claim.
#[derive(Clone, Copy)]
pub enum TimelineEvent<'a> {
    /// This label was applied.
    Labelled(&'a str),
    /// This label was removed.
    Unlabelled(&'a str),
    SubIssueAdded,
    SubIssueRemoved,
    BlockedByAdded,
    BlockedByRemoved,
}

/// A successful session for issue #7: commit a feature and open a PR into main.
pub const AGENT_COMMITS_AND_OPENS_PR: &str = r#"
echo "feature" > feature.txt
git add feature.txt
git commit -q -m "Add feature"
gh pr create --base main --head issue-7 --title "Add feature" --body "Closes #7"
"#;

pub struct RunResult {
    pub stdout: String,
    /// stderr with the time each progress line was printed removed, so it
    /// can be matched exactly: see [`unstamped`].
    pub stderr: String,
    /// stderr as printed, times and all.
    pub stamped_stderr: String,
    pub code: Option<i32>,
}

impl From<Output> for RunResult {
    fn from(output: Output) -> Self {
        let stamped_stderr = String::from_utf8(output.stderr).unwrap();
        RunResult {
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: unstamped(&stamped_stderr),
            stamped_stderr,
            code: output.status.code(),
        }
    }
}

/// A Run started and waited on until its fake agent started, as by
/// [`Scenario::run_until`], which its fake agent's script may still be
/// holding where it is.
pub struct HeldRun {
    child: child_lifetime::OwnedRun,
    /// Whether the Run had exited by the time the agent was seen to start.
    exited: bool,
}

impl HeldRun {
    /// Send the Run `signal` (e.g. `"INT"`), unless it had already exited.
    pub fn signal(&mut self, signal: &str) {
        // A Run that has exited is past signalling, and its process id may
        // be another process's by now.
        if self.exited {
            return;
        }
        let status = Command::new("kill")
            .args([&format!("-{signal}"), &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Kill the Run, unless it had already exited, and wait until it is gone.
    /// What it started lives on until the scenario is dropped.
    pub fn kill(&mut self) {
        self.signal("KILL");
        self.child.wait();
    }

    /// Wait for the Run to exit, and for everything it started to let go of
    /// its stdout and stderr.
    pub fn finish(self) -> RunResult {
        self.child.wait_with_output().into()
    }
}

/// Whether Trial scopes can run here: systemd-run plus a reachable user
/// manager, which logged-out launchers need lingering for.
pub fn scope_available() -> bool {
    std::process::Command::new("systemd-run")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
        && std::process::Command::new("systemctl")
            .args(["--user", "show", "-p", "SystemState", "--value"])
            .output()
            .is_ok_and(|output| output.status.success())
}

/// A script in which the agent starts a background task described as
/// `description`, then ends its turn with it still running, so the task is
/// killed after the session's last `result`.
pub fn leaves_running(description: &str) -> String {
    format!(
        r#"
echo '{{"type": "system", "subtype": "task_started", "task_id": "b1", "description": "{description}"}}'
echo '{{"type": "system", "subtype": "task_updated", "task_id": "b1", "patch": {{"status": "killed"}}}}' >> "$FAKE_CLAUDE_AFTER_RESULT"
"#
    )
}

/// How thirdshift shows an RFC 3339 instant to people: this machine's date
/// and time to the minute, followed by the zone name this leaves out.
pub fn local_minute(rfc3339: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M ")
        .to_string()
}

/// `stderr` with the `HH:MM:SS ` that starts each progress line, after its
/// `thirdshift: `, removed.
pub fn unstamped(stderr: &str) -> String {
    stderr
        .split_inclusive('\n')
        .map(
            |line| match line.strip_prefix("thirdshift: ").and_then(split_stamp) {
                Some((_, message)) => format!("thirdshift: {message}"),
                None => line.to_string(),
            },
        )
        .collect()
}

/// A progress line after its `thirdshift: ` split into the `HH:MM:SS` it
/// starts with and the message after it, if it starts with one. Mirrors
/// `progress::split_stamp`, which the binary keeps to itself.
pub fn split_stamp(unprefixed: &str) -> Option<(&str, &str)> {
    let (time, message) = unprefixed.split_at_checked(8)?;
    let message = message.strip_prefix(' ')?;
    let is_stamp = time.bytes().enumerate().all(|(at, byte)| match at {
        2 | 5 => byte == b':',
        _ => byte.is_ascii_digit(),
    });
    is_stamp.then_some((time, message))
}

/// `stderr` after its first line, which must say the command is starting
/// and when, as `thirdshift: <starting>, <date> <offset>` does for a Run, a
/// Spec run, an Architect run and a Pickup run.
pub fn after_start<'a>(stderr: &'a str, starting: &str) -> &'a str {
    let (first, rest) = stderr.split_once('\n').unwrap_or((stderr, ""));
    assert!(
        first.starts_with(&format!("thirdshift: {starting}, ")),
        "not starting as {starting:?}: {stderr}"
    );
    rest
}

/// The elapsed summary appears once, directly before the final outcome.
pub fn assert_elapsed_before(stderr: &str, outcome: &str) {
    let lines: Vec<_> = stderr.lines().collect();
    let elapsed: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.contains("Took: "))
        .collect();
    assert_eq!(elapsed.len(), 1, "{stderr}");
    assert!(elapsed[0].1.starts_with("thirdshift: Took: "), "{stderr}");
    assert_eq!(lines.get(elapsed[0].0 + 1), Some(&outcome), "{stderr}");
}

/// The lines that end a Failed run's `stderr` once its cause is given, the
/// line naming its Command log left off.
pub fn before_command_log(stderr: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = stderr.lines().collect();
    let last = lines.pop().unwrap_or_default();
    assert!(
        last.starts_with("thirdshift: command log: "),
        "not ending with the Command log: {stderr}"
    );
    lines
}

impl Scenario {
    /// An origin with one commit on `main`, a launch clone of it with `main`
    /// checked out, and an open issue #7.
    pub fn new() -> Self {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path().canonicalize().unwrap();
        let runs = child_lifetime::OwnedRuns::new();
        let root_owner = runs.guard_root(&root);
        let scenario = Scenario {
            runs,
            root_owner,
            _temp_dir: temp_dir,
            root,
            triage_tools: OnceLock::new(),
        };
        for dir in ["home", "bin", "tmp", "work"] {
            fs::create_dir_all(scenario.path(dir)).unwrap();
        }
        scenario.write_gitconfig();
        fakes::install(&scenario.path("bin"));
        scenario.write_gh_state(&json!({
            "repo": format!("{OWNER}/{REPO}"),
            "issues": { "7": "OPEN" },
            "prs": [],
        }));
        scenario.agent_does("true");

        git(
            &scenario.path(""),
            &["init", "--bare", "--initial-branch=main", "origin.git"],
        );
        git(
            &scenario.origin_dir(),
            &["config", "receive.denyNonFastForwards", "true"],
        );
        let seed = scenario.path("seed");
        git(
            &scenario.path(""),
            &["clone", &scenario.github_url(), "seed"],
        );
        fs::write(seed.join("README.md"), "widgets\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "-m", "Initial commit"]);
        git(&seed, &["push", "origin", "HEAD:main"]);
        fs::remove_dir_all(&seed).unwrap();

        git(
            &scenario.path("work"),
            &["clone", &scenario.github_url(), REPO],
        );
        scenario
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    /// The directory owner, for supervisors that reap a killed fixture's
    /// exact orphaned processes.
    pub fn root_guardian_id(&self) -> u32 {
        self.root_owner.id()
    }

    pub fn launch_dir(&self) -> PathBuf {
        self.path("work").join(REPO)
    }

    pub fn origin_dir(&self) -> PathBuf {
        self.path("origin.git")
    }

    pub fn github_url(&self) -> String {
        format!("https://github.com/{OWNER}/{REPO}.git")
    }

    pub fn issue_url(&self, number: u32) -> String {
        format!("https://github.com/{OWNER}/{REPO}/issues/{number}")
    }

    /// Script the fake agent: `script` is bash, run with `-e` in the session's
    /// working directory.
    pub fn agent_does(&self, script: &str) {
        fs::write(self.path("claude-script.sh"), script).unwrap();
    }

    /// Script an agent that touches `started`, waits up to [`WAIT_BOUND`]
    /// for `release` in the scenario root, then runs `script`.
    pub fn agent_waits_for_release(&self, script: &str) {
        let looks = WAIT_BOUND.as_millis() / 50;
        self.agent_does(&format!(
            "touch '{started}'\nfor _ in $(seq {looks}); do test -f '{release}' && break; sleep 0.05; done\ntest -f '{release}'\n{script}",
            started = self.path("started").display(),
            release = self.path("release").display(),
        ));
    }

    /// Script the fake agent's `session`-th session (1-based) differently
    /// from the rest.
    pub fn agent_does_in_session(&self, session: usize, script: &str) {
        fs::write(self.path(&format!("claude-script.sh.{session}")), script).unwrap();
    }

    /// Script the fake agent's sessions for issue `issue`, the one whose
    /// Issue URL their prompt names, whatever order they come in.
    pub fn agent_does_for(&self, issue: u32, script: &str) {
        fs::write(
            self.path(&format!("claude-script.sh.issue-{issue}")),
            script,
        )
        .unwrap();
    }

    /// Script the fake agent's `session`-th session (1-based) for issue
    /// `issue` differently from its others.
    pub fn agent_does_for_in_session(&self, issue: u32, session: usize, script: &str) {
        fs::write(
            self.path(&format!("claude-script.sh.issue-{issue}.{session}")),
            script,
        )
        .unwrap();
    }

    pub fn run(&self, args: &[&str]) -> RunResult {
        self.output(self.command(args))
    }

    /// Supply a Report or other piped input, closing stdin before waiting.
    pub fn run_with_input(&self, args: &[&str], input: &str) -> RunResult {
        use std::io::Write;

        let mut child = self.runs.spawn(
            self.command(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        );
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().into()
    }

    /// Like [`Scenario::run`], launched from `dir` with the same isolated environment.
    pub fn run_from(&self, dir: &Path, args: &[&str]) -> RunResult {
        self.run_from_with_env(dir, args, &[])
    }

    /// A Run from another directory with child-only environment overrides.
    pub fn run_from_with_env(&self, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> RunResult {
        let mut command = self.command(args);
        command.current_dir(dir);
        command.envs(env.iter().copied());
        self.output(command)
    }

    /// Like [`Scenario::run`], with extra environment variables.
    pub fn run_with_env(&self, args: &[&str], env: &[(&str, &str)]) -> RunResult {
        let mut command = self.command(args);
        command.envs(env.iter().copied());
        self.output(command)
    }

    /// Run `command` to the end as [`Command::output`] does, owned by this
    /// scenario.
    fn output(&self, mut command: Command) -> RunResult {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.runs.spawn(&mut command).wait_with_output().into()
    }

    /// Run thirdshift and send it `signal` (e.g. `"INT"`) once the fake agent
    /// has touched the file `started` in the scenario root. Panics with the
    /// Run's stderr if the Run exits without the file there, or if the file
    /// isn't there within [`WAIT_BOUND`]. A Run that exits just after the
    /// file appears gets no signal.
    pub fn run_and_signal(&self, args: &[&str], started: &str, signal: &str) -> RunResult {
        self.run_and_signal_with_env(args, &[], started, signal)
    }

    /// Like [`Scenario::run_and_signal`], with extra environment variables.
    pub fn run_and_signal_with_env(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        started: &str,
        signal: &str,
    ) -> RunResult {
        let mut held = self.run_until(args, env, started);
        held.signal(signal);
        held.finish()
    }

    /// Start thirdshift and return once the fake agent has touched the file
    /// `started` in the scenario root, with the Run still going unless it
    /// exited just after. Panics with the Run's stderr if the Run exits
    /// without the file there, or if the file isn't there within
    /// [`WAIT_BOUND`].
    pub fn run_until(&self, args: &[&str], env: &[(&str, &str)], started: &str) -> HeldRun {
        self.run_from_until(&self.launch_dir(), args, env, started)
    }

    /// Start a Command whose observable wait may precede any fake session.
    pub fn start(&self, args: &[&str], env: &[(&str, &str)]) -> HeldRun {
        let mut command = self.command(args);
        command.envs(env.iter().copied());
        HeldRun {
            child: self
                .runs
                .spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped())),
            exited: false,
        }
    }

    /// Hold a Run from another clone, sharing this scenario's origin and GitHub.
    pub fn run_from_until(
        &self,
        directory: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        started: &str,
    ) -> HeldRun {
        let mut command = self.command(args);
        command.current_dir(directory);
        command.envs(env.iter().copied());
        self.spawn_until_started(command, started)
    }

    /// Start a reader with stdout in a file, so tests can observe streaming
    /// output before the Command being read ends. The caller must finish it.
    pub fn read_to_file(&self, args: &[&str], output: &Path) -> HeldRun {
        let mut command = self.command(args);
        command.stdout(fs::File::create(output).unwrap());
        command.stderr(Stdio::piped());
        HeldRun {
            child: self.runs.spawn(&mut command),
            exited: false,
        }
    }

    /// Run a copy of thirdshift, `installed/thirdshift` in the scenario root,
    /// as an installed one is run, and call `replace` with the copy's path
    /// once a session whose script has [`Scenario::waits_to_be_replaced`]
    /// reaches it. That session goes on once `replace` has returned, so
    /// whatever the Run starts after it starts with the copy replaced.
    pub fn run_copy_replaced_midway(
        &self,
        args: &[&str],
        replace: impl FnOnce(&Path),
    ) -> RunResult {
        self.run_copy_replaced_midway_with_env(args, &[], replace)
    }

    /// [`Scenario::run_copy_replaced_midway`] with child-only environment overrides.
    pub fn run_copy_replaced_midway_with_env(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        replace: impl FnOnce(&Path),
    ) -> RunResult {
        let copy = self.path("installed/thirdshift");
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        copy_executable(Path::new(env!("CARGO_BIN_EXE_thirdshift")), &copy);
        let mut command = self.command_running(&copy, args);
        command.envs(env.iter().copied());
        let held = self.spawn_until_started(command, COPY_IN_USE);
        replace(&copy);
        fs::write(self.path(COPY_REPLACED), "").unwrap();
        held.finish()
    }

    /// Bash for a session of a Run started by
    /// [`Scenario::run_copy_replaced_midway`]: it waits up to [`WAIT_BOUND`]
    /// for the copy of thirdshift to be replaced, failing if it never is.
    pub fn waits_to_be_replaced(&self) -> String {
        let looks = WAIT_BOUND.as_millis() / 50;
        format!(
            r#"
touch {root}/{COPY_IN_USE}
for _ in $(seq {looks}); do test -f {root}/{COPY_REPLACED} && break; sleep 0.05; done
test -f {root}/{COPY_REPLACED}
"#,
            root = self.root.display()
        )
    }

    /// Spawn `command`, its stdout and stderr piped, and wait until the fake
    /// agent has touched the file `started` in the scenario root, with the
    /// Run still going unless it exited just after. Panics with the Run's
    /// stderr if the Run exits without the file there, or if the file isn't
    /// there within [`WAIT_BOUND`].
    fn spawn_until_started(&self, mut command: Command, started: &str) -> HeldRun {
        let mut child = self
            .runs
            .spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()));
        let deadline = Instant::now() + WAIT_BOUND;
        // Whether the Run has exited is read before whether the agent has
        // started, so a Run that starts the agent and exits between the two
        // reads still counts as started.
        let exited = loop {
            let exited = child.try_wait().is_some();
            if self.path(started).exists() {
                break exited;
            }
            if exited {
                let result = RunResult::from(child.wait_with_output());
                panic!(
                    "the agent never started: the Run exited first; stderr:\n{}",
                    result.stderr
                );
            }
            assert!(Instant::now() < deadline, "the agent never started");
            std::thread::sleep(Duration::from_millis(20));
        };
        HeldRun { child, exited }
    }

    /// Run thirdshift with stdin and stderr on a pseudo-terminal, as from an
    /// interactive shell, typing `keystrokes` in order. stdout is a pipe, so
    /// what it prints there stays apart from the terminal. Panics with what
    /// the terminal shows if the command exits without showing a prompt, or
    /// doesn't show it within [`WAIT_BOUND`].
    pub fn run_on_terminal(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        keystrokes: &[Keystrokes],
    ) -> TerminalResult {
        self.run_terminal(
            args,
            env,
            &keystrokes
                .iter()
                .copied()
                .map(TerminalStep::from)
                .collect::<Vec<_>>(),
        )
    }

    /// Drive terminal questions or a captured check using explicit input actions.
    pub fn run_terminal(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        steps: &[TerminalStep],
    ) -> TerminalResult {
        self.run_terminal_bounded(args, env, steps, WAIT_BOUND)
    }

    /// Drive a terminal with a shorter wait bound for lifecycle regressions.
    pub fn run_terminal_bounded(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        steps: &[TerminalStep],
        wait_bound: Duration,
    ) -> TerminalResult {
        use std::io::{Read, Write};
        use std::os::fd::{FromRawFd, OwnedFd};
        use std::os::unix::process::CommandExt;
        use std::sync::{Arc, Mutex};

        let (mut master, slave) = {
            let (mut master, mut slave) = (0, 0);
            let opened = unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(opened, 0, "openpty: {}", std::io::Error::last_os_error());
            for fd in [master, slave] {
                // SAFETY: mark only the open descriptors owned by this fixture.
                assert_eq!(
                    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
                    0
                );
            }
            unsafe { (fs::File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
        };
        let saved = terminal_attributes(&master);
        let mut terminal = Some(slave.try_clone().unwrap());
        let mut terminal_restored = None;
        let mut command = self.command(args);
        command
            .envs(env.iter().copied())
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave))
            .stdout(Stdio::piped());
        child_lifetime::kill_with_parent(&mut command);
        // The terminal becomes the child's controlling terminal, so Ctrl-C
        // on it sends SIGINT, as in a shell.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = TerminalCommand(command.spawn().unwrap());
        // Dropping the command closes this process's copies of the terminal,
        // so reading it ends once the child has gone.
        drop(command);

        let shown = Arc::new(Mutex::new(Vec::new()));
        let reader = {
            let mut master = master.try_clone().unwrap();
            let shown = Arc::clone(&shown);
            std::thread::spawn(move || {
                let mut buffer = [0; 4096];
                // Linux ends a pseudo-terminal with EIO rather than EOF.
                while let Ok(read @ 1..) = master.read(&mut buffer) {
                    shown.lock().unwrap().extend_from_slice(&buffer[..read]);
                }
            })
        };
        let stdout = {
            let mut stdout = child.stdout.take().unwrap();
            std::thread::spawn(move || {
                let mut text = String::new();
                stdout.read_to_string(&mut text).unwrap();
                text
            })
        };
        let shown_text = || String::from_utf8_lossy(&shown.lock().unwrap()).replace("\r\n", "\n");
        let mut reader = Some(reader);
        let mut seen = 0;
        for step in steps {
            let pending = match step.wait {
                TerminalWait::Prompt(prompt) => format!("the terminal never showed {prompt:?}"),
                TerminalWait::CheckReady => "the check never started".to_string(),
            };
            let deadline = Instant::now() + wait_bound;
            loop {
                // Once the Run has exited, the terminal is read to its end
                // before it is searched, so nothing the Run showed is missed.
                let exited = child.try_wait().unwrap().is_some();
                if exited && let Some(terminal) = terminal.take() {
                    // macOS revokes the slave when its session leader exits;
                    // the master still exposes the terminal's saved settings.
                    terminal_restored = Some(same_terminal_attributes(
                        &saved,
                        &terminal_attributes(&master),
                    ));
                    drop(terminal);
                }
                if exited && let Some(reader) = reader.take() {
                    reader.join().unwrap();
                }
                let text = shown_text();
                match step.wait {
                    TerminalWait::CheckReady if !exited && self.path("check-started").exists() => {
                        break;
                    }
                    TerminalWait::Prompt(prompt) => {
                        if let Some(at) = text[seen..].find(prompt) {
                            seen += at + prompt.len();
                            break;
                        }
                    }
                    _ => {}
                }
                assert!(
                    !exited,
                    "{pending}: the Run exited first; it shows:\n{text}"
                );
                assert!(Instant::now() < deadline, "{pending}; it shows:\n{text}");
                std::thread::sleep(Duration::from_millis(10));
            }
            match step.input {
                TerminalInput::Inspect(inspect) => inspect(child.id()),
                TerminalInput::Signal(signal) => {
                    // SAFETY: signal only this test's exact running child.
                    assert_eq!(unsafe { libc::kill(child.id() as _, signal) }, 0);
                }
                TerminalInput::Bytes(bytes) => master.write_all(bytes).unwrap(),
                TerminalInput::Line(line) => {
                    master.write_all(format!("{line}\n").as_bytes()).unwrap()
                }
            }
        }
        let deadline = Instant::now() + wait_bound;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                drop(terminal);
                stdout.join().unwrap();
                if let Some(reader) = reader {
                    reader.join().unwrap();
                }
                panic!(
                    "the terminal command did not exit; it shows:\n{}",
                    shown_text()
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let terminal_restored = terminal_restored
            .unwrap_or_else(|| same_terminal_attributes(&saved, &terminal_attributes(&master)));
        drop(terminal);
        let stdout = stdout.join().unwrap();
        if let Some(reader) = reader {
            reader.join().unwrap();
        }
        TerminalResult {
            stdout,
            stderr: unstamped(&shown_text()),
            code: status.code(),
            user_config: fs::read_to_string(self.path("home/.thirdshift/config.toml")).ok(),
            terminal_restored,
        }
    }

    pub(crate) fn command(&self, args: &[&str]) -> Command {
        self.command_running(Path::new(env!("CARGO_BIN_EXE_thirdshift")), args)
    }

    /// Confinement tests opt in to the real host binary. Ordinary Triage
    /// scenarios use shell fakes that write their observations outside the worktree.
    pub fn use_real_triage_sandbox(&self) {
        let bwrap = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join("bwrap"))
            .find(|path| {
                path.is_file() && path.metadata().unwrap().permissions().mode() & 0o111 != 0
            })
            .expect("bwrap must be installed");
        symlink(bwrap.canonicalize().unwrap(), self.path("bin/bwrap")).unwrap();
    }

    /// A launcher that runs Triage as a child needs the same fallback as a
    /// direct Triage Scenario when its fake Harness records outside the worktree.
    pub fn use_triage_sandbox_fallback(&self) {
        write_executable(&self.path("bin/bwrap"), BWRAP_WITHOUT_USER_NAMESPACES);
    }

    /// Exercises the launch protocol without using real namespaces.
    pub fn use_forwarding_triage_sandbox(&self) {
        // The sandbox resolves symlinks before launching. The fake dispatches
        // by executable name, so leave a real file named claude for it.
        let claude = self.path("bin/claude");
        let fake = claude.canonicalize().unwrap();
        fs::remove_file(&claude).unwrap();
        fs::copy(fake, claude).unwrap();
        write_executable(
            &self.path("bin/bwrap"),
            r#"#!/bin/bash
set -eu
while [ "$1" != -- ]; do
    case "$1" in
        --setenv) export "$2=$3"; shift 3 ;;
        *) shift ;;
    esac
done
shift
exec "$@"
"#,
        );
    }

    /// Like [`Scenario::command`], running the thirdshift at `executable`.
    fn command_running(&self, executable: &Path, args: &[&str]) -> Command {
        let host_path = std::env::var_os("PATH").unwrap();
        let mut paths = vec![self.path("bin")];
        if args.first() == Some(&"triage") && !self.path("bin/bwrap").exists() {
            let tools = self.triage_tools.get_or_init(|| {
                let tools = self.path("triage-tools");
                fs::create_dir(&tools).unwrap();
                write_executable(&tools.join("bwrap"), BWRAP_WITHOUT_USER_NAMESPACES);
                tools
            });
            paths.push(tools.clone());
        }
        paths.extend(std::env::split_paths(&host_path));
        let path = std::env::join_paths(paths).unwrap();
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(self.launch_dir())
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("home/.config"))
            .env("TMPDIR", self.path("tmp"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("FAKE_GH_STATE", self.path("gh-state.json"))
            .env("FAKE_CLAUDE_SCRIPT", self.path("claude-script.sh"))
            .env("FAKE_CLAUDE_RECORD", self.path("claude-calls.json"))
            .env("FAKE_CODEX_RECORD", self.path("codex-calls.json"))
            .env("FAKE_AGY_RECORD", self.path("agy-calls.json"))
            .env("FAKE_AGY_CHECK_RECORD", self.path("agy-checks.json"))
            .env("FAKE_GROK_RECORD", self.path("grok-calls.json"))
            .env("FAKE_MUSE_RECORD", self.path("muse-calls.json"))
            .env("FAKE_OPENCODE_RECORD", self.path("opencode-calls.json"))
            .env("FAKE_KIMI_RECORD", self.path("kimi-calls.json"))
            .env("FAKE_GH_RECORD", self.path("gh-calls.json"))
            // Seconds of waiting for CI become milliseconds. Each poll starts
            // the fake gh; at 100ms the grace period holds about three reads,
            // enough for the absent state.
            .env("THIRDSHIFT_CI_GRACE_MS", "300")
            .env("THIRDSHIFT_POLL_MS", "100");
        if args.first() == Some(&"score") {
            command.env("THIRDSHIFT_TRIAL_NO_SANDBOX", "1");
        }
        command
    }

    /// Write `toml` as the User config, `~/.thirdshift/config.toml` under the
    /// scenario's `$HOME`, and return its path.
    /// Save `harnesses` as this machine's Plan usage snapshot,
    /// `~/.thirdshift/plan-usage.json`, each Harness's state by name.
    pub fn plan_usage_is(&self, harnesses: Value) {
        let path = self.path("home/.thirdshift/plan-usage.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, json!({ "harnesses": harnesses }).to_string()).unwrap();
    }

    /// This machine's saved Plan usage snapshot, as written.
    pub fn saved_plan_usage(&self) -> Value {
        serde_json::from_slice(&fs::read(self.path("home/.thirdshift/plan-usage.json")).unwrap())
            .unwrap()
    }

    pub fn user_config_is(&self, toml: &str) -> PathBuf {
        let dir = self.path("home/.thirdshift");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, toml).unwrap();
        path
    }

    /// Write `toml` as the Credentials, `~/.thirdshift/credentials.toml`,
    /// readable only by the user, and return its path.
    pub fn credentials_are(&self, toml: &str) -> PathBuf {
        let dir = self.path("home/.thirdshift");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("credentials.toml");
        fs::write(&path, toml).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    /// The Credentials, `~/.thirdshift/credentials.toml`, if there are any.
    pub fn credentials(&self) -> Option<String> {
        fs::read_to_string(self.path("home/.thirdshift/credentials.toml")).ok()
    }

    /// Set issue `number`'s state on the fake GitHub: `"OPEN"` or `"CLOSED"`.
    pub fn issue_is(&self, number: u32, state: &str) {
        let mut gh = self.gh_state();
        gh["issues"][number.to_string()] = json!(state);
        self.write_gh_state(&gh);
    }

    /// Make issue `spec` a Spec on the fake GitHub: `tickets` are its
    /// sub-issues, in order, each with the issues it is blocked by. Every
    /// issue named that the fake GitHub doesn't know yet is open.
    pub fn spec_has_tickets(&self, spec: u32, tickets: &[(u32, &[u32])]) {
        let mut gh = self.gh_state();
        let named = std::iter::once(spec).chain(tickets.iter().flat_map(|(ticket, blockers)| {
            std::iter::once(*ticket).chain(blockers.iter().copied())
        }));
        for number in named {
            let issue = &mut gh["issues"][number.to_string()];
            if issue.is_null() {
                *issue = json!("OPEN");
            }
        }
        gh["sub_issues"][spec.to_string()] =
            json!(tickets.iter().map(|(ticket, _)| ticket).collect::<Vec<_>>());
        for (ticket, blockers) in tickets {
            gh["blocked_by"][ticket.to_string()] = json!(blockers);
        }
        self.write_gh_state(&gh);
    }

    /// Make issue `number` blocked by `blockers` on the fake GitHub, by its
    /// "blocked by" links. A blocker the fake GitHub doesn't know yet is
    /// open.
    pub fn issue_blocked_by(&self, number: u32, blockers: &[u32]) {
        let mut gh = self.gh_state();
        gh["blocked_by"][number.to_string()] = json!(blockers);
        self.write_gh_state(&gh);
    }

    /// Set issue `number`'s timeline on the fake GitHub to `events`, oldest
    /// first, each with how many minutes ago it happened.
    pub fn issue_timeline(&self, number: u32, events: &[(TimelineEvent, i64)]) {
        let events: Vec<Value> = events
            .iter()
            .map(|(event, minutes_ago)| {
                let at = chrono::Utc::now() - chrono::TimeDelta::minutes(*minutes_ago);
                let at = at.format("%Y-%m-%dT%H:%M:%SZ").to_string();
                let event = match event {
                    TimelineEvent::Labelled(label) => {
                        return json!({"event": "labeled", "label": label, "at": at});
                    }
                    TimelineEvent::Unlabelled(label) => {
                        return json!({"event": "unlabeled", "label": label, "at": at});
                    }
                    TimelineEvent::SubIssueAdded => "sub_issue_added",
                    TimelineEvent::SubIssueRemoved => "sub_issue_removed",
                    TimelineEvent::BlockedByAdded => "blocked_by_added",
                    TimelineEvent::BlockedByRemoved => "blocked_by_removed",
                };
                json!({"event": event, "at": at})
            })
            .collect();
        let mut gh = self.gh_state();
        gh["timeline"][number.to_string()] = json!(events);
        self.write_gh_state(&gh);
    }

    /// Give issue `number` the labels `labels` on the fake GitHub.
    pub fn issue_labelled(&self, number: u32, labels: &[&str]) {
        let mut gh = self.gh_state();
        gh["labels"][number.to_string()] = json!(labels);
        self.write_gh_state(&gh);
    }

    /// Record the actors who applied the current labels to an issue.
    pub fn issue_labellings(&self, number: u32, labels: &[(&str, &str)]) {
        let mut state = self.gh_state();
        if state["trust_events"].is_null() {
            state["trust_events"] = json!({});
        }
        let events: Vec<_> = labels
            .iter()
            .map(|(label, actor)| {
                json!({
                    "created_at": "2020-01-01T00:00:00Z",
                    "event": "labeled",
                    "label": {"name": label},
                    "actor": {"login": actor}
                })
            })
            .collect();
        state["trust_events"][number.to_string()] = json!(events);
        self.write_gh_state(&state);
    }

    /// Set when issue `number` was created on the fake GitHub, as GitHub
    /// writes a time: `2026-10-01T12:00:00Z`.
    pub fn issue_created(&self, number: u32, time: &str) {
        let mut gh = self.gh_state();
        gh["created"][number.to_string()] = json!(time);
        self.write_gh_state(&gh);
    }

    /// The labels of issue `number` on the fake GitHub.
    pub fn issue_labels(&self, number: u32) -> Vec<String> {
        let labels = &self.gh_state()["labels"][number.to_string()];
        let labels = labels.as_array().into_iter().flatten();
        labels
            .map(|label| label.as_str().unwrap().to_string())
            .collect()
    }

    /// The comments posted on issue `number` on the fake GitHub, oldest
    /// first, as their bodies.
    pub fn issue_comments(&self, number: u32) -> Vec<String> {
        let comments = &self.gh_state()["comments"][number.to_string()];
        let comments = comments.as_array().into_iter().flatten();
        comments
            .map(|comment| comment.as_str().unwrap().to_string())
            .collect()
    }

    /// Give the repository the labels `labels` on the fake GitHub.
    pub fn repo_has_labels(&self, labels: &[&str]) {
        let mut gh = self.gh_state();
        gh["repo_labels"] = json!(labels);
        self.write_gh_state(&gh);
    }

    /// The repository's labels on the fake GitHub.
    pub fn repo_labels(&self) -> Vec<String> {
        let labels = &self.gh_state()["repo_labels"];
        let labels = labels.as_array().into_iter().flatten();
        labels
            .map(|label| label.as_str().unwrap().to_string())
            .collect()
    }

    /// Give issue `number` the title `title` on the fake GitHub.
    pub fn issue_titled(&self, number: u32, title: &str) {
        let mut gh = self.gh_state();
        gh["titles"][number.to_string()] = json!(title);
        self.write_gh_state(&gh);
    }

    /// Set the public email of the profile `gh api user` answers with: an
    /// address, or `None` for a private one.
    pub fn github_email_is(&self, email: Option<&str>) {
        let mut gh = self.gh_state();
        gh["user_email"] = json!(email);
        self.write_gh_state(&gh);
    }

    /// Make every `gh api user` call fail.
    pub fn github_profile_fails(&self) {
        self.gh_fails("api user");
    }

    /// Make every `gh <call>` fail, `call` being the command's first two
    /// arguments, e.g. `label list`, or more of them, e.g. `api --method
    /// DELETE`.
    pub fn gh_fails(&self, call: &str) {
        let mut gh = self.gh_state();
        let failing = gh.as_object_mut().unwrap().entry("failing");
        failing
            .or_insert(json!([]))
            .as_array_mut()
            .unwrap()
            .push(json!(call));
        self.write_gh_state(&gh);
    }

    /// Set the global git `user.email`, or with `None` unset it.
    pub fn git_email_is(&self, email: Option<&str>) {
        let change = match email {
            Some(email) => ["user.email", email],
            None => ["--unset", "user.email"],
        };
        git(
            &self.path("home"),
            &[&["config", "--global"][..], &change].concat(),
        );
    }

    pub fn gh_state(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.path("gh-state.json")).unwrap()).unwrap()
    }

    pub fn waiting_security_finding(&self) {
        let mut gh = self.gh_state();
        gh["advisories"] = json!([{
            "html_url":"https://github.com/acme/widgets/security/advisories/GHSA-waiting",
            "state":"draft", "severity":null
        }]);
        self.write_gh_state(&gh);
    }

    pub fn write_gh_state(&self, state: &Value) {
        fs::write(
            self.path("gh-state.json"),
            serde_json::to_string_pretty(state).unwrap(),
        )
        .unwrap();
    }

    /// Every call the fake agent received, in order.
    pub fn claude_calls(&self) -> Vec<Value> {
        match fs::read_to_string(self.path("claude-calls.json")) {
            Ok(text) => serde_json::from_str(&text).unwrap(),
            Err(_) => Vec::new(),
        }
    }

    /// Every call the fake agent received on Codex, in order.
    pub fn codex_calls(&self) -> Vec<Value> {
        match fs::read_to_string(self.path("codex-calls.json")) {
            Ok(text) => serde_json::from_str(&text).unwrap(),
            Err(_) => Vec::new(),
        }
    }

    /// Every call the fake Muse received.
    pub fn muse_calls(&self) -> Vec<Value> {
        fs::read_to_string(self.path("muse-calls.json"))
            .map(|text| serde_json::from_str(&text).unwrap())
            .unwrap_or_default()
    }

    pub fn agy_calls(&self) -> Vec<Value> {
        self.agy_records("agy-calls.json")
    }

    pub fn agy_checks(&self) -> Vec<Value> {
        self.agy_records("agy-checks.json")
    }

    fn agy_records(&self, file: &str) -> Vec<Value> {
        fs::read_to_string(self.path(file))
            .ok()
            .map(|text| serde_json::from_str(&text).unwrap())
            .unwrap_or_default()
    }

    /// Every call the fake received on Grok, including its catalog check.
    pub fn grok_calls(&self) -> Vec<Value> {
        match fs::read_to_string(self.path("grok-calls.json")) {
            Ok(text) => serde_json::from_str(&text).unwrap(),
            Err(_) => Vec::new(),
        }
    }

    pub fn assert_every_grok_session_found_the_factory_skills(&self) {
        assert_found_the_factory_skills(
            self.grok_calls()
                .into_iter()
                .filter(|call| call["prompt"].is_string())
                .collect(),
        );
    }

    pub fn assert_every_muse_session_found_the_factory_skills(&self) {
        assert_found_the_factory_skills(self.muse_calls());
    }

    /// Assert every `claude` call found every Factory skill, by its
    /// `thirdshift-<skill>` name, in its worktree's `.claude/skills/`.
    pub fn assert_every_session_found_the_factory_skills(&self) {
        assert_found_the_factory_skills(self.claude_calls());
    }

    /// Assert every `codex` call found every Factory skill, by its
    /// `thirdshift-<skill>` name, in its worktree's `.agents/skills/`.
    pub fn assert_every_codex_session_found_the_factory_skills(&self) {
        assert_found_the_factory_skills(self.codex_calls());
    }

    /// The prompt of the first `claude` call.
    pub fn first_prompt(&self) -> String {
        self.claude_calls()[0]["prompt"]
            .as_str()
            .expect("claude got no prompt")
            .to_string()
    }

    /// The first review prompt, with its per-session directory normalized.
    pub fn first_prompt_with_report_placeholder(&self) -> String {
        let prompt = self.first_prompt();
        let directory = prompt
            .split("to `")
            .nth(1)
            .unwrap()
            .split("/standards.md`")
            .next()
            .unwrap();
        assert!(Path::new(directory).starts_with(self.path("work")));
        prompt.replace(directory, "<review reports directory>")
    }

    /// The argv of every `gh` call, in order.
    pub fn gh_calls(&self) -> Vec<Vec<String>> {
        // The fake records calls while holding its state lock. Background
        // Console reads can otherwise expose the truncate/write interval.
        let lock = fs::File::create(self.path("gh-state.json.lock")).unwrap();
        lock.lock().unwrap();
        match fs::read_to_string(self.path("gh-calls.json")) {
            Ok(text) => serde_json::from_str(&text).unwrap(),
            Err(_) => Vec::new(),
        }
    }

    /// Every `gh <command> <subcommand>` call made, e.g. `gh pr merge`.
    pub fn gh_calls_of(&self, command: &str, subcommand: &str) -> Vec<Vec<String>> {
        self.gh_calls()
            .into_iter()
            .filter(|call| call.starts_with(&[command.to_string(), subcommand.to_string()]))
            .collect()
    }

    /// Push `branch` to origin: `from` plus one commit per subject in
    /// `commits`, oldest first.
    pub fn origin_has_branch(&self, branch: &str, from: &str, commits: &[&str]) {
        self.push_from_seed(branch, |seed| {
            git(
                seed,
                &["checkout", "-q", "-b", branch, &format!("origin/{from}")],
            );
            for (i, subject) in commits.iter().enumerate() {
                fs::write(seed.join(format!("{branch}-{i}.txt")), subject).unwrap();
                git(seed, &["add", "."]);
                git(seed, &["commit", "-q", "-m", subject]);
            }
        });
    }

    /// Push one commit to `branch` on origin that writes `contents` to
    /// `file`, as another machine might while the Launch directory isn't
    /// looking.
    pub fn origin_has_commit(&self, branch: &str, file: &str, contents: &str, subject: &str) {
        self.push_from_seed(branch, |seed| {
            git(seed, &["checkout", "-q", branch]);
            let path = seed.join(file);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, contents).unwrap();
            git(seed, &["add", file]);
            git(seed, &["commit", "-q", "-m", subject]);
        });
    }

    /// Commit `branch` so `.thirdshift-review-input.md` is a symlink to `target`.
    pub fn commit_review_input_symlink(&self, branch: &str, target: &Path) {
        self.push_from_seed(branch, |seed| {
            git(seed, &["checkout", "-q", branch]);
            symlink(target, seed.join(".thirdshift-review-input.md")).unwrap();
            git(seed, &["add", ".thirdshift-review-input.md"]);
            git(
                seed,
                &[
                    "commit",
                    "-q",
                    "-m",
                    "Point the review input at another file",
                ],
            );
        });
    }

    /// Clone origin into a scratch `seed`, let `commit` make commits on
    /// `branch` there, push `branch` and delete the clone.
    fn push_from_seed(&self, branch: &str, commit: impl FnOnce(&Path)) {
        let seed = self.path("seed");
        git(&self.path(""), &["clone", "-q", &self.github_url(), "seed"]);
        commit(&seed);
        git(&seed, &["push", "-q", "origin", branch]);
        fs::remove_dir_all(&seed).unwrap();
    }

    /// Report green CI when this branch is checked after bringing in Base.
    pub fn checks_pass_after_merging_base(&self, branches: &[&str], base: &str) {
        let merges = branches
            .iter()
            .map(|branch| {
                format!(r#""Merge remote-tracking branch 'origin/{base}' into {branch}""#)
            })
            .collect::<Vec<_>>()
            .join("|");
        let mut state = self.gh_state();
        state["on_ci_read"] = json!({
            "times": 20,
            "seen": [],
            "script": format!(
                r#"
case "$(git show -s --format=%s "$FAKE_CI_SHA")" in
  {merges})
    gh fake checks "$FAKE_CI_SHA" '[{{"name":"test","conclusion":"success"}}]'
    ;;
esac
"#
            ),
        });
        self.write_gh_state(&state);
    }

    /// Add a PR from `head` into `base` in `state` (`OPEN`, `CLOSED` or
    /// `MERGED`) to the fake GitHub and return its URL.
    pub fn github_has_pr(&self, head: &str, base: &str, state: &str) -> String {
        let mut gh = self.gh_state();
        let prs = gh["prs"].as_array_mut().unwrap();
        let number = prs.len() + 1;
        let url = format!("https://github.com/{OWNER}/{REPO}/pull/{number}");
        prs.push(json!({
            "number": number,
            "url": url,
            "head": head,
            "base": base,
            "state": state,
            "isDraft": false,
            "title": format!("Work on {head}"),
            "body": "",
        }));
        self.write_gh_state(&gh);
        url
    }

    /// Commit subjects on `branch` in the origin repo, newest first, or `None`
    /// if the branch doesn't exist there.
    pub fn origin_log(&self, branch: &str) -> Option<Vec<String>> {
        try_git(
            &self.origin_dir(),
            &["log", "--format=%s", &format!("refs/heads/{branch}")],
        )
        .map(|log| log.lines().map(String::from).collect())
    }

    /// The contents of `file` on `branch` in the origin repo, or `None` if
    /// either doesn't exist there.
    pub fn origin_file(&self, branch: &str, file: &str) -> Option<String> {
        try_git(
            &self.origin_dir(),
            &["show", &format!("refs/heads/{branch}:{file}")],
        )
    }

    /// Fetch origin in the launch clone and check out `branch` there.
    pub fn launch_checks_out(&self, branch: &str) {
        self.launch_git(&["fetch", "-q", "origin"]);
        self.launch_git(&["checkout", "-q", branch]);
    }

    /// Output of a git command in the origin repo, panicking on failure.
    pub fn origin_git(&self, args: &[&str]) -> String {
        git(&self.origin_dir(), args)
    }

    /// Assert the Run left no worktree, local `branch` or temp directory.
    pub fn assert_cleaned_up(&self, branch: &str) {
        assert_eq!(self.entries("work"), vec![REPO]);
        assert_eq!(
            self.launch_git(&["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
        assert_eq!(self.launch_git(&["branch", "--list", branch]), "");
        assert_eq!(self.entries("tmp"), Vec::<String>::new());
    }

    /// Install `script` as the `name` hook (e.g. `"pre-push"`) of the git
    /// repository at `repo`, such as the launch clone or `origin.git`.
    pub fn repo_has_hook(&self, repo: &Path, name: &str, script: &str) {
        let hooks = if repo.join(".git").is_dir() {
            repo.join(".git/hooks")
        } else {
            repo.join("hooks")
        };
        fs::create_dir_all(&hooks).unwrap();
        let hook = hooks.join(name);
        write_executable(&hook, script);
    }

    /// Record updates sent to origin's CI-red reservation, including its release.
    pub fn record_ci_reservation_updates(&self) -> PathBuf {
        let log = "ci-reservation-updates";
        self.repo_has_hook(
            &self.origin_dir(),
            "pre-receive",
            &format!(
                r#"#!/bin/sh
while read old new ref; do
    if [ "$ref" = refs/heads/thirdshift/pickup/ci-red ]; then
        printf '%s %s\n' "$old" "$new" >> ../{log}
    fi
done
"#,
            ),
        );
        self.path(log)
    }

    /// Give the launch clone a `pre-push` hook that says "hook says no" and
    /// rejects every push, as a target repo's local hook might.
    pub fn launch_has_rejecting_pre_push_hook(&self) {
        self.repo_has_hook(
            &self.launch_dir(),
            "pre-push",
            "#!/bin/sh\necho \"hook says no\"\nexit 1\n",
        );
    }

    /// Output of a git command in the launch clone.
    pub fn launch_git(&self, args: &[&str]) -> String {
        git(&self.launch_dir(), args)
    }

    /// Commit `file` with `contents` on the launch clone's current branch,
    /// without pushing it.
    pub fn commit_locally(&self, file: &str, contents: &str, message: &str) {
        fs::write(self.launch_dir().join(file), contents).unwrap();
        self.launch_git(&["add", file]);
        self.launch_git(&["commit", "-q", "-m", message]);
    }

    /// Assert that a Run was rejected with `message` before it created
    /// anything: no worktree, no temp directory, no agent session.
    pub fn assert_rejected_before_any_work(&self, result: &RunResult, message: &str) {
        assert_ne!(result.code, Some(0), "stderr: {}", result.stderr);
        assert!(
            result.stderr.contains(message),
            "expected {message:?} in stderr: {}",
            result.stderr
        );
        assert_eq!(result.stdout, "");
        assert_eq!(self.entries("work"), vec![REPO]);
        assert_eq!(
            self.launch_git(&["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
        assert_eq!(self.entries("tmp"), Vec::<String>::new());
        assert!(self.claude_calls().is_empty(), "claude was invoked");
    }

    /// Names of the files and directories directly inside `relative`.
    pub fn entries(&self, relative: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.path(relative))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Log file names in a command folder, excluding other log formats and reports.
    pub fn log_files(&self, relative: &str, extension: &str) -> Vec<String> {
        self.entries(relative)
            .into_iter()
            .filter(|name| {
                if extension == "jsonl" {
                    return name.ends_with(".logs.jsonl");
                }
                Path::new(name)
                    .extension()
                    .is_some_and(|ext| ext == extension)
            })
            .collect()
    }

    /// The single retained Command record in a command folder.
    pub fn command_record(&self, folder: &str) -> Value {
        let records: Vec<_> = self
            .entries(folder)
            .into_iter()
            .filter(|name| name.ends_with(".command.json"))
            .collect();
        assert_eq!(records.len(), 1, "{records:?}");
        serde_json::from_slice(&fs::read(self.path(folder).join(&records[0])).unwrap()).unwrap()
    }

    /// Point the launch clone's origin at `url`, another spelling of the
    /// GitHub URL, which git also redirects to the bare repo.
    pub fn set_origin_url(&self, url: &str) {
        let rule = format!("url.{}.insteadOf", self.origin_dir().display());
        self.launch_git(&["config", "--global", "--add", &rule, url]);
        self.launch_git(&["config", "remote.origin.url", url]);
    }

    /// Write the gitconfig every git command in the scenario reads: the
    /// identity, the default branch, the insteadOf rule, and auto maintenance
    /// off. From 2.47 git detaches auto maintenance into the background after
    /// a commit or a push, where it can still be writing into `.git/objects`
    /// once the command has returned: a script that then clones the origin
    /// again can find an object gone mid-copy, and one that deletes its
    /// temporary clone with `rm -rf` can fail with `Directory not empty`
    /// (#263). `gc.auto` says the same to a git too old to know
    /// `maintenance.auto`.
    fn write_gitconfig(&self) {
        let config = format!(
            "[user]\n\tname = Test Runner\n\temail = runner@example.com\n\
             [init]\n\tdefaultBranch = main\n\
             [maintenance]\n\tauto = false\n\
             [gc]\n\tauto = 0\n\
             [url \"{origin}\"]\n\tinsteadOf = {github}\n",
            origin = self.origin_dir().display(),
            github = self.github_url(),
        );
        fs::write(self.path("home/.gitconfig"), config).unwrap();
    }
}

/// Run git in `dir` with the scenario's config and return stdout, panicking on
/// failure. `dir` must be inside a scenario root.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = git_output(dir, args);
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// Like `git`, but `None` if git fails.
fn try_git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = git_output(dir, args);
    if !output.status.success() {
        eprintln!("git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        return None;
    }
    Some(String::from_utf8(output.stdout).unwrap())
}

fn git_output(dir: &Path, args: &[&str]) -> Output {
    let home = dir
        .ancestors()
        .find(|ancestor| ancestor.join("home/.gitconfig").exists())
        .expect("git() called outside a scenario")
        .join("home");
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap()
}

/// Assert each of `calls` found every Factory skill, by its
/// `thirdshift-<skill>` name, in its worktree's project skills.
fn assert_found_the_factory_skills(calls: Vec<Value>) {
    assert!(!calls.is_empty(), "no session ran");
    for call in calls {
        for skill in FACTORY_SKILLS {
            let skill_md = call["skill_files"][format!("{skill}/SKILL.md")].as_str();
            assert!(
                skill_md.is_some_and(|text| text.contains(&format!("name: {skill}\n"))),
                "the session in {} with the prompt {} found no {skill}",
                call["cwd"],
                call["prompt"]
            );
        }
    }
}
