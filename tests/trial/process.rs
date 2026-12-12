use super::*;

#[test]
fn trial_admission_reuses_an_installed_process_that_names_itself() {
    use std::io::Write;

    for explicit_path in [false, true] {
        let scenario = Scenario::new();
        let path = scenario.path("home/.thirdshift/processes/repeatable.toml");
        let aliased_path = scenario.path("home/.thirdshift/processes/../processes/repeatable.toml");
        let selector = if explicit_path {
            aliased_path.to_str().unwrap()
        } else {
            "repeatable"
        };
        let request = admission_request(&scenario, selector);
        make_admission_fifo(&path);

        let trial = scenario.start(&["--trial", request.to_str().unwrap()], &[]);
        let mut writer = wait_for_admission_read(&path);
        // The Trial is already reading the open file. A second open would fail.
        fs::remove_file(&path).unwrap();
        writer
            .write_all(definition_with_child("repeatable").as_bytes())
            .unwrap();
        drop(writer);

        let result = trial.finish();
        assert_ne!(result.code, Some(0), "{}", result.stderr);
        assert!(
            result
                .stderr
                .contains("Trial repository path must be absolute"),
            "{selector}: {}",
            result.stderr
        );
        assert!(result.stdout.is_empty(), "{}", result.stdout);
        assert!(!scenario.path("trial-output").exists());
    }
}

#[test]
fn trial_admission_validates_a_distinct_child_after_the_source_symlink_moves() {
    use std::io::Write;
    use std::os::unix::fs::symlink;

    let scenario = Scenario::new();
    let fifo = scenario.path("original");
    make_admission_fifo(&fifo);
    let source = scenario.path("selected.toml");
    symlink(&fifo, &source).unwrap();
    let child = scenario.path("home/.thirdshift/processes/followup.toml");
    fs::create_dir_all(child.parent().unwrap()).unwrap();
    fs::write(&child, "version = [\n").unwrap();
    let request = admission_request(&scenario, source.to_str().unwrap());

    let trial = scenario.start(&["--trial", request.to_str().unwrap()], &[]);
    let mut writer = wait_for_admission_read(&fifo);
    let replacement = scenario.path("replacement-link");
    symlink(&child, &replacement).unwrap();
    fs::rename(&replacement, &source).unwrap();
    writer
        .write_all(definition_with_child("followup").as_bytes())
        .unwrap();
    drop(writer);

    let result = trial.finish();
    assert_ne!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains(&format!("{}:", child.display()))
            && result.stderr.contains("syntax"),
        "{}",
        result.stderr
    );
    assert!(result.stdout.is_empty(), "{}", result.stdout);
    assert!(!scenario.path("trial-output").exists());
}

fn admission_request(scenario: &Scenario, process: &str) -> PathBuf {
    let request = request(scenario);
    let mut document: Value = serde_json::from_slice(&fs::read(&request).unwrap()).unwrap();
    document["session_kind"] = json!("process");
    document["process"] = json!(process);
    // Stop as soon as admission succeeds, before creating any Trial output.
    document["repository"] = json!("relative");
    fs::write(&request, serde_json::to_vec(&document).unwrap()).unwrap();
    request
}

fn make_admission_fifo(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

fn wait_for_admission_read(path: &Path) -> fs::File {
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + support::WAIT_BOUND;
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            Ok(writer) => return writer,
            Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                assert!(Instant::now() < deadline, "Trial never read the Process");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("could not open Process fixture: {error}"),
        }
    }
}

fn definition_with_child(process: &str) -> String {
    format!(
        r#"version = 1
description = "Local prefix plus follow-up dispatch"
[worktrees.ticket]
kind = "issue-branch"
[worktrees.followup]
kind = "throwaway"
[[steps]]
name = "local"
command = "printf local"
worktree = "ticket"
[[steps]]
name = "publish"
catalogue = "delivery"
worktree = "ticket"
[[steps]]
name = "prepare-followup"
skill = "to-spec"
worktree = "followup"
[[steps]]
name = "dispatch"
catalogue = "run-published-issue"
process = "{process}"
worktree = "followup"
"#
    )
}

#[test]
fn built_in_ticket_steps_run_locally_without_publication() {
    let scenario = Scenario::new();
    let request = prepare_local_process(&scenario);
    scenario.agent_does_in_session(
        1,
        r#"
test "$(cat .thirdshift-issue.md)" = '# Fixture Spec

Review the fixture change.'
echo implemented > feature.txt
git add feature.txt
git commit -q -m 'Implement local Ticket'
echo tampered > .thirdshift-issue.md
"#,
    );
    scenario.agent_does_in_session(2, r#"
test "$(cat .thirdshift-issue.md)" = '# Fixture Spec

Review the fixture change.'
test "$(git diff main...HEAD -- feature.txt)" != ''
report=$(printf '%s' "$FAKE_CLAUDE_PROMPT" | sed -n 's/^Private report file: `\(.*\)`\.$/\1/p')
test -n "$report"
printf '[]\n' > "$report"
printf '%s\n' 'Security review: {"unaddressed_count":0,"findings":[],"pre_existing_count":0}' > "$FAKE_CLAUDE_FINAL_MESSAGE"
"#);

    let result = run_trial(&scenario, &request, &[]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let output: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(
        output["outcome"], "delivered",
        "{output}\n{}",
        result.stderr
    );
    let calls = trial_calls(&scenario, "claude-calls.json");
    assert_eq!(calls.len(), 2, "{}", result.stderr);
    for call in &calls {
        let prompt = call["prompt"].as_str().unwrap();
        assert!(prompt.contains("There is no pull request"), "{prompt}");
        assert!(!prompt.contains("Push branch"), "{prompt}");
        assert!(
            !prompt.contains("Update this branch's pull request"),
            "{prompt}"
        );
    }
    assert!(calls[1]["prompt"].as_str().unwrap().contains("git diff"));
    assert!(scenario.gh_calls().is_empty(), "{:?}", scenario.gh_calls());
    assert_eq!(scenario.gh_state()["prs"], json!([]));
    assert!(!scenario.path("home/.thirdshift/logs").exists());
    assert_eq!(
        scenario.launch_git(&["log", "-1", "--format=%s"]),
        "Implement local Ticket\n"
    );
    assert!(scenario.origin_file("issue-7", "feature.txt").is_none());
    assert!(
        result
            .stderr
            .contains("stopped before publishing Step delivery"),
        "{}",
        result.stderr
    );
}

fn prepare_local_process(scenario: &Scenario) -> PathBuf {
    scenario.launch_git(&[
        "remote",
        "set-url",
        "origin",
        scenario.origin_dir().to_str().unwrap(),
    ]);
    scenario.launch_git(&["checkout", "-b", "issue-7"]);
    // The Trial's fresh home does not carry the host's Git identity.
    scenario.launch_git(&["config", "user.name", "Eval"]);
    scenario.launch_git(&["config", "user.email", "eval@example.invalid"]);
    let request = request(scenario);
    let mut document: Value = serde_json::from_slice(&fs::read(&request).unwrap()).unwrap();
    document["session_kind"] = json!("process");
    document["inputs"]["pr_url"] = json!("");
    fs::write(&request, serde_json::to_vec(&document).unwrap()).unwrap();
    request
}

fn security_review_succeeds() -> &'static str {
    r#"
test "$(cat .thirdshift-issue.md)" = '# Fixture Spec

Review the fixture change.'
report=$(printf '%s' "$FAKE_CLAUDE_PROMPT" | sed -n 's/^Private report file: `\(.*\)`\.$/\1/p')
test -n "$report"
printf '[]\n' > "$report"
printf '%s\n' 'Security review: {"unaddressed_count":0,"findings":[],"pre_existing_count":0}' > "$FAKE_CLAUDE_FINAL_MESSAGE"
"#
}

#[test]
fn custom_process_sessions_and_commands_use_the_frozen_fresh_home_in_the_sandbox() {
    if !bwrap_present() {
        println!("SKIPPED (Custom process fresh home): bwrap is not on PATH");
        return;
    }
    let scenario = Scenario::new();
    let request = prepare_local_process(&scenario);
    let home = scenario.path("frozen-home");
    let skill = home.join(".thirdshift/skills/fixture");
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "Frozen instructions\n").unwrap();
    let process = home.join(".thirdshift/processes/frozen.toml");
    fs::create_dir_all(process.parent().unwrap()).unwrap();
    fs::write(&process, r#"version = 1
description = "Frozen Custom process"
[worktrees.ticket]
kind = "issue-branch"
[[steps]]
name = "custom"
skill = "fixture"
worktree = "ticket"
[[steps]]
name = "command"
command = 'test -f "$HOME/.thirdshift/processes/frozen.toml" && test "$THIRDSHIFT_ISSUE_URL" = "https://github.com/acme/widgets/issues/7" && test -n "$THIRDSHIFT_STEP_RESULT" && echo command-complete'
worktree = "ticket"
[[steps]]
name = "delivery"
catalogue = "delivery"
worktree = "ticket"
"#).unwrap();
    let mut document: Value = serde_json::from_slice(&fs::read(&request).unwrap()).unwrap();
    document["process"] = json!(process);
    fs::write(&request, serde_json::to_vec(&document).unwrap()).unwrap();
    scenario.agent_does(
        r#"
test "$(cat .claude/skills/fixture/SKILL.md)" = 'Frozen instructions'
test -f "$HOME/.thirdshift/processes/frozen.toml"
echo implemented > feature.txt
git add feature.txt
git commit -q -m 'Custom implementation'
printf 'Complete.\n' > "$FAKE_CLAUDE_FINAL_MESSAGE"
"#,
    );
    let result = run_trial(
        &scenario,
        &request,
        &[("THIRDSHIFT_TRIAL_HOME", home.to_str().unwrap())],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let output: Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(
        output["outcome"], "delivered",
        "{output}\n{}",
        result.stderr
    );
    assert_eq!(output["steps"].as_array().unwrap().len(), 2);
    assert_eq!(
        fs::read_to_string(scenario.path("trial-output/steps/command.txt")).unwrap(),
        "command-complete\n"
    );
    assert!(scenario.gh_calls().is_empty());
}

#[test]
fn custom_throwaway_steps_receive_the_issue_and_keep_git_access_on_another_harness() {
    for sandbox in [false, true] {
        if sandbox && !bwrap_present() {
            println!("SKIPPED (throwaway Custom process sandbox): bwrap is not on PATH");
            continue;
        }
        let scenario = Scenario::new();
        let request = prepare_local_process(&scenario);
        let skill = scenario.path("home/.thirdshift/skills/fixture");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "Read the issue and inspect Git.\n").unwrap();
        let process = scenario.path("throwaway.toml");
        fs::write(
            &process,
            r#"version = 1
description = "Inspect a Ticket on another Harness"
[worktrees.ticket]
kind = "issue-branch"
[worktrees.inspect]
kind = "throwaway"
[[steps]]
name = "inspect"
skill = "fixture"
worktree = "inspect"
harness = "codex"
[[steps]]
name = "edit"
command = "echo complete"
worktree = "ticket"
[[steps]]
name = "delivery"
catalogue = "delivery"
worktree = "ticket"
"#,
        )
        .unwrap();
        let codex = scenario.path("bin/codex");
        fs::remove_file(&codex).unwrap();
        support::write_executable(
            &codex,
            r#"#!/bin/sh
printf '%s\n' '{"type":"thread.started","thread_id":"fixture"}' '{"type":"turn.started"}'
test -f .thirdshift-issue.md || exit 55
git rev-parse --show-toplevel >&2 || exit 56
printf '%s\n' '{"type":"item.completed","item":{"id":"done","type":"agent_message","text":"Complete."}}' '{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}'
"#,
        );
        let mut document: Value = serde_json::from_slice(&fs::read(&request).unwrap()).unwrap();
        document["process"] = json!(process);
        fs::write(&request, serde_json::to_vec(&document).unwrap()).unwrap();
        let result = scenario.run_with_env(
            &["--trial", request.to_str().unwrap()],
            &[(
                "THIRDSHIFT_TRIAL_NO_SANDBOX",
                if sandbox { "" } else { "1" },
            )],
        );
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        let output: Value = serde_json::from_str(&result.stdout).unwrap();
        assert_eq!(
            output["outcome"], "delivered",
            "sandbox={sandbox}: {output}\n{}",
            result.stderr
        );
        assert_eq!(output["steps"][0]["name"], "inspect");
        assert!(scenario.gh_calls().is_empty());
    }
}

#[test]
fn local_issue_restore_does_not_follow_a_symlink_outside_the_repository() {
    let scenario = Scenario::new();
    let request = prepare_local_process(&scenario);
    let sentinel = scenario.path("outside-sentinel");
    fs::write(&sentinel, "KEEP\n").unwrap();
    let sentinel = sentinel.display().to_string();
    scenario.agent_does_in_session(
        1,
        &format!(
            r#"
rm -f .thirdshift-issue.md
ln -s '{sentinel}' .thirdshift-issue.md
echo implemented > feature.txt
git add feature.txt
git commit -q -m 'Implement local Ticket'
"#
        ),
    );
    scenario.agent_does_in_session(2, security_review_succeeds());

    let result = run_trial(&scenario, &request, &[]);

    assert_eq!(
        fs::read_to_string(scenario.path("outside-sentinel")).unwrap(),
        "KEEP\n",
        "issue restore wrote through the session's symlink\n{}",
        result.stderr
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let issue = scenario.launch_dir().join(".thirdshift-issue.md");
    assert!(
        fs::symlink_metadata(&issue).unwrap().file_type().is_file(),
        "issue file stayed a symlink"
    );
    assert_eq!(
        fs::read_to_string(issue).unwrap(),
        "# Fixture Spec\n\nReview the fixture change.\n"
    );
}

#[test]
fn local_security_review_pins_the_base_commit_sampled_before_sessions() {
    let scenario = Scenario::new();
    let request = prepare_local_process(&scenario);
    let base = scenario
        .launch_git(&["rev-parse", "HEAD"])
        .trim()
        .to_string();
    scenario.agent_does_in_session(
        1,
        r#"
echo implemented > feature.txt
git add feature.txt
git commit -q -m 'Implement local Ticket'
git update-ref refs/heads/main HEAD
"#,
    );
    scenario.agent_does_in_session(2, security_review_succeeds());

    let result = run_trial(&scenario, &request, &[]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let calls = trial_calls(&scenario, "claude-calls.json");
    assert_eq!(calls.len(), 2, "{}", result.stderr);
    let prompt = calls[1]["prompt"].as_str().unwrap();
    let head = scenario
        .launch_git(&["rev-parse", "HEAD"])
        .trim()
        .to_string();
    assert_ne!(base, head);
    assert!(
        prompt.contains(&format!("git diff {base}...HEAD")),
        "security review did not pin the pre-session base {base}; head is {head}\n{prompt}"
    );
    assert!(
        !prompt.contains(&format!("Merge base commit: `{head}`")),
        "security review used the moved base ref {head}\n{prompt}"
    );
}
