//! Own a Command CLI child and all its I/O until completion or whole-tree cleanup.

use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use crate::interrupt;

mod cpu;
mod pipe;
pub(crate) mod session;
mod tree;
mod working_line;
pub(crate) use tree::{is_alive, kill_owned_group, signal, stop};
pub(crate) use working_line::{Silenced, WorkingLogs};

#[cfg(test)]
mod faults;
#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

/// The first executable file on PATH; callers decide whether to canonicalize
/// it and how a missing program affects their command.
pub(crate) fn find_executable(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|path| is_executable(path))
}

pub(crate) fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// Ordinary work stops for a recorded interrupt; completion work finishes
/// independently without clearing the Command's recorded request.
#[derive(Clone, Copy)]
pub(crate) enum Interruption {
    Ordinary,
    Completion,
}

impl Interruption {
    fn requested(self) -> bool {
        matches!(self, Self::Ordinary) && interrupt::requested()
    }

    pub(crate) fn check(self) -> Result<()> {
        if self.requested() {
            bail!("interrupted");
        }
        Ok(())
    }

    /// Wait `delay` before a retry. Ordinary waiting stops with
    /// `interrupted` as soon as the Command is interrupted; completion
    /// waiting goes on through it.
    pub(crate) fn pause(self, delay: Duration) -> Result<()> {
        match self {
            Self::Ordinary => crate::poll::sleep(delay),
            Self::Completion => {
                std::thread::sleep(delay);
                Ok(())
            }
        }
    }
}

/// Caller-supplied diagnostics and interruption behavior for one execution.
/// This immutable value owns no child or worker and grants no other execution
/// permission to ignore the Command's recorded interruption.
#[derive(Clone, Copy)]
pub(crate) struct Control<'a> {
    pub name: &'a str,
    pub interruption: Interruption,
    pub stop: &'a dyn Fn(&mut Child),
}

/// Configuration and execution borrow the same invocation, preserving its
/// optional memory observer through Harness and Session recording adapters.
pub(crate) trait Invocation {
    fn command(&mut self) -> &mut Command;
    fn parts(&mut self) -> (&mut Command, Option<&crate::scope::Scope>);
}

impl Invocation for Command {
    fn command(&mut self) -> &mut Command {
        self
    }

    fn parts(&mut self) -> (&mut Command, Option<&crate::scope::Scope>) {
        (self, None)
    }
}

/// Capture both output pipes without interpreting the child's exit status.
pub(crate) fn output(
    command: &mut dyn Invocation,
    input: Option<&[u8]>,
    control: Control<'_>,
) -> Result<Output> {
    captured(command, input, control, None, &|| Ok(()))
}

/// A Trial deadline includes pipe draining and uses the same whole-tree cleanup.
pub(crate) fn output_until(
    command: &mut dyn Invocation,
    input: Option<&[u8]>,
    control: Control<'_>,
    deadline: Instant,
    check: &dyn Fn() -> Result<()>,
) -> Result<Output> {
    captured(command, input, control, Some(deadline), check)
}

#[derive(Clone, Copy)]
pub(crate) enum Stdout {
    Capture,
    Discard,
}

#[derive(Debug)]
pub(crate) struct OneShot {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
}

/// Run a command with null stdin and stderr and optional raw stdout. The
/// deadline covers exit and stdout EOF. Failure hard-stops the owned work.
pub(crate) fn one_shot(
    command: &mut Command,
    name: &str,
    stdout: Stdout,
    deadline: Instant,
) -> Result<OneShot> {
    let output = one_shot_with(command, name, stdout, deadline, |pipe| read(pipe))?;
    Ok(OneShot {
        status: output.status,
        stdout: output.stdout.unwrap_or_default(),
    })
}

/// Consume a command's stdout as it arrives, so the reader can keep useful
/// output even when execution is stopped before stdout reaches EOF.
pub(crate) fn one_shot_reading(
    command: &mut Command,
    name: &str,
    deadline: Instant,
    consume: impl FnOnce(&mut dyn Read) -> io::Result<()> + Send + 'static,
) -> Result<ExitStatus> {
    Ok(one_shot_with(command, name, Stdout::Capture, deadline, consume)?.status)
}

fn one_shot_with<T: Send + 'static>(
    command: &mut Command,
    name: &str,
    stdout: Stdout,
    deadline: Instant,
    consume: impl FnOnce(&mut dyn Read) -> io::Result<T> + Send + 'static,
) -> Result<ExecutionOutput<T>> {
    let limit = pipe::Limit::new(deadline);
    let reader_limit = limit.clone();
    let cli = name.to_owned();
    let (execution, _) = execute(
        command,
        None,
        Operation::Bounded {
            name,
            mode: BoundedMode::OneShot(stdout),
            limit: &limit,
        },
        &|| Ok(()),
        move |pipe| {
            pipe::Cancellable::new(pipe, reader_limit)
                .and_then(|mut stdout| consume(&mut stdout))
                .with_context(|| format!("could not read {cli}'s stdout"))
        },
    );
    execution
}

/// Send input and keep stdin open until the stdout consumer returns or the
/// deadline or interruption stops the exchange. The consumer returns any
/// replies it collected, including at a deadline. A cancelled read reports
/// an I/O error, so the consumer can distinguish it from actual EOF.
/// The consumer must return on EOF or a read error and avoid blocking
/// independently of the supplied reader, because cleanup joins its worker.
/// Interruption discards replies. Cleanup stops owned work, reaps the
/// launcher and joins both I/O workers before returning.
/// An expired deadline can leave no consumer result if the reader never ran.
pub(crate) fn exchange<T: Send + 'static>(
    command: &mut Command,
    name: &str,
    input: &[u8],
    deadline: Instant,
    consume: impl FnOnce(&mut dyn Read) -> T + Send + 'static,
) -> Result<Option<T>> {
    let limit = pipe::Limit::new(deadline);
    let reader_limit = limit.clone();
    let (completed, recovered) = mpsc::sync_channel(1);
    let (execution, _) = execute(
        command,
        Some(input),
        Operation::Bounded {
            name,
            mode: BoundedMode::Exchange,
            limit: &limit,
        },
        &|| Ok(()),
        move |pipe| {
            let mut stdout = pipe::Cancellable::new(pipe, reader_limit)?;
            let _ = completed.send(consume(&mut stdout));
            Ok(())
        },
    );
    match execution {
        Err(error) if !error.is::<TimedOut>() => Err(error),
        Ok(_) | Err(_) => Ok(recovered.try_recv().ok()),
    }
}

#[derive(Debug)]
pub(crate) struct TimedOut;

impl std::fmt::Display for TimedOut {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Trial timed out")
    }
}

impl std::error::Error for TimedOut {}

fn check_deadline(deadline: Option<Instant>) -> Result<()> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(TimedOut.into());
    }
    Ok(())
}

/// No child existed: callers can distinguish launcher failure from a child
/// that started and then failed its own work.
#[derive(Debug)]
pub(crate) struct NotStarted {
    name: String,
}

impl std::fmt::Display for NotStarted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "could not run {}", self.name)
    }
}

impl std::error::Error for NotStarted {}

fn captured(
    command: &mut dyn Invocation,
    input: Option<&[u8]>,
    control: Control<'_>,
    deadline: Option<Instant>,
    check: &dyn Fn() -> Result<()>,
) -> Result<Output> {
    let cli = control.name.to_owned();
    let (execution, _) = execute(
        command,
        input,
        Operation::Capture(control, deadline),
        check,
        move |pipe| read(pipe).with_context(|| format!("could not read {cli}'s stdout")),
    );
    let output = execution?;
    Ok(Output {
        status: output.status,
        stdout: output.stdout.expect("captured stdout"),
        stderr: output.stderr,
    })
}

/// Recovered consumer state accompanies an independent execution result.
#[derive(Debug)]
pub(crate) struct Streamed<T> {
    pub execution: Result<ExitStatus>,
    pub state: T,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct StreamOptions<'a> {
    pub deadline: Option<Instant>,
    pub working_logs: Option<WorkingLogs<'a>>,
}

/// Consume stdout concurrently with prompt I/O and an optional deadline. Preserve
/// state after any normal consumer return, even when execution fails. Return
/// only after completion or whole-tree cleanup and every worker is joined.
/// A consumer panic or any startup failure returns no state. Recorded ordinary
/// interruption suppresses recovery even after a normal consumer return.
pub(crate) fn streaming<T: Send + 'static>(
    command: &mut dyn Invocation,
    input: Option<&[u8]>,
    control: Control<'_>,
    options: StreamOptions<'_>,
    mut state: T,
    consume: impl FnOnce(ChildStdout, &mut T) -> Result<()> + Send + 'static,
) -> Result<Streamed<T>> {
    // One send fits without waiting for the caller, which must first finish
    // supervising and joining all workers, including on transport failure.
    let (completed, recovered) = mpsc::sync_channel(1);
    let (execution, started) = execute(
        command,
        input,
        Operation::Stream(control, options),
        &|| Ok(()),
        move |pipe| {
            let result = consume(pipe, &mut state);
            let _ = completed.send(state);
            result
        },
    );
    let execution = execution.map(|output| output.status);
    control.interruption.check()?;
    if !started {
        return Err(execution.expect_err("startup failure cannot execute successfully"));
    }
    match recovered.try_recv() {
        Ok(state) => Ok(Streamed { execution, state }),
        Err(_) => Err(execution.expect_err("a successful consumer always returns its state")),
    }
}

fn read(mut pipe: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[derive(Clone, Copy)]
enum Operation<'a> {
    Capture(Control<'a>, Option<Instant>),
    Stream(Control<'a>, StreamOptions<'a>),
    Bounded {
        name: &'a str,
        mode: BoundedMode,
        limit: &'a pipe::Limit,
    },
}

#[derive(Clone, Copy)]
enum BoundedMode {
    OneShot(Stdout),
    Exchange,
}

enum Stop<'a> {
    Configured(&'a dyn Fn(&mut Child)),
    Hard {
        group: tree::OwnedGroup,
        limit: &'a pipe::Limit,
    },
}

struct ExecutionOutput<T> {
    status: ExitStatus,
    stdout: Option<T>,
    stderr: Vec<u8>,
}

fn execute<'a, T: Send + 'static>(
    invocation: &'a mut dyn Invocation,
    input: Option<&[u8]>,
    operation: Operation<'a>,
    check: &'a dyn Fn() -> Result<()>,
    consume: impl FnOnce(ChildStdout) -> Result<T> + Send + 'static,
) -> (Result<ExecutionOutput<T>>, bool) {
    let (command, observer) = invocation.parts();
    let (name, interruption, deadline, working_logs) = match operation {
        Operation::Capture(control, deadline) => {
            (control.name, control.interruption, deadline, None)
        }
        Operation::Stream(control, options) => (
            control.name,
            control.interruption,
            options.deadline,
            options.working_logs,
        ),
        Operation::Bounded { name, limit, .. } => {
            (name, Interruption::Ordinary, Some(limit.deadline), None)
        }
    };
    let capture_stdout = !matches!(
        operation,
        Operation::Bounded {
            mode: BoundedMode::OneShot(Stdout::Discard),
            ..
        }
    );
    let exchange_limit = if let Operation::Bounded {
        mode: BoundedMode::Exchange,
        limit,
        ..
    } = operation
    {
        Some(limit)
    } else {
        None
    };
    let mut started = false;
    let result = (|| {
        if interruption.requested() {
            bail!("interrupted");
        }
        check()?;
        if matches!(operation, Operation::Bounded { .. }) {
            check_deadline(deadline)?;
        }
        let cli = name.to_owned();
        let (wake, awakened) = mpsc::channel();
        #[cfg(test)]
        let fault = faults::Fault::from(command);
        command
            .process_group(0)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(if capture_stdout {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        // Streaming callers can retain private stderr in a file. Otherwise a
        // new Command's default already inherits it, as ordinary sessions do.
        match operation {
            Operation::Capture(..) => {
                command.stderr(Stdio::piped());
            }
            Operation::Bounded { .. } => {
                command.stderr(Stdio::null());
            }
            Operation::Stream(..) => {}
        }
        let child = command
            .spawn()
            .with_context(|| NotStarted { name: cli.clone() })?;
        let (stop, session) = match operation {
            Operation::Capture(control, _) | Operation::Stream(control, _) => (
                Stop::Configured(control.stop),
                session::Session::of(command),
            ),
            Operation::Bounded { limit, .. } => (
                Stop::Hard {
                    group: tree::OwnedGroup::new(&child),
                    limit,
                },
                None,
            ),
        };
        // Install ownership immediately: every fallible step after spawn is
        // covered, including pipe extraction and starting workers.
        let mut owned = Execution {
            session,
            working_line: working_logs.map(working_line::WorkingLine::new),
            observer,
            check,
            deadline,
            name,
            interruption,
            stop,
            child,
            awakened,
            stdout: None,
            stderr: None,
            stdin: None,
            finish_on_stdout: exchange_limit.is_some(),
            completed: false,
        };
        let result = (|| {
            if capture_stdout {
                #[cfg(test)]
                fault.fire("stdout-pipe")?;
                let pipe = owned
                    .child
                    .stdout
                    .take()
                    .with_context(|| format!("no stdout from {name}"))?;
                let reader = if matches!(operation, Operation::Stream(..)) {
                    "the session stream reader".to_string()
                } else {
                    format!("{cli}'s stdout reader")
                };
                #[cfg(test)]
                fault.fire("stdout-start")?;
                #[cfg(test)]
                let stdout_fault = fault.clone();
                owned.stdout = Some(Worker::start(reader, wake.clone(), move || {
                    #[cfg(test)]
                    stdout_fault.fire("stdout-read")?;
                    consume(pipe)
                })?);
            }
            if matches!(operation, Operation::Capture(..)) {
                #[cfg(test)]
                fault.fire("stderr-pipe")?;
                let pipe = owned.child.stderr.take().context("no captured stderr")?;
                #[cfg(test)]
                fault.fire("stderr-start")?;
                #[cfg(test)]
                let stderr_fault = fault.clone();
                owned.stderr = Some(Worker::start(
                    format!("{cli}'s stderr reader"),
                    wake.clone(),
                    {
                        let cli = cli.clone();
                        move || {
                            #[cfg(test)]
                            stderr_fault.fire("stderr-read")?;
                            read(pipe).with_context(|| format!("could not read {cli}'s stderr"))
                        }
                    },
                )?);
            }
            if let Some(input) = input {
                #[cfg(test)]
                fault.fire("stdin-pipe")?;
                let mut pipe = owned.child.stdin.take().context("no prompt stdin")?;
                #[cfg(test)]
                fault.fire("stdin-start")?;
                let input = input.to_vec();
                let exchange_limit = exchange_limit.cloned();
                #[cfg(test)]
                let stdin_fault = fault.clone();
                owned.stdin = Some(Worker::start(
                    format!("{cli}'s prompt writer"),
                    wake.clone(),
                    move || {
                        #[cfg(test)]
                        stdin_fault.fire("stdin-write")?;
                        if let Some(limit) = exchange_limit {
                            let mut pipe = pipe::Cancellable::new(pipe, limit)?;
                            // A server can close its input and still reply.
                            let _ = pipe.write_all(&input);
                            return Ok(Some(pipe.into_inner()));
                        }
                        pipe.write_all(&input)
                            .with_context(|| format!("could not write the prompt to {cli}"))?;
                        // Dropping the pipe closes stdin, including for an empty prompt.
                        Ok(None)
                    },
                )?);
            }
            started = true;
            #[cfg(test)]
            fault.fire("wait")?;
            let status = owned.wait()?;
            let stdout = owned.stdout.as_mut().and_then(|worker| worker.value.take());
            let stderr = owned
                .stderr
                .as_mut()
                .and_then(|worker| worker.value.take())
                .unwrap_or_default();
            Ok(ExecutionOutput {
                status,
                stdout,
                stderr,
            })
        })();
        if !owned.completed && (result.is_err() || interruption.requested()) {
            let _ = owned.cleanup();
        } else {
            owned.completed = true;
        }
        result
    })();
    // Interruption may arrive while stopping or joining workers.
    (interruption.check().and(result), started)
}

struct Execution<'a, T> {
    session: Option<session::Session>,
    working_line: Option<working_line::WorkingLine<'a>>,
    observer: Option<&'a crate::scope::Scope>,
    check: &'a dyn Fn() -> Result<()>,
    deadline: Option<Instant>,
    name: &'a str,
    interruption: Interruption,
    stop: Stop<'a>,
    child: Child,
    awakened: mpsc::Receiver<()>,
    stdout: Option<Worker<T>>,
    stderr: Option<Worker<Vec<u8>>>,
    stdin: Option<Worker<Option<ChildStdin>>>,
    finish_on_stdout: bool,
    completed: bool,
}

impl<T> Execution<'_, T> {
    fn wait(&mut self) -> Result<ExitStatus> {
        let mut status = None;
        loop {
            self.observe();
            if self.interruption.requested() {
                bail!("interrupted");
            }
            (self.check)()?;
            check_deadline(self.deadline)?;
            if status.is_none() {
                status = self
                    .child
                    .try_wait()
                    .with_context(|| format!("could not wait for {}", self.name))?;
            }
            if status.is_some() {
                self.sweep_session();
            } else if let Some(working_line) = &mut self.working_line
                && let Some(silenced) = working_line.observe(self.child.id())
            {
                // Failing here stops the whole tree, as any execution error does.
                return Err(silenced.into());
            }
            let stdin_done = self
                .stdin
                .as_mut()
                .map(Worker::poll)
                .transpose()?
                .unwrap_or(true);
            let stdout = self.stdout.as_mut().map(Worker::poll).transpose();
            if matches!(self.stop, Stop::Hard { .. }) {
                // A pipe can reach the shared deadline between the start
                // of this iteration and polling its worker.
                check_deadline(self.deadline)?;
            }
            let stdout_done = stdout?.unwrap_or(true);
            if self.finish_on_stdout && stdout_done {
                return self
                    .cleanup()
                    .with_context(|| format!("could not wait for {}", self.name));
            }
            let stderr_done = self
                .stderr
                .as_mut()
                .map(Worker::poll)
                .transpose()?
                .unwrap_or(true);
            if let Some(status) = status
                && stdin_done
                && stdout_done
                && stderr_done
            {
                if self.interruption.requested() {
                    bail!("interrupted");
                }
                (self.check)()?;
                if matches!(self.stop, Stop::Hard { .. }) {
                    check_deadline(self.deadline)?;
                }
                return Ok(status);
            }
            if let Stop::Hard { group, .. } = &mut self.stop {
                #[cfg(test)]
                tests::before_group_observation();
                group.observe(status.is_none());
            }
            // Worker completion (including unwind) wakes us immediately.
            // EOF can precede child exit: when all I/O is joined, recheck
            // the child promptly without treating EOF as completion.
            let millis = if stdin_done && stdout_done && stderr_done {
                1
            } else {
                100
            };
            let wait = Duration::from_millis(millis);
            let wait = self.deadline.map_or(wait, |deadline| {
                wait.min(deadline.saturating_duration_since(Instant::now()))
            });
            let _ = self.awakened.recv_timeout(wait);
        }
    }

    fn observe(&self) {
        if let Some(observer) = self.observer {
            observer.sample();
        }
    }

    fn cleanup(&mut self) -> io::Result<ExitStatus> {
        match &mut self.stop {
            Stop::Configured(stop) => stop(&mut self.child),
            Stop::Hard { group, limit } => {
                limit.cancel();
                group.kill(&mut self.child);
            }
        }
        self.sweep_session_after_stop();
        let status = self.child.wait();
        // Pipes may still be attached if worker startup failed.
        drop(self.child.stdin.take());
        drop(self.child.stdout.take());
        drop(self.child.stderr.take());
        if let Some(mut worker) = self.stdin.take() {
            worker.join();
        }
        if let Some(worker) = &mut self.stdout {
            worker.join();
        }
        if let Some(worker) = &mut self.stderr {
            worker.join();
        }
        self.completed = true;
        status
    }

    fn sweep_session(&mut self) {
        if self.session.is_some()
            && let Stop::Configured(stop) = self.stop
        {
            // Keep the tree snapshot first, even on normal completion. The
            // final sweep then catches descendants already reparented away.
            stop(&mut self.child);
            self.sweep_session_after_stop();
        }
    }

    fn sweep_session_after_stop(&mut self) {
        if let Some(session) = self.session.take() {
            session.sweep(self.observer);
        }
    }
}

impl<T> Drop for Execution<'_, T> {
    fn drop(&mut self) {
        if !self.completed {
            let _ = self.cleanup();
        }
        // Cleanup owns stopping, reaping and joining, including on unwind.
        // Keep the last observation after all of them; never rerun `check`.
        self.observe();
    }
}

struct Worker<T> {
    handle: Option<JoinHandle<Result<T>>>,
    completed: Arc<AtomicBool>,
    value: Option<T>,
    name: String,
}

impl<T> Worker<T> {
    fn start(
        name: String,
        wake: mpsc::Sender<()>,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<Self>
    where
        T: Send + 'static,
    {
        let completed = Arc::new(AtomicBool::new(false));
        let notification = Completion {
            completed: Arc::clone(&completed),
            wake,
        };
        let handle = thread::Builder::new()
            .spawn(move || {
                let _notification = notification;
                work()
            })
            .with_context(|| format!("could not start {name}"))?;
        Ok(Self {
            handle: Some(handle),
            completed,
            value: None,
            name,
        })
    }

    /// Join only a completed worker while supervising the child. Its failure
    /// or panic must initiate cleanup even if the child has not exited yet.
    fn poll(&mut self) -> Result<bool> {
        if self.handle.is_some() && self.completed.load(Ordering::Acquire) {
            self.value = Some(self.handle.take().unwrap().join().map_err(|panic| {
                let cause = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("unknown panic");
                anyhow!("{} panicked: {cause}", self.name)
            })??);
        }
        Ok(self.handle.is_none())
    }

    fn join(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Dropped both on a normal worker return and while unwinding. Set readiness
/// before waking so the supervisor can join without racing is_finished().
struct Completion {
    completed: Arc<AtomicBool>,
    wake: mpsc::Sender<()>,
}

impl Drop for Completion {
    fn drop(&mut self) {
        self.completed.store(true, Ordering::Release);
        let _ = self.wake.send(());
    }
}
