//! Behavior through process supervision and signalling interfaces.

use super::*;
use crate::test_support::{ran_in_isolated_child, with_recorded_signal, write_executable};

use std::fs;
use std::path::Path;
use std::time::Instant;

use tempfile::TempDir;

thread_local! {
    static BEFORE_GROUP_OBSERVATION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn before_group_observation() {
    if let Some(before_observation) = BEFORE_GROUP_OBSERVATION.with(|hook| hook.take()) {
        before_observation();
    }
}

fn shell(script: &str) -> Command {
    let mut command = Command::new("bash");
    command.args(["-c", script]);
    command
}

#[test]
fn is_alive_distinguishes_a_running_child_from_a_reaped_child() {
    let mut child = Command::new("sleep").arg("5").spawn().unwrap();
    let pid = child.id() as libc::pid_t;
    let alive = is_alive(pid);
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(alive, "a running child must be alive");
    assert!(!is_alive(pid), "a reaped child must be gone");
}

#[test]
fn is_alive_reports_a_nonexistent_pid_as_gone() {
    assert!(!is_alive(libc::pid_t::MAX));
}

#[test]
fn signal_delivers_to_one_child() {
    use std::os::unix::process::ExitStatusExt;

    let mut child = Command::new("sleep").arg("5").spawn().unwrap();
    let sent = signal(child.id() as libc::pid_t, libc::SIGTERM);
    if sent.is_err() {
        child.kill().unwrap();
    }
    let status = child.wait().unwrap();

    sent.unwrap();
    assert_eq!(status.signal(), Some(libc::SIGTERM));
}

#[test]
fn signal_rejects_process_group_selectors() {
    for pid in [0, -1, -(std::process::id() as libc::pid_t)] {
        assert_eq!(
            signal(pid, 0).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }
}

#[test]
fn signal_preserves_the_os_error_for_a_nonexistent_pid() {
    assert_eq!(
        signal(libc::pid_t::MAX, 0).unwrap_err().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn captured_scope_retains_live_kernel_evidence_after_events_disappear() {
    for counter in ["oom_kill", "oom_group_kill"] {
        let fixture = crate::scope::testing::Fixture::new();
        let mut invocation = fixture.launch(shell(&format!(
            "echo '{counter} 1' > \"$EVENTS\"; {}",
            crate::scope::testing::REMOVE_OBSERVED_EVENTS
        )));
        let result = output(
            &mut invocation,
            None,
            Control {
                name: "scoped fixture",
                interruption: Interruption::Ordinary,
                stop: &stop_fixture,
            },
        )
        .unwrap();
        assert_eq!(result.status.code(), Some(137), "{result:?}");
        assert!(!fixture.path("events").exists());
        assert!(invocation.oom_killed());
        assert_eq!(fixture.journal_reads(), 0);
    }
}

#[test]
fn scoped_spawn_failure_preserves_the_error_without_observing_an_unstarted_scope() {
    let fixture = crate::scope::testing::Fixture::new();
    fs::write(fixture.path("events"), "oom_kill 1").unwrap();
    let mut invocation = fixture.launch(Command::new("/thirdshift-no-such-command-fixture"));
    let error = output(
        &mut invocation,
        None,
        Control {
            name: "missing scoped fixture",
            interruption: Interruption::Ordinary,
            stop: &stop_fixture,
        },
    )
    .unwrap_err();
    assert!(error.is::<NotStarted>());
    assert_eq!(error.to_string(), "could not run missing scoped fixture");
    assert!(!fixture.path("observed").exists());
    assert_eq!(fixture.journal_reads(), 0);
}

#[test]
fn scoped_timeout_and_check_failure_keep_final_evidence_and_original_errors() {
    for timeout in [true, false] {
        let fixture = crate::scope::testing::Fixture::new();
        // An unreadable observation must neither abort execution nor mask the
        // deadline/check error. Cleanup replaces it with kernel evidence.
        fs::create_dir(fixture.path("events")).unwrap();
        let mut invocation = fixture.launch(shell("exec sleep 5"));
        let calls = std::cell::Cell::new(0);
        let stop = |child: &mut Child| {
            stop_fixture(child);
            fs::remove_dir(fixture.path("events")).unwrap();
            fs::write(fixture.path("events"), "oom_kill 1").unwrap();
        };
        let result = output_until(
            &mut invocation,
            None,
            Control {
                name: "scoped fixture",
                interruption: Interruption::Ordinary,
                stop: &stop,
            },
            Instant::now() + Duration::from_millis(100),
            &|| {
                calls.set(calls.get() + 1);
                if !timeout && calls.get() == 2 {
                    bail!("plan limit reached");
                }
                Ok(())
            },
        );
        let error = result.unwrap_err();
        if timeout {
            assert!(error.is::<TimedOut>(), "{error:#}");
        } else {
            assert_eq!(error.to_string(), "plan limit reached");
            assert_eq!(calls.get(), 2, "cleanup reran the fallible check");
        }
        assert!(invocation.oom_killed());
        assert_eq!(fixture.journal_reads(), 0);
    }
}

#[test]
fn captured_completion_preserves_both_byte_streams_and_nonzero_status() {
    let result = output(
        &mut shell("printf '\\377out\\000\\n'; printf '\\376err\\000\\n' >&2; exit 7"),
        None,
        Control {
            name: "fixture",
            interruption: Interruption::Ordinary,
            stop: &stop_fixture,
        },
    )
    .unwrap();

    assert_eq!(result.status.code(), Some(7));
    assert_eq!(result.stdout, b"\xffout\0\n");
    assert_eq!(result.stderr, b"\xfeerr\0\n");
}

#[test]
fn streamed_completion_preserves_raw_bytes_and_nonzero_status_in_consumer_state() {
    let consumed = streaming(
        &mut shell("printf 'unknown\\n\\377malformed\\n'; exit 9"),
        None,
        Control {
            name: "fixture",
            interruption: Interruption::Ordinary,
            stop: &stop_fixture,
        },
        StreamOptions::default(),
        (Vec::new(), "initial"),
        |pipe, state| {
            state.0 = read(pipe)?;
            state.1 = "finished";
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(consumed.execution.unwrap().code(), Some(9));
    assert_eq!(
        consumed.state,
        (b"unknown\n\xffmalformed\n".to_vec(), "finished")
    );
}

#[test]
fn captured_prompt_is_null_when_absent_and_written_once_then_closed_when_present() {
    for (input, expected) in [
        (None, "nullclosed"),
        (Some(""), "closed"),
        (Some("once"), "onceclosed"),
    ] {
        let result = output(
            &mut shell("if [ /dev/fd/0 -ef /dev/null ]; then printf null; fi; cat; printf closed"),
            input.map(str::as_bytes),
            Control {
                name: "fixture",
                interruption: Interruption::Ordinary,
                stop: &stop_fixture,
            },
        )
        .unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, expected.as_bytes());
    }
}

/// Cleanup uses only this fixture's recorded PID, including on assertion failure.
struct RecordedProcess(TempDir);

impl RecordedProcess {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn command(&self, script: &str) -> Command {
        let mut command = shell(script);
        command.env("PID_FILE", self.0.path().join("pid"));
        command
    }

    fn pid(&self) -> libc::pid_t {
        fs::read_to_string(self.0.path().join("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn assert_stopped(&self) {
        assert!(!is_alive(self.pid()), "the owned child survived cleanup");
    }

    fn assert_exited(&self) {
        // An orphan's reaper can run later. A zombie has already stopped.
        let pid = self.pid();
        let process = sysinfo::Pid::from_u32(pid as u32);
        let mut system = sysinfo::System::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while is_alive(pid) {
            system.refresh_processes_specifics(
                sysinfo::ProcessesToUpdate::Some(&[process]),
                true,
                sysinfo::ProcessRefreshKind::nothing().without_tasks(),
            );
            if system
                .process(process)
                .is_some_and(|process| process.status() == sysinfo::ProcessStatus::Zombie)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "owned process {pid} survived cleanup"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for RecordedProcess {
    fn drop(&mut self) {
        if let Ok(pid) = fs::read_to_string(self.0.path().join("pid"))
            && let Ok(pid) = pid.trim().parse()
            && is_alive(pid)
        {
            let _ = signal(pid, libc::SIGKILL);
        }
    }
}

#[test]
fn broken_prompt_stops_and_reaps_the_child_with_the_original_stdin_error() {
    let child = RecordedProcess::new();
    let started = Instant::now();
    let result = output(
        &mut child.command("echo $$ > \"$PID_FILE\"; exec 0<&-; exec sleep 5"),
        Some("p".repeat(1024 * 1024).as_bytes()),
        Control {
            name: "fixture",
            interruption: Interruption::Ordinary,
            stop: &stop_fixture,
        },
    );

    let error = result.unwrap_err();
    assert!(
        format!("{error:#}").contains("could not write the prompt to fixture"),
        "{error:#}"
    );
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::BrokenPipe
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    child.assert_stopped();
}

struct FailingLog;

impl Write for FailingLog {
    fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("log device failed"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn consumer_log_failure_cleans_up_even_with_a_blocked_prompt_writer() {
    let child = RecordedProcess::new();
    let escaped = RecordedProcess::new();
    let mut command = child.command(
        "set -m; trap 'wait; exit' TERM; echo $$ > \"$PID_FILE\"; \
         sleep 5 </dev/null >/dev/null 2>&1 & echo $! > \"$DESCENDANT_PID_FILE\"; \
         printf ready; wait",
    );
    command.env("DESCENDANT_PID_FILE", escaped.0.path().join("pid"));
    let started = Instant::now();
    let result = streaming(
        &mut command,
        Some("p".repeat(1024 * 1024).as_bytes()),
        Control {
            name: "fixture",
            interruption: Interruption::Ordinary,
            stop: &stop_fixture,
        },
        StreamOptions::default(),
        b"initial".to_vec(),
        |mut pipe, state| {
            let mut bytes = [0; 5];
            pipe.read_exact(&mut bytes)?;
            state.extend_from_slice(&bytes);
            FailingLog
                .write_all(&bytes)
                .context("could not write Session trace")
        },
    )
    .unwrap();

    assert_eq!(result.state, b"initialready");
    assert_eq!(
        format!("{:#}", result.execution.unwrap_err()),
        "could not write Session trace: log device failed"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    child.assert_stopped();
    escaped.assert_stopped();
}

#[test]
fn prompt_failure_retains_state_and_precedes_a_consumer_failure_during_cleanup() {
    let child = RecordedProcess::new();
    let scope = crate::scope::testing::Fixture::new();
    let events = scope.path("events");
    let mut invocation = scope
        .launch(child.command("echo $$ > \"$PID_FILE\"; printf ready; exec 0<&-; exec sleep 5"));
    let result = streaming(
        &mut invocation,
        Some("p".repeat(1024 * 1024).as_bytes()),
        Control {
            name: "fixture",
            interruption: Interruption::Ordinary,
            stop: &stop_fixture,
        },
        StreamOptions::default(),
        b"initial".to_vec(),
        move |mut pipe, state| {
            pipe.read_to_end(state)?;
            // EOF arrives during cleanup: the final observation must wait
            // for this consumer to finish, retaining its normal recovery.
            fs::write(events, "oom_kill 1")?;
            bail!("later consumer failure")
        },
    )
    .unwrap();

    assert_eq!(result.state, b"initialready");
    let error = result.execution.unwrap_err();
    assert_eq!(error.to_string(), "could not write the prompt to fixture");
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::BrokenPipe
    );
    child.assert_stopped();
    assert!(invocation.oom_killed());
    assert_eq!(scope.journal_reads(), 0);
}

#[test]
fn consumer_panic_stops_and_reaps_the_child_and_reports_its_cause() {
    let child = RecordedProcess::new();
    let started = Instant::now();
    let result = streaming::<()>(
        &mut child.command("echo $$ > \"$PID_FILE\"; printf ready; exec sleep 5"),
        None,
        Control {
            name: "fixture",
            interruption: Interruption::Ordinary,
            stop: &stop_fixture,
        },
        StreamOptions::default(),
        (),
        |mut pipe, _state| {
            pipe.read_exact(&mut [0; 5])?;
            panic!("consumer exploded");
        },
    );

    assert_eq!(
        format!("{:#}", result.unwrap_err()),
        "the session stream reader panicked: consumer exploded"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    child.assert_stopped();
}

#[test]
fn unread_captured_prompt_remains_interruptible() {
    assert_unread_prompt_interruptible(
        "process::tests::unread_captured_prompt_remains_interruptible",
        true,
    );
}

#[test]
fn unread_streamed_prompt_remains_interruptible() {
    assert_unread_prompt_interruptible(
        "process::tests::unread_streamed_prompt_remains_interruptible",
        false,
    );
}

#[test]
fn eof_does_not_finish_either_operation_before_the_child_exits() {
    for captured in [true, false] {
        let mut command = shell("exec 1>&- 2>&-; sleep 0.3; exit 7");
        let started = Instant::now();
        let status = if captured {
            output(
                &mut command,
                None,
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
            )
            .unwrap()
            .status
        } else {
            streaming(
                &mut command,
                None,
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
                StreamOptions::default(),
                Vec::new(),
                |pipe, state| {
                    *state = read(pipe)?;
                    Ok(())
                },
            )
            .unwrap()
            .execution
            .unwrap()
        };
        assert_eq!(status.code(), Some(7));
        assert!(started.elapsed() >= Duration::from_millis(250));
    }
}

#[test]
fn both_operations_wait_for_output_held_after_child_exit() {
    for captured in [true, false] {
        let mut command = shell("(sleep 0.3; printf late) & exit 7");
        let (status, bytes) = if captured {
            let result = output(
                &mut command,
                None,
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
            )
            .unwrap();
            (result.status, result.stdout)
        } else {
            let result = streaming(
                &mut command,
                None,
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
                StreamOptions::default(),
                Vec::new(),
                |pipe, state| {
                    *state = read(pipe)?;
                    Ok(())
                },
            )
            .unwrap();
            (result.execution.unwrap(), result.state)
        };
        assert_eq!(status.code(), Some(7));
        assert_eq!(bytes, b"late");
    }
}

#[test]
fn one_shot_deadline_stops_a_stdout_holder_after_its_launcher_exits() {
    let holder = RecordedProcess::new();
    let ready = holder.0.path().join("launcher-reaped");
    let mut command = holder.command(
        "bash -c 'echo $$ > \"$PID_FILE\"; \
         while kill -0 \"$1\" 2>/dev/null; do sleep 0.01; done; \
         : > \"$READY\"; exec sleep 12' holder $$ & exit 7",
    );
    command.env("READY", &ready);
    let started = Instant::now();

    let result = one_shot(
        &mut command,
        "fixture",
        Stdout::Capture,
        started + Duration::from_secs(3),
    );

    assert!(ready.exists(), "fixture did not observe launcher exit");
    assert!(
        matches!(result, Err(ref error) if error.is::<TimedOut>()),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(6));
    holder.assert_exited();
}

#[test]
fn a_slow_process_listing_does_not_extend_a_one_shot_deadline() {
    if ran_in_isolated_child(|root, command| {
        write_executable(&root.join("ps"), "#!/bin/sh\nexec /bin/sleep 8\n");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::iter::once(root.to_path_buf()).chain(std::env::split_paths(&path));
        command.env("PATH", std::env::join_paths(path).unwrap());
    }) {
        return;
    }
    let started = Instant::now();
    let result = one_shot(
        &mut shell("exec sleep 12"),
        "fixture",
        Stdout::Discard,
        started + Duration::from_secs(3),
    );

    assert!(
        matches!(result, Err(ref error) if error.is::<TimedOut>()),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(6));
}

#[test]
fn interrupting_a_one_shot_stops_its_launcher_in_another_group() {
    if ran_in_isolated_child(|_, command| {
        command.process_group(0);
    }) {
        return;
    }
    with_recorded_signal(
        "process::tests::interrupting_a_one_shot_stops_its_launcher_in_another_group",
        |signal| {
            let launcher = RecordedProcess::new();
            let mut command = launcher.command(
                "echo $$ > \"$PID_FILE\"; kill -\"$SIGNAL\" \"$SUPERVISOR\"; exec sleep 12",
            );
            command
                .env("SIGNAL", signal.to_string())
                .env("SUPERVISOR", std::process::id().to_string());
            // SAFETY: these calls only query the test's group and move the
            // fixture itself into it after one_shot creates a fresh group.
            unsafe {
                let group = libc::getpgrp();
                command.pre_exec(move || {
                    if libc::setpgid(0, group) == 0 {
                        Ok(())
                    } else {
                        Err(io::Error::last_os_error())
                    }
                });
            }
            let started = Instant::now();
            let result = one_shot(
                &mut command,
                "fixture",
                Stdout::Discard,
                started + Duration::from_secs(10),
            );

            assert_eq!(result.unwrap_err().to_string(), "interrupted");
            assert!(started.elapsed() < Duration::from_secs(6));
            launcher.assert_stopped();
        },
    );
}

#[test]
fn one_shot_returns_raw_stdout_or_status_only_with_null_stdin_and_stderr() {
    for stdout in [Stdout::Capture, Stdout::Discard] {
        let result = one_shot(
            &mut shell(
                "[ /dev/fd/0 -ef /dev/null ] && [ /dev/fd/2 -ef /dev/null ] || exit 1; \
                 if [ /dev/fd/1 -ef /dev/null ]; then exit 8; fi; \
                 printf '\\377out\\000\\n'; exit 7",
            ),
            "fixture",
            stdout,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();

        match stdout {
            Stdout::Capture => {
                assert_eq!(result.status.code(), Some(7));
                assert_eq!(result.stdout, b"\xffout\0\n");
            }
            Stdout::Discard => {
                assert_eq!(result.status.code(), Some(8));
                assert!(result.stdout.is_empty());
            }
        }
    }
}

#[test]
fn exchange_finishes_on_the_reply_while_stdin_and_launcher_are_still_open() {
    use std::io::{BufRead, BufReader};

    let launcher = RecordedProcess::new();
    let mut command = launcher.command(
        r#"
        echo $$ > "$PID_FILE"
        read -r request && [ "$request" = 'request' ] || exit 1
        read -r -t 1 extra
        [ "$?" -gt 128 ] || exit 2
        printf 'reply\n'
        exec sleep 20
        "#,
    );
    let started = Instant::now();
    let reply = exchange(
        &mut command,
        "fixture",
        b"request\n",
        started + Duration::from_secs(10),
        |stdout| BufReader::new(stdout).lines().next().transpose().unwrap(),
    )
    .unwrap();

    assert_eq!(reply.flatten().as_deref(), Some("reply"));
    assert!(started.elapsed() < Duration::from_secs(8));
    launcher.assert_stopped();
}

#[test]
fn exchange_keeps_complete_replies_at_the_deadline_with_both_pipes_held_open() {
    use std::io::{BufRead, BufReader};

    let launcher = RecordedProcess::new();
    let holder = RecordedProcess::new();
    let mut command = launcher.command(
        r#"
        echo $$ > "$PID_FILE"
        set -m
        (printf 'reply\nunfinished'; exec sleep 20) <&0 &
        echo "$!" > "$HOLDER_PID_FILE"
        wait
        "#,
    );
    command.env("HOLDER_PID_FILE", holder.0.path().join("pid"));
    let started = Instant::now();
    let timeout = Duration::from_secs(5);
    let replies = exchange(
        &mut command,
        "fixture",
        &vec![b'x'; 2 * 1024 * 1024],
        started + timeout,
        |stdout| {
            BufReader::new(stdout)
                .lines()
                .map_while(|line| line.ok())
                .collect::<Vec<_>>()
        },
    )
    .unwrap();

    assert_eq!(replies.unwrap(), ["reply"]);
    assert!(started.elapsed() >= timeout);
    assert!(started.elapsed() < Duration::from_secs(9));
    launcher.assert_stopped();
    holder.assert_exited();
}

#[test]
fn exchange_rejects_replies_after_the_deadline_during_a_slow_group_observation() {
    use std::io::{BufRead, BufReader};

    let launcher = RecordedProcess::new();
    let release = launcher.0.path().join("release");
    let mut command = launcher.command(
        r#"
        echo $$ > "$PID_FILE"
        read -r request && [ "$request" = 'request' ] || exit 1
        until [ -e "$RELEASE" ]; do sleep 0.01; done
        printf 'late reply\n'
        exec sleep 20
        "#,
    );
    command.env("RELEASE", &release);
    let deadline = Instant::now() + Duration::from_secs(5);
    let (reader_done, observed_done) = mpsc::channel();
    BEFORE_GROUP_OBSERVATION.with(|hook| {
        hook.replace(Some(Box::new(move || {
            thread::sleep(deadline.saturating_duration_since(Instant::now()));
            fs::write(release, b"").unwrap();
            observed_done.recv_timeout(Duration::from_secs(4)).unwrap();
        })));
    });

    let reply = exchange(
        &mut command,
        "fixture",
        b"request\n",
        deadline,
        move |stdout| {
            let reply = BufReader::new(stdout)
                .lines()
                .next()
                .and_then(|line| line.ok());
            let _ = reader_done.send(());
            reply
        },
    )
    .unwrap();

    assert_eq!(reply.flatten(), None);
    launcher.assert_stopped();
}

#[test]
fn exchange_collects_a_final_line_at_stdout_eof_even_if_the_write_ends_early() {
    use std::io::{BufRead, BufReader};

    let launcher = RecordedProcess::new();
    let mut command = launcher.command(
        "echo $$ > \"$PID_FILE\"; exec 0<&-; printf 'final reply'; exec 1>&-; exec sleep 20",
    );
    let started = Instant::now();
    let replies = exchange(
        &mut command,
        "fixture",
        &vec![b'x'; 2 * 1024 * 1024],
        started + Duration::from_secs(10),
        |stdout| {
            BufReader::new(stdout)
                .lines()
                .collect::<io::Result<Vec<_>>>()
                .unwrap()
        },
    )
    .unwrap();

    assert_eq!(replies.unwrap(), ["final reply"]);
    assert!(started.elapsed() < Duration::from_secs(8));
    launcher.assert_stopped();
}

#[test]
fn normal_completion_leaves_background_work_without_owned_io_running() {
    for captured in [true, false] {
        let work = RecordedProcess::new();
        let mut command =
            work.command("sleep 5 </dev/null >/dev/null 2>&1 & echo $! > \"$PID_FILE\"; exit 0");
        let status = if captured {
            output(
                &mut command,
                None,
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
            )
            .unwrap()
            .status
        } else {
            streaming(
                &mut command,
                None,
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
                StreamOptions::default(),
                (),
                |pipe, _state| {
                    read(pipe)?;
                    Ok(())
                },
            )
            .unwrap()
            .execution
            .unwrap()
        };

        assert!(status.success());
        assert!(
            is_alive(work.pid()),
            "normal completion killed background work"
        );
    }
}

#[test]
fn captured_completion_waits_for_stderr_after_stdout_and_child_exit() {
    let result = output(
        &mut shell("(exec 1>&-; sleep 0.3; printf late-diagnostic >&2) & exit 7"),
        None,
        Control {
            name: "fixture",
            interruption: Interruption::Ordinary,
            stop: &stop_fixture,
        },
    )
    .unwrap();

    assert_eq!(result.status.code(), Some(7));
    assert!(result.stdout.is_empty());
    assert_eq!(result.stderr, b"late-diagnostic");
}

fn assert_unread_prompt_interruptible(test_name: &str, captured: bool) {
    const SIGNAL_DIR: &str = "THIRDSHIFT_PROCESS_TEST_SIGNAL_DIR";
    // Run this interface test alone in another process: the interruption
    // predicate is process-wide and must not affect concurrent unit tests.
    if let Some(dir) = std::env::var_os(SIGNAL_DIR) {
        interrupt::install().unwrap();
        let owned = RecordedProcess::new();
        let mut command =
            owned.command("echo $$ > \"$PID_FILE\"; touch \"$READY_FILE\"; exec sleep 5");
        command.env("READY_FILE", Path::new(&dir).join("ready"));
        let scope = crate::scope::testing::Fixture::new();
        let mut invocation = scope.launch(command);
        let stop = |child: &mut Child| {
            stop_fixture(child);
            fs::write(scope.path("events"), "oom_kill 1").unwrap();
        };
        let prompt = "p".repeat(1024 * 1024);
        let result = if captured {
            output(
                &mut invocation,
                Some(prompt.as_bytes()),
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop,
                },
            )
            .map(|_| ())
        } else {
            streaming(
                &mut invocation,
                Some(prompt.as_bytes()),
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop,
                },
                StreamOptions::default(),
                Vec::new(),
                |pipe, state| {
                    *state = read(pipe)?;
                    Ok(())
                },
            )
            .map(|_| ())
        };
        assert_eq!(format!("{:#}", result.unwrap_err()), "interrupted");
        owned.assert_stopped();
        assert!(invocation.oom_killed());
        assert_eq!(scope.journal_reads(), 0);
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name, "--nocapture"])
        .env(SIGNAL_DIR, dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !dir.path().join("ready").exists() && Instant::now() < deadline {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if !dir.path().join("ready").exists() {
        let _ = child.kill();
        let result = child.wait_with_output().unwrap();
        panic!("the isolated test never started: {result:?}");
    }
    let interrupted_at = Instant::now();
    signal(child.id() as libc::pid_t, libc::SIGINT).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(
        interrupted_at.elapsed() < Duration::from_secs(2),
        "the unread prompt prevented interruption"
    );
}

fn stop_fixture(child: &mut Child) {
    stop(child, &[libc::SIGTERM]);
}

#[test]
fn completion_ignores_recorded_signals_without_permitting_ordinary_work() {
    with_recorded_signal(
        "process::tests::completion_ignores_recorded_signals_without_permitting_ordinary_work",
        |signal| {
            signal_hook::low_level::raise(signal).unwrap();
            let result = output(
                &mut shell("cat; printf diagnostic >&2; exit 7"),
                Some(b"\xffonce\0"),
                Control {
                    name: "fixture",
                    interruption: Interruption::Completion,
                    stop: &stop_fixture,
                },
            )
            .unwrap();
            assert_eq!(result.status.code(), Some(7));
            assert_eq!(result.stdout, b"\xffonce\0");
            assert_eq!(result.stderr, b"diagnostic");
            assert!(interrupt::requested());

            let streamed = streaming(
                &mut shell("printf retained; exec 0<&-; exec sleep 0.2"),
                Some(&vec![b'p'; 1024 * 1024]),
                Control {
                    name: "fixture",
                    interruption: Interruption::Completion,
                    stop: &stop_fixture,
                },
                StreamOptions::default(),
                Vec::new(),
                |mut pipe, state| {
                    pipe.read_to_end(state)?;
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(streamed.state, b"retained");
            assert_eq!(
                streamed
                    .execution
                    .unwrap_err()
                    .downcast_ref::<std::io::Error>()
                    .unwrap()
                    .kind(),
                std::io::ErrorKind::BrokenPipe
            );
            let panicked = streaming(
                &mut shell("printf ready; exec sleep 0.2"),
                None,
                Control {
                    name: "fixture",
                    interruption: Interruption::Completion,
                    stop: &stop_fixture,
                },
                StreamOptions::default(),
                (),
                |mut pipe, _| {
                    pipe.read_exact(&mut [0; 5])?;
                    panic!("completion consumer exploded")
                },
            )
            .unwrap_err();
            assert!(
                panicked
                    .to_string()
                    .contains("completion consumer exploded")
            );
            assert!(interrupt::requested());

            let refused = RecordedProcess::new();
            let result = output(
                &mut refused.command("echo $$ > \"$PID_FILE\""),
                None,
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
            );
            assert_eq!(result.unwrap_err().to_string(), "interrupted");
            assert!(!refused.0.path().join("pid").exists());
        },
    );
}

#[test]
#[ignore = "local short-capture latency probe; no timing assertion for CI"]
fn representative_short_captures() {
    for executable in ["true", "bash"] {
        let started = Instant::now();
        for _ in 0..25 {
            let mut command = Command::new(executable);
            if executable == "bash" {
                command.args(["-c", "printf short"]);
            }
            let result = output(
                &mut command,
                None,
                Control {
                    name: executable,
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
            )
            .unwrap();
            assert!(result.status.success());
            if executable == "bash" {
                assert_eq!(result.stdout, b"short");
            }
        }
        eprintln!(
            "{executable}: 25 captures in {:?} (mean {:?})",
            started.elapsed(),
            started.elapsed() / 25
        );
    }
}

#[test]
fn startup_failure_returns_no_state_even_when_the_consumer_has_returned() {
    let owned = RecordedProcess::new();
    let gate = owned.0.path().join("consumer-returned");
    let mut command = shell("printf ready; exec sleep 0.2");
    command.env("THIRDSHIFT_EXECUTION_TEST_FAULT", "stdin-start");
    command.env("THIRDSHIFT_EXECUTION_TEST_GATE", &gate);
    let stop = |child: &mut Child| {
        fs::write(owned.0.path().join("pid"), child.id().to_string()).unwrap();
        stop_fixture(child);
    };
    let result = streaming(
        &mut command,
        Some(b"prompt"),
        Control {
            name: "fixture",
            interruption: Interruption::Ordinary,
            stop: &stop,
        },
        StreamOptions::default(),
        Vec::new(),
        move |mut pipe, state| {
            let mut bytes = [0; 5];
            pipe.read_exact(&mut bytes)?;
            state.extend_from_slice(&bytes);
            fs::write(gate, "returned")?;
            Ok(())
        },
    );
    assert!(
        result.is_err(),
        "startup failure returned recovered state: {result:?}"
    );
    owned.assert_stopped();
}

#[test]
fn active_ordinary_cancellation_does_not_cancel_concurrent_completion() {
    with_recorded_signal(
        "process::tests::active_ordinary_cancellation_does_not_cancel_concurrent_completion",
        |signal| {
            let owned = RecordedProcess::new();
            let ready = owned.0.path().join("completion-ready");
            let mut completion = shell("touch \"$READY\"; sleep 0.3; printf completed; exit 7");
            completion.env("READY", &ready);
            let finishing = thread::spawn(move || {
                output(
                    &mut completion,
                    None,
                    Control {
                        name: "completion fixture",
                        interruption: Interruption::Completion,
                        stop: &stop_fixture,
                    },
                )
            });
            let mut ordinary = owned.command("while ! test -f \"$READY\"; do sleep 0.01; done; echo $$ > \"$PID_FILE\"; kill -\"$SIGNAL\" \"$SUPERVISOR\"; exec sleep 5");
            ordinary
                .env("READY", &ready)
                .env("SIGNAL", signal.to_string())
                .env("SUPERVISOR", std::process::id().to_string());
            let started = Instant::now();
            let result = output(
                &mut ordinary,
                Some(&vec![b'p'; 1024 * 1024]),
                Control {
                    name: "ordinary fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
            );
            // Join this exact concurrent operation before any assertion can unwind.
            let completed = finishing.join().unwrap().unwrap();
            assert_eq!(result.unwrap_err().to_string(), "interrupted");
            owned.assert_stopped();
            assert_eq!(completed.status.code(), Some(7));
            assert_eq!(completed.stdout, b"completed");
            assert!(interrupt::requested());
            assert!(started.elapsed() < Duration::from_secs(2));
        },
    );
}

#[test]
fn interruption_after_cli_exit_stops_ordinary_pipe_holders_but_completion_drains_them() {
    with_recorded_signal(
        "process::tests::interruption_after_cli_exit_stops_ordinary_pipe_holders_but_completion_drains_them",
        |signal| {
            // Completion receives the new signal while its direct CLI has exited.
            // The following ordinary call observes that same unchanged flag.
            for policy in [Interruption::Completion, Interruption::Ordinary] {
                let holder = RecordedProcess::new();
                let mut command = holder.command("bash -c 'while kill -0 \"$1\" 2>/dev/null; do sleep 0.01; done; echo $$ > \"$PID_FILE\"; kill -\"$SIGNAL\" \"$SUPERVISOR\"; sleep 0.2; printf late' holder $$ & exit 7");
                command
                    .env("SIGNAL", signal.to_string())
                    .env("SUPERVISOR", std::process::id().to_string());
                let result = output(
                    &mut command,
                    None,
                    Control {
                        name: "fixture",
                        interruption: policy,
                        stop: &stop_fixture,
                    },
                );
                if matches!(policy, Interruption::Completion) {
                    let result = result.unwrap();
                    assert_eq!(result.status.code(), Some(7));
                    assert_eq!(result.stdout, b"late");
                } else {
                    assert_eq!(result.unwrap_err().to_string(), "interrupted");
                    assert!(!holder.0.path().join("pid").exists());
                }
                assert!(interrupt::requested());
            }
        },
    );
}

#[test]
fn active_ordinary_cancellation_stops_output_held_after_cli_exit() {
    with_recorded_signal(
        "process::tests::active_ordinary_cancellation_stops_output_held_after_cli_exit",
        |signal| {
            let holder = RecordedProcess::new();
            let mut command = holder.command("bash -c 'while kill -0 \"$1\" 2>/dev/null; do sleep 0.01; done; echo $$ > \"$PID_FILE\"; kill -\"$SIGNAL\" \"$SUPERVISOR\"; exec sleep 5' holder $$ & exit 7");
            command
                .env("SIGNAL", signal.to_string())
                .env("SUPERVISOR", std::process::id().to_string());
            let started = Instant::now();
            let result = output(
                &mut command,
                None,
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop_fixture,
                },
            );
            assert_eq!(result.unwrap_err().to_string(), "interrupted");
            assert!(started.elapsed() < Duration::from_secs(2));
            holder.assert_stopped();
        },
    );
}

#[test]
fn captured_execution_drains_full_pipes_concurrently_with_binary_stdin() {
    let result = output(
        &mut shell("head -c 262144 /dev/zero & head -c 262144 /dev/zero >&2 & cat >/dev/null; wait; printf drained"),
        Some(&vec![0xff; 262144]),
        Control { name: "fixture", interruption: Interruption::Ordinary, stop: &stop_fixture },
    ).unwrap();
    assert!(result.status.success());
    let mut stdout = vec![0; 262144];
    stdout.extend_from_slice(b"drained");
    assert_eq!(result.stdout, stdout);
    assert_eq!(result.stderr, vec![0; 262144]);
}

#[test]
fn captured_setup_and_worker_faults_stop_reap_and_join_before_return() {
    for fault in [
        "stdout-pipe",
        "stdout-start",
        "stderr-pipe",
        "stderr-start",
        "stdin-pipe",
        "stdin-start",
        "stdout-read",
        "stderr-read",
        "stdin-write",
        "stdout-read-panic",
        "stderr-read-panic",
        "stdin-write-panic",
        "stderr-start-panic",
        "wait-panic",
    ] {
        let owned = RecordedProcess::new();
        let scope = crate::scope::testing::Fixture::new();
        let mut command = shell("exec sleep 0.2");
        command.env("THIRDSHIFT_EXECUTION_TEST_FAULT", fault);
        let mut invocation = scope.launch(command);
        let stop = |child: &mut Child| {
            fs::write(owned.0.path().join("pid"), child.id().to_string()).unwrap();
            stop_fixture(child);
            fs::write(scope.path("events"), "oom_group_kill 1").unwrap();
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            output(
                &mut invocation,
                Some(b"prompt"),
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop,
                },
            )
        }));
        assert!(
            matches!(result, Err(_) | Ok(Err(_))),
            "{fault} returned success"
        );
        owned.assert_stopped();
        assert!(
            invocation.oom_killed(),
            "{fault} lost the final observation"
        );
        assert_eq!(scope.journal_reads(), 0);
    }
}

#[test]
fn interruption_during_cleanup_suppresses_retained_state_and_transport_failure() {
    with_recorded_signal(
        "process::tests::interruption_during_cleanup_suppresses_retained_state_and_transport_failure",
        |signal| {
            let owned = RecordedProcess::new();
            let stop = |child: &mut Child| {
                signal_hook::low_level::raise(signal).unwrap();
                stop_fixture(child);
            };
            let result = streaming(
                &mut owned
                    .command("echo $$ > \"$PID_FILE\"; printf ready; exec 0<&-; exec sleep 5"),
                Some(&vec![b'p'; 1024 * 1024]),
                Control {
                    name: "fixture",
                    interruption: Interruption::Ordinary,
                    stop: &stop,
                },
                StreamOptions::default(),
                Vec::new(),
                |mut pipe, state| {
                    pipe.read_to_end(state)?;
                    Ok(())
                },
            );
            assert_eq!(result.unwrap_err().to_string(), "interrupted");
            owned.assert_stopped();
        },
    );
}

#[test]
fn spawn_failure_returns_no_streamed_state_and_names_the_command() {
    let result = streaming(
        &mut Command::new("/thirdshift-no-such-command-fixture"),
        None,
        Control {
            name: "missing fixture",
            interruption: Interruption::Ordinary,
            stop: &stop_fixture,
        },
        StreamOptions::default(),
        "initial",
        |_, _| panic!("consumer must not run after spawn failure"),
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "could not run missing fixture"
    );
}
