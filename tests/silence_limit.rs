//! The Silence limit: thirdshift ends a session whose Session trace and
//! Command log stop growing and whose processes use no CPU for
//! `inbox.silence_limit_minutes`, with its whole process tree, and treats
//! it as a Harness error: the Step starts again on the next route, or the
//! Command fails through its usual Recovery when there is none.

mod support;

use std::fs;

use serde_json::Value;
use support::Scenario;

const LOGS: &str = "home/.thirdshift/logs/acme/widgets/commands/issue";
const ENDED: &str = "implement: ended the session at the Silence limit after ";

/// The agent commits its work and opens a PR.
const OPENS_PR: &str = r#"
echo "feature" > feature.txt
git add feature.txt
git commit -q -m "Add feature"
gh pr create --base main --head issue-7 --title "Add feature" --body "Closes #7"
"#;

/// Two-second working-line checks and, with a limit of four minutes, an
/// eight-second Silence limit: several seconds of room for the sessions
/// that are meant to finish, even on a loaded machine.
const SHORT_MINUTES: &[(&str, &str)] = &[
    ("THIRDSHIFT_WAITING_MINUTE_MS", "1000"),
    ("THIRDSHIFT_SILENCE_MINUTE_MS", "2000"),
];

fn config(routes: &str, limit: u64) -> String {
    format!(
        "{routes}[logs]\nwaiting_line_minutes = 2\n\
         [inbox]\nsilent_minutes = 3\nsilence_limit_minutes = {limit}\n"
    )
}

/// On Claude Code, write the session's shell's and its sleeping child's
/// pids, leave an uncommitted file, then sleep without CPU use. On Codex,
/// open the pull request.
fn sleeps_on_claude(scenario: &Scenario) -> String {
    format!(
        r#"
if [ -n "${{FAKE_CODEX_ERROR:-}}" ]; then
{OPENS_PR}
    exit 0
fi
echo draft > draft.txt
echo $$ > '{shell}'
sleep 300 &
echo $! > '{sleeper}'
wait
"#,
        shell = scenario.path("shell.pid").display(),
        sleeper = scenario.path("sleeper.pid").display(),
    )
}

fn pid(scenario: &Scenario, name: &str) -> libc::pid_t {
    fs::read_to_string(scenario.path(name))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// Whether `pid` still runs: a zombie waiting for its reaper does not.
fn running(pid: libc::pid_t) -> bool {
    if cfg!(target_os = "linux") {
        return fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(") ")
                .is_some_and(|(_, fields)| !fields.starts_with('Z'))
        });
    }
    // SAFETY: signal 0 probes only the exact PID the fake session recorded.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn command_log(scenario: &Scenario) -> String {
    let logs = scenario.log_files(LOGS, "log");
    assert_eq!(logs.len(), 1, "logs: {logs:?}");
    fs::read_to_string(scenario.path(LOGS).join(&logs[0])).unwrap()
}

fn notification(scenario: &Scenario) -> String {
    let saved: Vec<_> = scenario
        .entries(LOGS)
        .into_iter()
        .filter(|name| name.ends_with(".notification.txt"))
        .collect();
    assert_eq!(saved.len(), 1, "{saved:?}");
    fs::read_to_string(scenario.path(LOGS).join(&saved[0])).unwrap()
}

/// Claude Code's agent sessions, without its sign-in checks.
fn claude_sessions(scenario: &Scenario) -> Vec<Value> {
    scenario
        .claude_calls()
        .into_iter()
        .filter(|call| {
            call["argv"]
                .as_array()
                .is_some_and(|argv| argv.iter().any(|arg| arg == "--output-format"))
        })
        .collect()
}

#[test]
fn a_quiet_sleeping_session_is_ended_with_its_tree_and_its_step_finishes_on_the_next_route() {
    let scenario = Scenario::new();
    scenario.user_config_is(&config("[harness]\nroutes = ['claude', 'codex']\n", 4));
    scenario.agent_does(&sleeps_on_claude(&scenario));

    let result = scenario.run_with_env(&[&scenario.issue_url(7)], SHORT_MINUTES);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(claude_sessions(&scenario).len(), 1, "{}", result.stderr);
    assert_eq!(scenario.codex_calls().len(), 1, "{}", result.stderr);
    let (shell, sleeper) = (pid(&scenario, "shell.pid"), pid(&scenario, "sleeper.pid"));
    assert!(!running(shell), "the session's shell {shell} survived");
    assert!(
        !running(sleeper),
        "the session's sleeping child {sleeper} survived"
    );
    let log = command_log(&scenario);
    let ended = log
        .lines()
        .find(|line| line.contains(ENDED))
        .unwrap_or_else(|| panic!("no ended line in {log}"));
    assert!(ended.contains("quiet; still alive: "), "{ended}");
    assert!(ended.contains(&format!("sleep (pid {sleeper})")), "{ended}");
    assert!(
        log.contains("routed after a Harness error on claude"),
        "{log}"
    );
    assert!(log.contains("discarded its uncommitted changes"), "{log}");
    let state = scenario.gh_state();
    assert_eq!(state["prs"].as_array().unwrap().len(), 1, "{state:#}");
    let notification = notification(&scenario);
    assert!(
        notification.contains("Sessions ended at the Silence limit:\n- "),
        "{notification}"
    );
    assert!(
        notification.contains(&format!("sleep (pid {sleeper})")),
        "{notification}"
    );
}

#[test]
fn a_pinned_session_ended_at_the_silence_limit_fails_the_command_with_recovery() {
    let scenario = Scenario::new();
    scenario.user_config_is(&config("", 4));
    scenario.agent_does(&sleeps_on_claude(&scenario));

    let result = scenario.run_with_env(&[&scenario.issue_url(7)], SHORT_MINUTES);

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(result.stderr.contains(ENDED), "{}", result.stderr);
    assert!(scenario.codex_calls().is_empty());
    let sleeper = pid(&scenario, "sleeper.pid");
    assert!(
        !running(sleeper),
        "the session's sleeping child {sleeper} survived"
    );
    assert!(
        result
            .stderr
            .contains("Recovery: thirdshift https://github.com/acme/widgets/issues/7"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_quiet_session_whose_processes_use_cpu_past_the_limit_is_not_ended() {
    let scenario = Scenario::new();
    scenario.user_config_is(&config("", 4));
    // Four busy children clear a CPU second in every two-second check even
    // with an eighth of a core each, for well past the eight-second limit.
    scenario.agent_does(&format!(
        "pids=\nfor _ in 1 2 3 4; do yes >/dev/null & pids=\"$pids $!\"; done\n\
         sleep 14\nkill $pids\nwait $pids 2>/dev/null || :\n{OPENS_PR}"
    ));

    let result = scenario.run_with_env(&[&scenario.issue_url(7)], SHORT_MINUTES);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let log = command_log(&scenario);
    assert!(!log.contains(ENDED), "{log}");
    assert!(log.contains("implement: still working: yes (pid "), "{log}");
}

#[test]
fn a_silence_limit_of_zero_ends_nothing() {
    let scenario = Scenario::new();
    scenario.user_config_is(&config("", 0));
    scenario.agent_does(&format!("sleep 11\n{OPENS_PR}"));

    let result = scenario.run_with_env(&[&scenario.issue_url(7)], SHORT_MINUTES);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(!command_log(&scenario).contains(ENDED));
    // The same quiet session is ended under an eight-second limit.
    let scenario = Scenario::new();
    scenario.user_config_is(&config("", 4));
    scenario.agent_does(&format!("sleep 11\n{OPENS_PR}"));
    let result = scenario.run_with_env(&[&scenario.issue_url(7)], SHORT_MINUTES);
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(command_log(&scenario).contains(ENDED));
}

/// What a hung process's name says stays in the Command log and the Run
/// notification: its agent chooses the name, so neither the Recovery comment
/// nor a Security run's pushed failure commit repeats it.
#[test]
fn a_security_session_ended_at_the_silence_limit_keeps_its_process_names_off_github() {
    let scenario = Scenario::new();
    scenario.user_config_is(&config(
        "[harness]\ndefault = 'codex'\n[security]\nharness = 'grok'\nroutes = ['agy']\n",
        4,
    ));
    scenario.issue_labelled(7, &["ready-for-agent"]);
    let marker = scenario.path("pocmarker");
    scenario.agent_does_for(
        7,
        &format!(
            r#"
if [ -n "${{FAKE_GROK_RESULT:-}}${{FAKE_AGY_RESULT:-}}" ]; then
    cp "$(command -v sleep)" '{marker}'
    '{marker}' 30 &
    wait
else
{OPENS_PR}
fi
"#,
            marker = marker.display()
        ),
    );

    let result = scenario.run_with_env(
        &[&scenario.issue_url(7), "security-review", "merge"],
        SHORT_MINUTES,
    );

    let published = format!(
        "{:?}\n{:?}",
        scenario.origin_log("issue-7").unwrap_or_default(),
        scenario.issue_comments(7)
    );
    assert!(!published.contains("pocmarker"), "{published}");
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("ended the session at the Silence limit after "),
        "{}",
        result.stderr
    );
    assert!(published.contains("thirdshift: failed"), "{published}");
    assert!(command_log(&scenario).contains("pocmarker (pid "));
}
