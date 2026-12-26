use super::*;

fn set_pr(release: &Release, field: &str, value: Value) {
    release.gh(&["fake", "pr", "release-0.2.0", field, &value.to_string()]);
}

fn simulate_fix_after_red_ci(release: &Release, script: &str) {
    release.ci_reports(RED);
    install_fix_script(release, script);
}

fn install_fix_script(release: &Release, script: &str) {
    let checks = if script.contains("gh fake checks") {
        String::new()
    } else {
        format!("gh fake checks \"$(git rev-parse HEAD)\" '{GREEN}'\n")
    };
    release.agent_runs(&format!(
        "set -e\n{script}\ngit fetch origin release-0.2.0\ngit reset --hard FETCH_HEAD\n{checks}"
    ));
}

fn fix_calls(release: &Release) -> Vec<String> {
    let directory = release
        .root()
        .join("home/.thirdshift/logs/JacobStephens2/thirdshift/commands/fix");
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(".command.json"))
        .map(|path| fs::read_to_string(path).unwrap())
        .collect()
}

fn run(release: &Release, args: &[&str], env: &[(&str, &str)]) -> Output {
    // The shared release bound covers binary startup, Git/GitHub reads, fake
    // Fix/summary/Experiment work, publication/merge and output collection on
    // a loaded runner; the guardian owns all fake Fix children too.
    release.run_with(args, "", env)
}

/// Prepare the exact reported pattern: a bump based on older main, followed
/// by a competing version change. Keep a real conflict-resolution merge ready
/// for the fake Fix command to push, with the requested version retained.
pub(super) fn conflicted_bump(release: &Release) -> (String, String) {
    let old = release.push_bump("0.2.0");
    release.open_bump_pr("0.2.0");
    let contributor = release.contributor();
    for file in ["Cargo.toml", "Cargo.lock"] {
        fs::write(contributor.join(file), with_version(file, "0.1.1")).unwrap();
    }
    git(
        &contributor,
        &["commit", "-q", "-a", "-m", "Competing version"],
    );
    git(&contributor, &["push", "-q", "origin", "HEAD:main"]);
    git(&contributor, &["checkout", "-q", "release-0.2.0"]);
    let conflict = isolated(&mut Command::new("git"))
        .current_dir(&contributor)
        .args(["merge", "--no-edit", "origin/main"])
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(1));
    assert!(stdout(&conflict).contains("CONFLICT"));
    for file in ["Cargo.toml", "Cargo.lock"] {
        fs::write(contributor.join(file), with_version(file, "0.2.0")).unwrap();
    }
    git(&contributor, &["add", "Cargo.toml", "Cargo.lock"]);
    git(
        &contributor,
        &["commit", "-q", "-m", "Resolve bump conflict"],
    );
    let repaired = git(&contributor, &["rev-parse", "HEAD"]);
    git(
        &contributor,
        &["push", "-q", "origin", "HEAD:prepared-repair"],
    );
    set_pr(release, "mergeable", json!("CONFLICTING"));
    (old, repaired)
}

fn adopt_script(repaired: &str) -> String {
    format!(
        r#"set -euo pipefail
git --git-dir="${{FAKE_GH_STATE%/*}}/origin.git" update-ref refs/heads/release-0.2.0 {repaired}
gh fake pr release-0.2.0 mergeable '"MERGEABLE"'
gh fake checks {repaired} '{GREEN}'
"#
    )
}

#[test]
fn a_conflict_without_workflows_runs_one_targeted_fix_and_releases_the_repaired_head() {
    let release = Release::new();
    fs::create_dir_all(release.root().join("home/.thirdshift")).unwrap();
    fs::write(
        release.root().join("home/.thirdshift/config.toml"),
        "[merge]\nalways = true\n[base]\nfix = true\n",
    )
    .unwrap();
    let (old, repaired) = conflicted_bump(&release);
    simulate_fix_after_red_ci(&release, &adopt_script(&repaired));

    let output = run(&release, &["0.2.0"], &[]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(release.origin_tag("v0.2.0"), Some(repaired.clone()));
    assert_ne!(repaired, old);
    assert_eq!(release.pr("release-0.2.0")["state"], "MERGED");
    assert_eq!(fix_calls(&release).len(), 1);
    assert!(stderr(&output).contains("--no-merge --no-base-fix"));
    assert!(
        release
            .pr_body("release-0.2.0")
            .contains("-version = \"0.1.1\"")
    );
}

#[test]
fn missing_workflows_expire_with_the_pr_head_and_recovery_command() {
    let release = Release::new();
    let head = release.push_bump("0.2.0");
    release.open_bump_pr("0.2.0");

    let output = run(&release, &["0.2.0"], &[("THIRDSHIFT_CI_GRACE_MS", "100")]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    for text in [
        "no release bump checks appeared",
        &head,
        "thirdshift release 0.2.0",
    ] {
        assert!(stderr(&output).contains(text), "{}", stderr(&output));
    }
    assert!(fix_calls(&release).is_empty());
    assert_eq!(release.origin_tag("v0.2.0"), None);
}

#[test]
fn pending_and_healthy_ci_never_start_a_fix_even_after_startup_grace() {
    for resume in [false, true] {
        let release = Release::new();
        if resume {
            release.push_bump("0.2.0");
            release.open_bump_pr("0.2.0");
        }
        release.ci_reports(GREEN);

        let output = run(&release, &["0.2.0"], &[("THIRDSHIFT_CI_GRACE_MS", "100")]);

        assert!(output.status.success(), "{}", stderr(&output));
        assert!(fix_calls(&release).is_empty());
    }
}

#[test]
fn a_failed_bump_check_starts_fix_before_waiting_for_another_check() {
    let release = Release::new();
    let (_, repaired) = conflicted_bump(&release);
    set_pr(&release, "mergeable", json!("MERGEABLE"));
    release.ci_reports(
        r#"[
        {"name":"test","conclusion":"failure"},
        {"name":"lint","conclusion":"success","pending_polls":1}
    ]"#,
    );
    install_fix_script(&release, &adopt_script(&repaired));

    let output = run(&release, &["0.2.0"], &[]);

    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert_eq!(fix_calls(&release).len(), 1);
    let (before_fix, _) = log.split_once("starting one targeted Fix run").expect(&log);
    assert!(
        !before_fix.contains("waiting for release bump pull-request checks"),
        "{log}"
    );
}

#[test]
fn completed_failing_ci_uses_the_same_fix_path() {
    let release = Release::new();
    let (_, repaired) = conflicted_bump(&release);
    set_pr(&release, "mergeable", json!("MERGEABLE"));
    simulate_fix_after_red_ci(&release, &adopt_script(&repaired));

    let output = run(&release, &["0.2.0"], &[]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(fix_calls(&release).len(), 1);
    assert!(stderr(&output).contains("starting one targeted Fix run"));
}

#[test]
fn failed_interrupted_or_ineffective_fixes_leave_no_tag_and_are_not_retried() {
    for script in ["exit 1", "exit 130", "exit 0"] {
        let release = Release::new();
        conflicted_bump(&release);
        simulate_fix_after_red_ci(&release, script);

        let output = run(&release, &["0.2.0"], &[]);

        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        assert_eq!(fix_calls(&release).len(), 1);
        assert_eq!(release.origin_tag("v0.2.0"), None);
        assert!(stderr(&output).contains("thirdshift fix"));
        assert!(stderr(&output).contains("targeted Fix run failed"));
    }
}

#[test]
fn a_published_draft_pr_explains_how_to_finish_merging_without_moving_the_tag() {
    let release = Release::new();
    let head = release.push_bump("0.2.0");
    release.open_bump_pr("0.2.0");
    release.origin(&["tag", "v0.2.0", &head]);
    set_pr(&release, "isDraft", json!(true));
    release.gh(&["fake", "fails", "pr merge"]);
    let refs = release.origin_refs();

    let output = run(&release, &["0.2.0"], &[]);

    let err = stderr(&output);
    assert!(!output.status.success(), "{err}");
    assert!(err.contains("draft"), "{err}");
    assert!(
        err.contains(&format!(
            "gh pr ready {}",
            release.pr("release-0.2.0")["url"].as_str().unwrap()
        )),
        "{err}"
    );
    assert_eq!(release.origin_refs(), refs);
    assert_eq!(release.pr("release-0.2.0")["state"], "OPEN");
    assert!(fix_calls(&release).is_empty());
}

#[test]
fn a_second_ci_failure_after_a_successful_fix_stops_without_another_fix() {
    let release = Release::new();
    let (_, repaired) = conflicted_bump(&release);
    simulate_fix_after_red_ci(&release, &adopt_script(&repaired).replace(GREEN, RED));

    let output = run(&release, &["0.2.0"], &[]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stderr(&output).contains("targeted Fix run failed"));
    assert_eq!(fix_calls(&release).len(), 1);
    assert_eq!(release.origin_tag("v0.2.0"), None);
}

#[test]
fn an_external_head_change_during_a_green_read_is_adopted_without_a_fix() {
    let release = Release::new();
    let (old, repaired) = conflicted_bump(&release);
    set_pr(&release, "mergeable", json!("MERGEABLE"));
    release.gh(&[
        "fake",
        "on-ci-read",
        "1",
        &format!(
            "{}\ngh fake checks {old} '{GREEN}'",
            adopt_script(&repaired)
        ),
    ]);

    let output = run(&release, &["0.2.0"], &[]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(release.origin_tag("v0.2.0"), Some(repaired));
    assert!(fix_calls(&release).is_empty());
}

#[test]
fn identity_mutations_after_fix_or_external_updates_refuse_publication() {
    for external in [false, true] {
        for (field, value) in [
            ("base", json!("elsewhere")),
            ("head", json!("elsewhere")),
            ("state", json!("CLOSED")),
            ("state", json!("MERGED")),
            ("url", json!("https://github.com/other/repo/pull/4")),
            ("isCrossRepository", json!(true)),
            ("isDraft", json!(true)),
        ] {
            let release = Release::new();
            release.push_bump("0.2.0");
            release.open_bump_pr("0.2.0");
            let mutation = format!("gh fake pr release-0.2.0 {field} '{value}'");
            if external {
                release.gh(&[
                    "fake",
                    "on-ci-read",
                    "1",
                    &format!("{mutation}\ngh fake checks \"$FAKE_CI_SHA\" '{GREEN}'"),
                ]);
            } else {
                set_pr(&release, "mergeable", json!("CONFLICTING"));
                simulate_fix_after_red_ci(&release, &mutation);
            }

            let output = run(&release, &["0.2.0"], &[]);

            assert_eq!(
                output.status.code(),
                Some(1),
                "{field}: {}",
                stderr(&output)
            );
            assert_eq!(release.origin_tag("v0.2.0"), None, "{field}");
            // A draft names the ready step instead of a changed identity.
            let refusal = if external && field == "url" {
                "release PR disappeared"
            } else if field == "state" && value == "MERGED" {
                "merge"
            } else if !external {
                "targeted Fix run failed"
            } else if field == "isDraft" {
                "is a draft"
            } else {
                "identity"
            };
            assert!(
                stderr(&output).contains(refusal),
                "{field}: {}",
                stderr(&output)
            );
            assert_eq!(fix_calls(&release).len(), usize::from(!external));
        }
    }
}

#[test]
fn non_bump_changes_after_fix_or_external_updates_refuse_publication() {
    for external in [false, true] {
        for change in [
            BumpChange::WrongVersion,
            BumpChange::AddedFile,
            BumpChange::AppendComment("Cargo.lock"),
            BumpChange::FileMode,
        ] {
            let release = Release::new();
            let old = release.push_bump("0.2.0");
            release.open_bump_pr("0.2.0");
            let changed = release.push_change_to_bump("0.2.0", change);
            release.origin(&["update-ref", "refs/heads/release-0.2.0", &old]);
            if external {
                release.gh(&[
                    "fake",
                    "on-ci-read",
                    "1",
                    &format!("{}\ngh fake checks {old} '{GREEN}'", adopt_script(&changed)),
                ]);
            } else {
                set_pr(&release, "mergeable", json!("CONFLICTING"));
                simulate_fix_after_red_ci(&release, &adopt_script(&changed));
            }

            let output = run(&release, &["0.2.0"], &[]);

            assert_eq!(
                output.status.code(),
                Some(1),
                "{change:?}: {}",
                stderr(&output)
            );
            assert_eq!(release.origin_tag("v0.2.0"), None);
            assert!(
                stderr(&output).contains("changes more than the exact version bump"),
                "{change:?}: {}",
                stderr(&output)
            );
        }
    }
}

#[test]
fn continued_external_head_churn_is_bounded_without_starting_fix_runs() {
    let release = Release::new();
    let old = release.push_bump("0.2.0");
    release.open_bump_pr("0.2.0");
    let contributor = release.contributor();
    git(&contributor, &["checkout", "-q", "release-0.2.0"]);
    let mut heads = vec![old.clone()];
    for _ in 0..7 {
        git(
            &contributor,
            &["commit", "-q", "--allow-empty", "-m", "Another head"],
        );
        heads.push(git(&contributor, &["rev-parse", "HEAD"]));
    }
    git(
        &contributor,
        &["push", "-q", "origin", "HEAD:prepared-churn"],
    );
    let mut script = format!("gh fake checks \"$FAKE_CI_SHA\" '{GREEN}'\ncase $FAKE_CI_SHA in\n");
    for pair in heads.windows(2) {
        script.push_str(&format!(
            "{}) git --git-dir=\"${{FAKE_GH_STATE%/*}}/origin.git\" update-ref refs/heads/release-0.2.0 {} ;;\n",
            pair[0], pair[1]
        ));
    }
    script.push_str("esac\n");
    release.gh(&["fake", "on-ci-read", "10", &script]);

    let output = run(&release, &["0.2.0"], &[]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stderr(&output).contains("release head keeps changing"));
    assert_eq!(release.origin_tag("v0.2.0"), None);
    assert!(fix_calls(&release).is_empty());
}

#[test]
fn a_resume_after_an_interrupted_fix_refreshes_release_notes() {
    let release = Release::new();
    let (_, repaired) = conflicted_bump(&release);
    set_pr(
        &release,
        "body",
        json!("Old release notes: version diff starts at 0.1.0"),
    );
    simulate_fix_after_red_ci(&release, &(adopt_script(&repaired) + "\nexit 130\n"));
    let interrupted = run(&release, &["0.2.0"], &[]);
    assert_eq!(
        interrupted.status.code(),
        Some(1),
        "{}",
        stderr(&interrupted)
    );
    assert_eq!(release.origin_tag("v0.2.0"), None);
    assert!(
        release
            .pr_body("release-0.2.0")
            .contains("-version = \"0.1.0\"")
    );

    release.gh(&["pr", "ready", "release-0.2.0"]);
    let resumed = run(&release, &["0.2.0"], &[]);
    assert!(resumed.status.success(), "{}", stderr(&resumed));
    assert_eq!(release.origin_tag("v0.2.0"), Some(repaired));
    assert!(
        release
            .pr_body("release-0.2.0")
            .contains("-version = \"0.1.1\""),
        "Published repaired content with stale release notes: {}",
        release.pr_body("release-0.2.0")
    );
}

#[test]
fn a_notes_marker_detects_an_external_repair_from_another_checkout() {
    let release = Release::new();
    let (old, repaired) = conflicted_bump(&release);
    let old_base = release.origin(&["rev-parse", &format!("{old}^")]);
    set_pr(
        &release,
        "body",
        json!(format!(
            "Old release notes\n<!-- release-content-base: {old_base} -->"
        )),
    );
    release.origin(&["update-ref", "refs/heads/release-0.2.0", &repaired]);
    set_pr(&release, "mergeable", json!("MERGEABLE"));
    release.ci_reports(GREEN);

    let output = run(&release, &["0.2.0"], &[]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(release.origin_tag("v0.2.0"), Some(repaired));
    assert!(fix_calls(&release).is_empty());
    assert!(
        release
            .pr_body("release-0.2.0")
            .contains("-version = \"0.1.1\"")
    );
}

#[test]
fn recovery_after_a_repaired_tag_resumes_between_branch_and_tag_pushes() {
    let release = Release::new();
    let (_, repaired) = conflicted_bump(&release);
    simulate_fix_after_red_ci(&release, &adopt_script(&repaired));
    release.release_workflow(failed_release());
    let failed = run(&release, &["0.2.0"], &[]);
    assert_release_failed(&release, &failed, &repaired);
    release.merge_pr("newer-content", "Recovery content", "");
    release.main_ci("completed", "success");
    release.ci_reports(RED);
    simulate_fix_after_red_ci(&release, "exit 1");
    let stopped = run(&release, &["0.2.0"], &[]);
    assert_eq!(stopped.status.code(), Some(1), "{}", stderr(&stopped));
    assert_eq!(release.origin_tag("v0.2.0"), Some(repaired));
    let head = release.pr_head("release-0.2.0");
    release.gh(&["fake", "checks", &head, GREEN]);
    release.gh(&["pr", "ready", "release-0.2.0"]);
    release.release_workflow(json!({}));
    let resumed = run(&release, &["0.2.0"], &[]);
    assert!(resumed.status.success(), "{}", stderr(&resumed));
    assert_eq!(release.origin_tag("v0.2.0"), Some(head));
}

/// A bump PR without a content-base marker, repaired to an exact bump of newer
/// main before the Release run resumes it, gets notes for that newer base.
#[test]
fn an_unmarked_legacy_pr_repaired_before_resume_refreshes_its_notes() {
    let release = Release::new();
    let (_, repaired) = conflicted_bump(&release);
    set_pr(
        &release,
        "body",
        json!("Legacy notes: version diff starts at 0.1.0"),
    );
    release.origin(&["update-ref", "refs/heads/release-0.2.0", &repaired]);
    set_pr(&release, "mergeable", json!("MERGEABLE"));
    release.ci_reports(GREEN);
    let output = run(&release, &["0.2.0"], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(release.origin_tag("v0.2.0"), Some(repaired));
    assert!(
        release
            .pr_body("release-0.2.0")
            .contains("-version = \"0.1.1\""),
        "Published repaired legacy content with stale release notes: {}",
        release.pr_body("release-0.2.0")
    );
}

#[test]
fn green_ci_with_mergeability_stuck_unknown_stops_instead_of_waiting_forever() {
    let release = Release::new();
    release.push_bump("0.2.0");
    release.open_bump_pr("0.2.0");
    set_pr(&release, "mergeable", json!("UNKNOWN"));
    release.ci_reports(GREEN);
    let output = run(&release, &["0.2.0"], &[("THIRDSHIFT_CI_GRACE_MS", "100")]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("did not report the green bump pull request mergeable"),
        "{}",
        stderr(&output)
    );
    assert!(fix_calls(&release).is_empty());
    assert_eq!(release.origin_tag("v0.2.0"), None);
}

#[test]
fn a_pr_closed_during_ci_does_not_recommend_a_fix_run() {
    let release = Release::new();
    release.push_bump("0.2.0");
    release.open_bump_pr("0.2.0");
    release.gh(&[
        "fake",
        "on-ci-read",
        "1",
        "gh fake pr release-0.2.0 state '\"CLOSED\"'",
    ]);
    let output = run(&release, &["0.2.0"], &[]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        !stderr(&output).contains("left open"),
        "{}",
        stderr(&output)
    );
    assert!(
        !stderr(&output).contains("thirdshift fix"),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("thirdshift release 0.2.0"),
        "{}",
        stderr(&output)
    );
    assert_eq!(release.origin_tag("v0.2.0"), None);
}

/// A real Fix run drafts the PR when it fails or is interrupted. The rerun
/// names that blocker and resumes once the PR is marked ready.
#[test]
fn a_rerun_after_an_interrupted_fix_that_drafted_the_pr_names_the_ready_step() {
    let release = Release::new();
    let (_, repaired) = conflicted_bump(&release);
    simulate_fix_after_red_ci(
        &release,
        &(adopt_script(&repaired) + "\ngh fake pr release-0.2.0 isDraft true\nexit 130\n"),
    );
    let interrupted = run(&release, &["0.2.0"], &[]);
    assert_eq!(
        interrupted.status.code(),
        Some(1),
        "{}",
        stderr(&interrupted)
    );

    let resumed = run(&release, &["0.2.0"], &[]);
    let err = stderr(&resumed);
    assert_eq!(resumed.status.code(), Some(1), "{err}");
    assert!(err.contains("is a draft"), "{err}");
    assert!(err.contains("gh pr ready https://"), "{err}");
    assert_eq!(release.origin_tag("v0.2.0"), None);
    release.gh(&["pr", "ready", "release-0.2.0"]);
    let ready = run(&release, &["0.2.0"], &[]);
    assert!(ready.status.success(), "{}", stderr(&ready));
    assert_eq!(release.origin_tag("v0.2.0"), Some(repaired));
}
