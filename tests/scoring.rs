//! Scoring runs through the whole binary, with GitHub at the executable seam.
mod support;

use chrono::{DateTime, Utc};
use serde_json::Value;
use support::Scenario;

const LOGS: &str = "home/.thirdshift/logs/JacobStephens2/thirdshift/commands/scoring";
const CALIBRATION_CHECKPOINT: &str = "home/.thirdshift/evals/scoring/.calibration";

#[path = "scoring/grading.rs"]
mod grading;

#[path = "scoring/calibration.rs"]
mod calibration;

#[test]
fn a_security_fix_issue_named_by_a_noncanonical_branch_stays_out_of_the_sample() {
    let scenario = scenario();
    scenario.issue_is(8, "CLOSED");
    scenario.issue_labelled(8, &["security-fix"]);
    let mut candidate = pr(1, "acme/widgets", "codex", "model", false);
    candidate["headRefName"] = "issue-8-branch-typo".into();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([candidate]);
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        saved_weeks(&scenario)[0]["sample"],
        serde_json::json!([]),
        "work whose branch names a security-fix issue must stay out of the sample"
    );
}

#[test]
fn a_base_fix_without_an_issue_does_not_stop_scoring_the_sample() {
    let scenario = scenario();
    let mut base_fix = pr(2312, "acme/widgets", "codex", "model", false);
    base_fix["title"] = "Fix CI on main: console-test".into();
    base_fix["headRefName"] = "fix-main-3c6e094".into();
    base_fix["body"] = "Built with codex · model · high <!-- thirdshift:built-with -->\n".into();
    base_fix["closingIssuesReferences"]["nodes"] = serde_json::json!([]);
    let mut ticket = pr(1, "acme/widgets", "codex", "model", false);
    ticket["headRefName"] = "issue-7".into();
    ticket["closingIssuesReferences"]["nodes"] = serde_json::json!([]);
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([base_fix, ticket]);
    scenario.write_gh_state(&state);

    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        scenario
            .gh_calls_of("api", "graphql")
            .iter()
            .filter(|call| call
                .iter()
                .any(|arg| arg.starts_with("query=query ScoringPacket(")))
            .count(),
        1,
        "the issue-less pull request must leave the draw before packet construction"
    );
    let week = saved_weeks(&scenario).remove(0);
    let sample = week["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 1);
    assert_eq!(sample[0]["number"], 1);
    assert_eq!(
        sample[0]["assessment"]["scores"].as_array().unwrap().len(),
        5
    );
}

#[test]
fn a_noncanonical_issue_branch_does_not_supply_an_originating_issue() {
    let scenario = scenario();
    scenario.issue_labelled(7, &[]);
    let mut candidate = pr(1, "acme/widgets", "codex", "model", false);
    candidate["headRefName"] = "issue-7-branch-typo".into();
    candidate["body"] = "Built with codex · model · high <!-- thirdshift:built-with -->\n".into();
    candidate["closingIssuesReferences"]["nodes"] = serde_json::json!([]);
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([candidate]);
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(saved_weeks(&scenario)[0]["sample"], serde_json::json!([]));
}

#[test]
fn a_missing_branch_issue_does_not_stop_scoring_the_sample() {
    let scenario = scenario();
    let mut orphan = pr(1, "acme/widgets", "codex", "model", false);
    orphan["headRefName"] = "issue-999".into();
    orphan["closingIssuesReferences"]["nodes"] = serde_json::json!([]);
    let mut state = scenario.gh_state();
    state["scoring_prs"] =
        serde_json::json!([orphan, pr(2, "acme/widgets", "codex", "model", false)]);
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("skipping Scoring candidate https://github.com/acme/widgets/pull/1"),
        "{}",
        run.stderr
    );
    let week = saved_weeks(&scenario).remove(0);
    let kept = week["sample"].as_array().unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["number"], 2);
    assert!(kept[0]["assessment"].is_object());
}

#[test]
fn a_branch_without_an_issue_in_an_issues_disabled_repo_does_not_stop_scoring() {
    let scenario = scenario();
    let mut orphan = pr(1, "acme/widgets", "codex", "model", false);
    orphan["headRefName"] = "issue-999".into();
    orphan["closingIssuesReferences"]["nodes"] = serde_json::json!([]);
    let mut state = scenario.gh_state();
    state["scoring_prs"] =
        serde_json::json!([orphan, pr(2, "acme/widgets", "codex", "model", false)]);
    scenario.write_gh_state(&state);

    let gh = scenario.path("bin/gh");
    let delegate = scenario.path("delegate/gh");
    std::fs::create_dir_all(delegate.parent().unwrap()).unwrap();
    std::fs::rename(&gh, &delegate).unwrap();
    support::write_executable(
        &gh,
        r#"#!/bin/sh
if [ "$1 $2 $3" = 'issue view 999' ]; then
    printf '%s\n' "the 'acme/widgets' repository has disabled issues" >&2
    exit 1
fi
exec "$SCORING_GH_DELEGATE" "$@"
"#,
    );
    let run = scenario.run_with_env(
        &["score"],
        &[("SCORING_GH_DELEGATE", delegate.to_str().unwrap())],
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let week = saved_weeks(&scenario).remove(0);
    let sample = week["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 1);
    assert_eq!(sample[0]["number"], 2);
    assert!(sample[0]["assessment"].is_object());
}

#[test]
fn a_branch_number_that_belongs_to_a_pull_request_is_excluded_before_the_draw() {
    use std::os::unix::fs::PermissionsExt;

    let scenario = scenario();
    let mut orphan = pr(1, "acme/widgets", "codex", "model", false);
    orphan["headRefName"] = "issue-1".into();
    orphan["body"] = "Built with codex · model · high <!-- thirdshift:built-with -->\n".into();
    orphan["closingIssuesReferences"]["nodes"] = serde_json::json!([]);
    let mut state = scenario.gh_state();
    state["scoring_prs"] =
        serde_json::json!([orphan, pr(2, "acme/widgets", "codex", "model", false)]);
    scenario.write_gh_state(&state);

    let gh = scenario.path("bin/gh");
    std::fs::create_dir(scenario.path("bin/original")).unwrap();
    std::fs::rename(&gh, scenario.path("bin/original/gh")).unwrap();
    std::fs::write(&gh, r#"#!/bin/sh
if [ "$1" = issue ] && [ "$2" = view ] && [ "$3" = 1 ]; then
    case "$7" in
        *url*) printf '%s\n' '{"labels":[],"url":"https://github.com/acme/widgets/pull/1"}' ;;
        *) printf '%s\n' '{"labels":[]}' ;;
    esac
    exit 0
fi
if [ "$1" = api ] && [ "$2" = graphql ]; then
    case "$*" in
        *'query=query ScoringBody('*'number=1'*)
            printf '%s\n' 'GraphQL: Could not resolve to an Issue with the number of 1. (repository.issue)' >&2
            exit 1 ;;
    esac
fi
exec "$(dirname "$0")/original/gh" "$@"
"#).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        scenario
            .gh_calls_of("api", "graphql")
            .iter()
            .filter(|call| call
                .iter()
                .any(|arg| arg.starts_with("query=query ScoringPacket(")))
            .count(),
        1,
        "{}",
        run.stderr
    );
    assert_eq!(saved_weeks(&scenario)[0]["sample"][0]["number"], 2);
}

#[test]
fn an_issue_shaped_branch_requires_an_actual_issue() {
    for lookup in ["disabled", "pull-request"] {
        let scenario = scenario();
        let mut orphan = pr(1, "acme/widgets", "codex", "model", false);
        orphan["headRefName"] = "issue-999".into();
        orphan["closingIssuesReferences"]["nodes"] = serde_json::json!([]);
        let mut state = scenario.gh_state();
        state["scoring_prs"] =
            serde_json::json!([orphan, pr(2, "acme/widgets", "codex", "model", false)]);
        scenario.write_gh_state(&state);

        let gh = scenario.path("bin/gh");
        let delegate = scenario.path("delegate/gh");
        std::fs::create_dir_all(delegate.parent().unwrap()).unwrap();
        std::fs::rename(&gh, &delegate).unwrap();
        support::write_executable(
            &gh,
            r#"#!/bin/sh
if [ "$1 $2 $3" = 'issue view 999' ]; then
    if [ "$SCORING_LOOKUP" = disabled ]; then
        printf '%s\n' "the 'acme/widgets' repository has disabled issues" >&2
        exit 1
    fi
    printf '%s\n' '{"labels":[]}'
    exit 0
fi
exec "$SCORING_GH_DELEGATE" "$@"
"#,
        );
        let run = scenario.run_with_env(
            &["score"],
            &[
                ("SCORING_GH_DELEGATE", delegate.to_str().unwrap()),
                ("SCORING_LOOKUP", lookup),
            ],
        );
        assert_eq!(run.code, Some(0), "{lookup}: {}", run.stderr);
        let week = saved_weeks(&scenario).remove(0);
        let sample = week["sample"].as_array().unwrap();
        assert_eq!(sample.len(), 1, "{lookup}: {sample:?}");
        assert_eq!(sample[0]["number"], 2);
        assert!(sample[0]["assessment"].is_object());
    }
}

#[test]
fn packets_read_actions_jobs_when_check_runs_are_forbidden() {
    let scenario = scenario();
    let head = scenario
        .origin_git(&["rev-parse", "main"])
        .trim()
        .to_string();
    let mut candidate = pr(1, "acme/widgets", "codex", "model", false);
    candidate["headRefOid"] = head.clone().into();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([candidate]);
    state["failing"] = serde_json::json!(["api --paginate --jq .check_runs[]"]);
    state["failing_stderr"] =
        "gh: Resource not accessible by personal access token (HTTP 403)".into();
    state["runs"] = serde_json::json!([
        {"id":900,"databaseId":900,"workflow_id":10,"headSha":head,
         "created_at":"2026-10-19T12:00:00Z"},
        {"id":901,"databaseId":901,"workflow_id":10,"headSha":head,
         "created_at":"2026-10-19T12:01:00Z","status":"completed","conclusion":"success",
         "jobs":[{"id":42,"name":"test","status":"completed","conclusion":"success",
                  "html_url":"https://github.com/acme/widgets/actions/runs/901/job/42"}]}
    ]);
    state["statuses"] = serde_json::json!({head:[{"context":"deploy","state":"success"}]});
    scenario.write_gh_state(&state);
    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let week = weeks(&scenario).remove(0);
    let packet: Value = serde_json::from_slice(
        &std::fs::read(
            scenario
                .path("home/.thirdshift/evals/scoring")
                .join(week["packets"].as_str().unwrap())
                .join("0/packet.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        packet["ci"],
        serde_json::json!([
            {"name":"test","conclusion":"success"},
            {"name":"deploy","conclusion":"success"}
        ])
    );
}

#[test]
fn packet_diff_preserves_trailing_whitespace_in_the_last_changed_line() {
    let scenario = scenario();
    scenario.origin_has_commit(
        "main",
        "trailing.txt",
        "keep trailing spaces  \n",
        "Whitespace fixture",
    );
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([pr(1, "acme/widgets", "codex", "model", false)]);
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let week = weeks(&scenario).remove(0);
    let packet: Value = serde_json::from_slice(
        &std::fs::read(
            scenario
                .path("home/.thirdshift/evals/scoring")
                .join(week["packets"].as_str().unwrap())
                .join("0/packet.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let diff = packet["diff"].as_str().unwrap();
    assert!(diff.ends_with("+keep trailing spaces  \n"), "{diff:?}");
}

#[test]
fn packet_blinding_preserves_binary_files_with_valid_utf8_bytes() {
    let scenario = scenario();
    let binary = b"\0binary header\nBuilt with fixture\nbinary tail\0";
    assert!(std::str::from_utf8(binary).is_ok());
    std::fs::write(scenario.launch_dir().join("binary"), binary).unwrap();
    scenario.launch_git(&["add", "binary"]);
    scenario.launch_git(&["commit", "-m", "Binary fixture"]);
    scenario.launch_git(&["push", "origin", "main"]);
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([pr(1, "acme/widgets", "codex", "model", false)]);
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let week = weeks(&scenario).remove(0);
    let repository = scenario
        .path("home/.thirdshift/evals/scoring")
        .join(week["packets"].as_str().unwrap())
        .join("0/repository");
    assert_eq!(
        std::fs::read(repository.join("binary")).unwrap(),
        binary,
        "blinding rewrote a binary repository blob"
    );
}

#[test]
fn packet_diff_includes_every_commit_in_a_rebased_pull_request() {
    let scenario = scenario();
    scenario.origin_has_commit("main", "first.txt", "first PR change\n", "First PR commit");
    scenario.origin_has_commit(
        "main",
        "second.txt",
        "second PR change\n",
        "Second PR commit",
    );
    let merged = scenario
        .origin_git(&["rev-parse", "main"])
        .trim()
        .to_string();
    let mut candidate = pr(1, "acme/widgets", "codex", "model", false);
    // A two-commit rebase merge points mergeCommit at the second commit.
    candidate["mergeCommit"] = serde_json::json!({"oid": merged});
    candidate["headRefOid"] = merged.clone().into();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([candidate]);
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let week = weeks(&scenario).remove(0);
    let packet_dir = scenario
        .path("home/.thirdshift/evals/scoring")
        .join(week["packets"].as_str().unwrap())
        .join("0");
    let packet: Value =
        serde_json::from_slice(&std::fs::read(packet_dir.join("packet.json")).unwrap()).unwrap();
    assert_eq!(
        std::fs::read_to_string(packet_dir.join("repository/first.txt")).unwrap(),
        "first PR change\n"
    );
    let diff = packet["diff"].as_str().unwrap();
    assert!(diff.contains("+second PR change"), "{diff}");
    assert!(
        diff.contains("+first PR change"),
        "first PR commit missing from merged diff: {diff}"
    );
}

#[test]
fn packet_repository_removes_attribution_for_every_harness() {
    for harness in ["claude", "codex"] {
        let scenario = scenario();
        scenario.origin_has_commit(
            "main",
            "feature.txt",
            &format!("implemented work\nBuilt with {harness} · model · high <!-- thirdshift:built-with -->\nGenerated with Claude Code\n"),
            "Feature",
        );
        let mut state = scenario.gh_state();
        state["scoring_prs"] = serde_json::json!([pr(1, "acme/widgets", harness, "model", false)]);
        scenario.write_gh_state(&state);
        let run = scenario.run(&["score"]);
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        let week = weeks(&scenario).remove(0);
        let packet_dir = scenario
            .path("home/.thirdshift/evals/scoring")
            .join(week["packets"].as_str().unwrap())
            .join("0");
        let source = std::fs::read_to_string(packet_dir.join("repository/feature.txt")).unwrap();
        assert!(source.contains("implemented work"));
        for forbidden in [
            "Built with",
            "thirdshift:built-with",
            "Generated with Claude Code",
        ] {
            assert!(
                !source.contains(forbidden),
                "{harness} packet repository leaked {forbidden}: {source}"
            );
        }
    }
}

#[test]
fn packet_blinding_preserves_source_binary_files_and_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let scenario = scenario();
    let source = "const MARKER: &str = \"<!-- thirdshift:built-with -->\";\nconst FOOTER: &str = \"Generated with Claude Code\";\n";
    scenario.commit_locally("source.rs", source, "Source containing attribution syntax");
    let binary = b"\xff\0Built with test\n";
    std::fs::write(scenario.launch_dir().join("binary"), binary).unwrap();
    std::fs::write(scenario.path("outside.txt"), "Built with outside\n").unwrap();
    std::os::unix::fs::symlink(
        scenario.path("outside.txt"),
        scenario.launch_dir().join("link"),
    )
    .unwrap();
    std::fs::write(
        scenario.launch_dir().join("executable"),
        "#!/bin/sh\n# keep me\n",
    )
    .unwrap();
    std::fs::set_permissions(
        scenario.launch_dir().join("executable"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    scenario.launch_git(&["add", "."]);
    scenario.launch_git(&["commit", "-m", "Repository file kinds"]);
    scenario.launch_git(&["push", "origin", "main"]);
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([pr(1, "acme/widgets", "codex", "model", false)]);
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let week = weeks(&scenario).remove(0);
    let repository = scenario
        .path("home/.thirdshift/evals/scoring")
        .join(week["packets"].as_str().unwrap())
        .join("0/repository");
    assert_eq!(
        std::fs::read_to_string(repository.join("source.rs")).unwrap(),
        source
    );
    assert_eq!(std::fs::read(repository.join("binary")).unwrap(), binary);
    assert_eq!(
        std::fs::read_link(repository.join("link")).unwrap(),
        scenario.path("outside.txt")
    );
    assert_eq!(
        std::fs::read_to_string(scenario.path("outside.txt")).unwrap(),
        "Built with outside\n"
    );
    assert_eq!(
        std::fs::metadata(repository.join("executable"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0o111
    );
}

#[test]
fn packet_diff_excludes_changes_already_on_the_pull_requests_base() {
    let scenario = scenario();
    scenario.launch_git(&["checkout", "-b", "feature"]);
    scenario.commit_locally("feature.txt", "PR change\n", "Feature");
    scenario.launch_git(&["checkout", "main"]);
    scenario.commit_locally("base.txt", "Earlier base change\n", "Base advances");
    let base = scenario
        .launch_git(&["rev-parse", "HEAD"])
        .trim()
        .to_string();
    scenario.launch_git(&["merge", "--no-ff", "feature", "-m", "Merge feature"]);
    scenario.launch_git(&["push", "origin", "main"]);
    let mut candidate = pr(1, "acme/widgets", "codex", "model", false);
    candidate["baseRefOid"] = base.into();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([candidate]);
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let week = weeks(&scenario).remove(0);
    let packet: Value = serde_json::from_slice(
        &std::fs::read(
            scenario
                .path("home/.thirdshift/evals/scoring")
                .join(week["packets"].as_str().unwrap())
                .join("0/packet.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let diff = packet["diff"].as_str().unwrap();
    assert!(diff.contains("+PR change"), "{diff}");
    assert!(!diff.contains("Earlier base change"), "{diff}");
}

fn scenario() -> Scenario {
    let scenario = Scenario::new();
    scenario.user_config_is("[scoring]\nowners = [\"acme\"]\nsample_size = 3\nmodel = 'grader-primary'\nfallback_model = 'grader-secondary'\n");
    grading::grader(&scenario);
    scenario
}

fn weeks(scenario: &Scenario) -> Vec<Value> {
    let result = scenario.run(&["scores", "--json"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    serde_json::from_str(&result.stdout).unwrap()
}

fn candidate_searches(scenario: &Scenario) -> Vec<Vec<String>> {
    scenario
        .gh_calls_of("api", "graphql")
        .into_iter()
        .filter(|args| args.iter().any(|arg| arg.starts_with("search=is:pr")))
        .collect()
}

// Grading assertions inspect the private checkpoint; public views withhold
// assessments until human Scores exist.
fn saved_weeks(scenario: &Scenario) -> Vec<Value> {
    let mut saved: Vec<Value> = std::fs::read_dir(scenario.path("home/.thirdshift/evals/scoring"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap())
        .collect();
    saved.sort_by_key(|week| {
        DateTime::parse_from_rfc3339(week["window_end"].as_str().unwrap()).unwrap()
    });
    saved
}

fn rename_sample(scenario: &Scenario) -> std::path::PathBuf {
    let directory = scenario.path("home/.thirdshift/evals/scoring");
    let original = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .unwrap();
    let renamed = directory.join("arbitrary-retained-sample.json");
    std::fs::rename(original, &renamed).unwrap();
    renamed
}

fn pr(number: u64, repo: &str, harness: &str, model: &str, security: bool) -> Value {
    let merged = Utc::now() - chrono::TimeDelta::days(1);
    serde_json::json!({
        "number": number,
        "url": format!("https://github.com/{repo}/pull/{number}"),
        "body": format!("Closes #7\n\nBuilt with {harness} · {model} · high <!-- thirdshift:built-with -->\n"),
        "mergedAt": merged.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "headRefName": "feature",
        "repository": {"nameWithOwner": repo},
        "closingIssuesReferences": {
            "pageInfo": {"hasNextPage": false},
            "nodes": [{"url": format!("https://github.com/{repo}/issues/7"),
                "labels": {"nodes": if security {serde_json::json!([{"name": "security-fix"}])} else {serde_json::json!([])},
                    "pageInfo": {"hasNextPage": false}}}]
        }
    })
}

#[test]
fn packets_are_blind_and_keep_the_issue_and_repository_at_merge() {
    for harness in ["claude", "codex"] {
        let scenario = scenario();
        scenario.origin_has_commit(
            "main",
            "feature.txt",
            "merged work\n",
            "Secret commit message\n\nCo-Authored-By: Claude <claude@example.com>",
        );
        let merged = scenario
            .origin_git(&["rev-parse", "main"])
            .trim()
            .to_string();
        scenario.origin_has_commit("main", "later-fix.txt", "future fix\n", "Future fix");
        let mut candidate = pr(1, "acme/widgets", harness, "model", false);
        candidate["title"] = "Deliver the feature".into();
        candidate["body"] = format!("Closes #7\nBuilt with {harness} · model · high <!-- thirdshift:built-with -->\n🤖 Generated with [Claude Code](https://claude.ai/code)\nKeep this claim.\n").into();
        candidate["mergeCommit"] = serde_json::json!({"oid": merged});
        candidate["headRefOid"] = merged.clone().into();
        let at = DateTime::parse_from_rfc3339(candidate["mergedAt"].as_str().unwrap()).unwrap();
        let before = (at - chrono::TimeDelta::hours(1)).to_rfc3339();
        let after = (at + chrono::TimeDelta::hours(1)).to_rfc3339();
        let mut state = scenario.gh_state();
        state["scoring_prs"] = serde_json::json!([candidate]);
        state["titles"] = serde_json::json!({"7": "Later title"});
        state["bodies"] = serde_json::json!({"7": "Later body"});
        state["edits"] = serde_json::json!({"7": [
            {"kind":"body", "at":before, "diff":"Original request"},
            {"kind":"body", "at":after, "diff":"Later body"},
            {"kind":"title", "at":after, "previousTitle":"Original title", "currentTitle":"Later title"}
        ]});
        state["checks"] = serde_json::json!({merged: [{"name":"tests", "conclusion":"success", "url":"https://example.com/identifying-job", "id":99}]});
        scenario.write_gh_state(&state);
        let run = scenario.run(&["score"]);
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        let week = weeks(&scenario).remove(0);
        let packet_dir = scenario
            .path("home/.thirdshift/evals/scoring")
            .join(week["packets"].as_str().expect("saved packet directory"))
            .join("0");
        let text = std::fs::read_to_string(packet_dir.join("packet.json")).unwrap();
        let packet: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            packet["issues"],
            serde_json::json!([{"title":"Original title", "body":"Original request"}])
        );
        assert_eq!(packet["pull_request"]["title"], "Deliver the feature");
        assert!(
            packet["pull_request"]["body"]
                .as_str()
                .unwrap()
                .contains("Keep this claim.")
        );
        assert_eq!(
            packet["ci"],
            serde_json::json!([{"name":"tests", "conclusion":"success"}])
        );
        for forbidden in [
            "Built with",
            "thirdshift:built-with",
            "Generated with",
            "Secret commit message",
            "Co-Authored-By",
            "identifying-job",
            "Later body",
            "Later title",
        ] {
            assert!(
                !text.contains(forbidden),
                "packet leaked {forbidden}: {text}"
            );
        }
        assert!(packet["diff"].as_str().unwrap().contains("+merged work"));
        assert_eq!(
            std::fs::read_to_string(packet_dir.join("repository/feature.txt")).unwrap(),
            "merged work\n"
        );
        assert!(!packet_dir.join("repository/later-fix.txt").exists());
        assert!(
            !packet_dir.join("repository/.git").exists(),
            "Git metadata would expose commit messages and remote access"
        );
    }
}

#[test]
fn a_deleted_merge_time_revision_skips_the_pull_request_and_saves_the_rest() {
    let scenario = scenario();
    let mut candidate = pr(1, "acme/widgets", "codex", "model", false);
    candidate["closingIssuesReferences"]["nodes"][0]["url"] =
        "https://github.com/acme/widgets/issues/8".into();
    let at = candidate["mergedAt"].as_str().unwrap();
    let mut state = scenario.gh_state();
    state["scoring_prs"] =
        serde_json::json!([candidate, pr(2, "acme/widgets", "codex", "model", false)]);
    state["edits"] = serde_json::json!({"8": [
        {"kind":"body", "at":"2020-01-01T00:00:00Z", "diff":"Obsolete request"},
        {"kind":"body", "at":at, "diff":null, "deletedAt":at}
    ]});
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        run.stderr
            .lines()
            .any(|line| line.contains("/pull/1:")
                && line.contains("Scoring issue revision was deleted")),
        "{}",
        run.stderr
    );
    let week = saved_weeks(&scenario).remove(0);
    let sample = week["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 1);
    assert_eq!(sample[0]["number"], 2);
    assert!(sample[0]["assessment"].is_object());
}

#[test]
fn a_failed_packet_fetch_does_not_publish_a_partial_checkout() {
    let scenario = scenario();
    let mut missing_merge = pr(1, "acme/widgets", "codex", "model", false);
    missing_merge["mergeCommit"] = serde_json::json!({"oid": "a".repeat(40)});
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([
        missing_merge,
        pr(2, "acme/widgets", "codex", "model", false)
    ]);
    scenario.write_gh_state(&state);

    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(run.stderr.contains("/pull/1: git fetch"), "{}", run.stderr);
    let week = saved_weeks(&scenario).remove(0);
    let sample = week["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 1);
    assert_eq!(sample[0]["number"], 2);
    assert!(sample[0]["assessment"].is_object());
    let packets = scenario
        .path("home/.thirdshift/evals/scoring")
        .join(week["packets"].as_str().unwrap());
    assert_eq!(std::fs::read_dir(&packets).unwrap().count(), 1);
    assert!(packets.join("0/packet.json").is_file());
}

#[test]
fn a_packet_cleanup_failure_does_not_stop_scoring_the_rest() {
    use std::os::unix::fs::PermissionsExt;

    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([
        pr(1, "acme/widgets", "codex", "model", false),
        pr(2, "acme/widgets", "codex", "model", false)
    ]);
    scenario.write_gh_state(&state);

    let template = scenario.path("git-template");
    let hook = template.join("hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        r#"#!/bin/sh
[ -e "$FAILED_CHECKOUT" ] && exit 0
printf '%s\n' "$PWD" > "$FAILED_CHECKOUT"
chmod 555 .
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let failed_checkout = scenario.path("failed-checkout-path");
    let run = scenario.run_with_env(
        &["score"],
        &[
            ("GIT_TEMPLATE_DIR", template.to_str().unwrap()),
            ("FAILED_CHECKOUT", failed_checkout.to_str().unwrap()),
        ],
    );
    let path = std::fs::read_to_string(failed_checkout).unwrap();
    let path = std::path::Path::new(path.trim_end());
    if path.exists() {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let week = saved_weeks(&scenario).remove(0);
    let kept = week["sample"].as_array().unwrap();
    assert_eq!(kept.len(), 1);
    assert!(kept[0]["assessment"].is_object());
    let packets = scenario
        .path("home/.thirdshift/evals/scoring")
        .join(week["packets"].as_str().unwrap());
    assert_eq!(std::fs::read_dir(&packets).unwrap().count(), 1);
}

#[test]
fn packet_history_reads_past_a_page_of_later_edits() {
    let scenario = scenario();
    let candidate = pr(1, "acme/widgets", "codex", "model", false);
    let at = DateTime::parse_from_rfc3339(candidate["mergedAt"].as_str().unwrap()).unwrap();
    let mut edits: Vec<_> = (1..=101)
        .rev()
        .map(|hour| {
            serde_json::json!({
                "kind":"body", "at": (at + chrono::TimeDelta::hours(hour)).to_rfc3339(),
                "diff":"Later request"
            })
        })
        .collect();
    edits.push(serde_json::json!({"kind":"body", "at":at.to_rfc3339(), "diff":"Request at merge"}));
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([candidate]);
    state["edits"] = serde_json::json!({"7":edits});
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let week = weeks(&scenario).remove(0);
    let packet: Value = serde_json::from_slice(
        &std::fs::read(
            scenario
                .path("home/.thirdshift/evals/scoring")
                .join(week["packets"].as_str().unwrap())
                .join("0/packet.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(packet["issues"][0]["body"], "Request at merge");
}

#[test]
fn sample_spreads_across_harness_and_model_pairs_and_excludes_security_fixes() {
    let scenario = scenario();
    // Both sampled repositories use this fixture's local origin.
    scenario.set_origin_url("https://github.com/other/repository.git");
    scenario.user_config_is(
        "[scoring]\nowners = [\"acme\", \"other\", \"acme\"]\nsample_size = 3\nmodel = 'grader'\n",
    );
    let mut state = scenario.gh_state();
    let mut prs: Vec<Value> = (1..=12)
        .map(|n| pr(n, "acme/widgets", "claude", "opus", false))
        .collect();
    prs.push(pr(20, "acme/widgets", "claude", "sonnet", false));
    prs.push(pr(21, "other/repository", "codex 1.2.3", "gpt", false));
    prs.push(pr(22, "acme/widgets", "grok", "grok", true));
    prs.push(pr(23, "outsider/repository", "agy", "gemini", false));
    state["scoring_prs"] = prs.into();
    scenario.write_gh_state(&state);
    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let weeks = weeks(&scenario);
    let sample = weeks[0]["sample"].as_array().unwrap();
    // The first run also includes the historical calibration draw.
    assert_eq!(sample.len(), 14, "{sample:?}");
    assert!(sample.iter().all(|pr| pr["for_you"] == true));
    let pairs: std::collections::BTreeSet<_> = sample
        .iter()
        .map(|pr| {
            (
                pr["harness"].as_str().unwrap(),
                pr["model"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        [("claude", "opus"), ("claude", "sonnet"), ("codex", "gpt")].into()
    );
    assert_eq!(
        sample.iter().find(|pr| pr["harness"] == "codex").unwrap()["harness_version"],
        "1.2.3"
    );
    assert!(
        sample
            .iter()
            .all(|pr| pr["number"] != 22 && pr["number"] != 23)
    );
    assert!(weeks[0]["seed"].as_u64().is_some());
    assert_eq!(weeks[0]["week"].as_str().unwrap().len(), 8);
}

#[test]
fn security_fix_on_an_issue_branch_is_excluded_without_a_closing_issue_link() {
    let scenario = scenario();
    scenario.issue_labelled(7, &["security-fix"]);
    let mut state = scenario.gh_state();
    let mut candidate = pr(10, "acme/widgets", "claude", "opus", false);
    candidate["headRefName"] = "issue-7".into();
    candidate["closingIssuesReferences"]["nodes"] = serde_json::json!([]);
    state["scoring_prs"] = serde_json::json!([candidate]);
    scenario.write_gh_state(&state);
    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(weeks(&scenario)[0]["sample"], serde_json::json!([]));
}

#[test]
fn a_second_window_starts_at_the_previous_end_and_keeps_the_first_sample() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([pr(1, "acme/widgets", "claude", "opus", false)]);
    scenario.write_gh_state(&state);
    let first_run = scenario.run(&["score"]);
    assert_eq!(first_run.code, Some(0), "{}", first_run.stderr);
    let first = weeks(&scenario).remove(0);
    assert_eq!(first["sample"].as_array().unwrap().len(), 1);
    let second_run = scenario.run(&["score"]);
    assert_eq!(second_run.code, Some(0), "{}", second_run.stderr);
    let retained = weeks(&scenario);
    assert_eq!(retained.len(), 2);
    assert!(retained.contains(&first), "first sample was overwritten");
    let second = retained.iter().find(|week| **week != first).unwrap();
    assert_eq!(second["window_start"], first["window_end"]);
    assert_eq!(second["sample"], serde_json::json!([]));
    let text = scenario.run(&["scores"]);
    assert!(
        text.stdout
            .contains("https://github.com/acme/widgets/pull/1")
    );
    assert!(text.stdout.contains(first["week"].as_str().unwrap()));
}

#[test]
fn a_live_scoring_command_is_visible_stoppable_and_excludes_a_second_command() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = (1..=51)
        .map(|number| pr(number, "acme/widgets", "claude", "opus", false))
        .collect();
    state["on_scoring_search"] = format!(
        "if [ -e {first:?} ]; then\n  touch {held:?}\n  sleep 30\nelse\n  touch {first:?}\nfi",
        first = scenario.path("first-page-requested"),
        held = scenario.path("search-started"),
    )
    .into();
    scenario.write_gh_state(&state);
    let mut held = scenario.run_until(&["score"], &[], "search-started");
    let checkpoint = scenario.path(CALIBRATION_CHECKPOINT);
    let saved = std::fs::read(&checkpoint).unwrap();
    let status = scenario.run(&["status", "--json"]);
    let status: Value = serde_json::from_str(&status.stdout).unwrap();
    let command = &status["commands"][0];
    assert_eq!(command["kind"], "Scoring run");
    assert_eq!(command["state"], "live");
    let before = scenario.gh_calls().len();
    let skipped = scenario.run_from(&scenario.path("home"), &["score"]);
    assert_eq!(skipped.code, Some(0), "{}", skipped.stderr);
    assert!(skipped.stderr.contains("another Scoring run"));
    assert_eq!(scenario.gh_calls().len(), before);
    assert_eq!(std::fs::read(&checkpoint).unwrap(), saved);
    assert_eq!(scenario.log_files(LOGS, "log").len(), 1);
    let stopped = scenario.run(&["stop", command["name"].as_str().unwrap(), "--json"]);
    if stopped.code != Some(0) {
        held.signal("TERM");
    }
    let ended = held.finish();
    assert_eq!(stopped.code, Some(0), "{}", stopped.stderr);
    assert_eq!(ended.code, Some(1), "{}", ended.stderr);
    let stop: Value = serde_json::from_str(&stopped.stdout).unwrap();
    assert_eq!(stop["outcome"], "interrupted");
    assert!(weeks(&scenario).is_empty());
    assert_eq!(std::fs::read(&checkpoint).unwrap(), saved);
    assert_eq!(scenario.command_record(LOGS)["outcome"], "interrupted");
    let activity = std::fs::read_to_string(
        scenario.path("home/.thirdshift/logs/JacobStephens2/thirdshift/activity.log"),
    )
    .unwrap();
    assert!(activity.contains("stopped from the CLI by"), "{activity}");
}

#[test]
fn a_failed_scoring_search_lands_in_needs_you_and_advances_no_window() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["failing"] = serde_json::json!(["api graphql"]);
    state["failing_stderr"] = "HTTP 401: Bad credentials".into();
    scenario.write_gh_state(&state);
    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(weeks(&scenario).is_empty());
    assert_eq!(scenario.command_record(LOGS)["outcome"], "failed");
    let status = scenario.run(&["status", "--json"]);
    let status: Value = serde_json::from_str(&status.stdout).unwrap();
    assert_eq!(status["commands"][0]["group"], "needs you");
    assert_eq!(status["commands"][0]["needs_you_kind"], "failed");
}

#[test]
fn scoring_waits_for_the_graphql_reserve_before_searching() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["rate_limits"] = serde_json::json!({
        "graphql": {"remaining": 246, "reset_in_seconds": 10, "response_delay_ms": 3000},
    });
    state["next_rate_limits"] = serde_json::json!({});
    scenario.write_gh_state(&state);

    let result = scenario.run_with_env(&["score"], &[("THIRDSHIFT_QUOTA_MINUTE_MS", "1")]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let log_path = scenario
        .path(LOGS)
        .join(&scenario.log_files(LOGS, "log")[0]);
    let log = std::fs::read_to_string(log_path).unwrap();
    assert!(
        log.lines()
            .any(|line| line.contains("Quota wait until ") && line.contains("(graphql)")),
        "{log}"
    );
    let calls = scenario.gh_calls();
    let probe = calls
        .iter()
        .position(|call| call.starts_with(&["api".into(), "rate_limit".into()]))
        .unwrap();
    let search = calls
        .iter()
        .position(|call| {
            call.iter()
                .any(|arg| arg.contains("query ScoringPullRequests"))
        })
        .unwrap();
    assert!(probe < search, "{calls:?}");
}

#[test]
fn scoring_retries_the_rate_limited_historical_page_at_the_same_cursor() {
    for diagnostic in ["API rate limit exceeded", "API rate limit already exceeded"] {
        let scenario = scenario();
        let mut state = scenario.gh_state();
        let merged_at = (Utc::now() - chrono::TimeDelta::days(30))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        state["scoring_prs"] = (1..=51)
            .map(|number| {
                let mut candidate = pr(number, "acme/widgets", "claude", "opus", false);
                candidate["mergedAt"] = merged_at.as_str().into();
                if number < 51 {
                    candidate["closingIssuesReferences"]["nodes"] = serde_json::json!([]);
                }
                candidate
            })
            .collect();
        state["fail_next"] = serde_json::json!({
            "call": "api graphql", "with_arg": "after=50", "times": 1,
            "error": format!("gh: {diagnostic} for user ID 42"),
            "rate_limits": {"graphql": {"remaining": 16, "reset_in_seconds": 2}},
            "next_rate_limits": {},
        });
        scenario.write_gh_state(&state);

        let result = scenario.run_with_env(&["score"], &[("THIRDSHIFT_QUOTA_MINUTE_MS", "1")]);

        assert_eq!(result.code, Some(0), "{diagnostic}: {}", result.stderr);
        assert!(
            result.stderr.contains("Quota wait until "),
            "{}",
            result.stderr
        );
        let calls = scenario.gh_calls();
        let search: Vec<_> = calls
            .iter()
            .enumerate()
            .filter(|(_, call)| {
                call.iter()
                    .any(|arg| arg.contains("query ScoringPullRequests"))
            })
            .collect();
        assert_eq!(search.len(), 4, "{search:?}");
        assert!(search[2].1.iter().any(|arg| arg == "after=50"));
        assert_eq!(search[2].1, search[3].1, "{diagnostic}");
        assert!(
            calls[search[1].0 + 1..search[2].0]
                .iter()
                .any(|call| call.get(1).is_some_and(|arg| arg == "rate_limit"))
        );
        let week = &saved_weeks(&scenario)[0];
        assert_eq!(week["sample"].as_array().unwrap().len(), 1);
        assert_eq!(week["sample"][0]["number"], 51);
        assert_eq!(week["sample"][0]["for_you"], true);
    }
}

#[test]
fn a_scoring_quota_wait_beyond_the_cap_names_the_cap() {
    for reactive in [false, true] {
        let scenario = scenario();
        let mut state = scenario.gh_state();
        let low = serde_json::json!({"graphql": {"remaining": 16, "reset_in_seconds": 10800}});
        if reactive {
            state["fail_next"] = serde_json::json!({
                "call": "api graphql", "times": 1,
                "error": "gh: API rate limit exceeded for user ID 42",
                "rate_limits": low,
            });
        } else {
            state["rate_limits"] = low;
            state["failing"] = serde_json::json!(["api user"]);
        }
        scenario.write_gh_state(&state);

        let result = scenario.run(&["score"]);

        assert_eq!(result.code, Some(1), "{}", result.stderr);
        let record = scenario.command_record(LOGS);
        assert!(
            record["cause"]
                .as_str()
                .unwrap_or_default()
                .contains("Quota wait would exceed the two-hour Command cap"),
            "{record}"
        );
        assert!(weeks(&scenario).is_empty());
        assert_eq!(
            scenario.gh_calls_of("api", "graphql").len(),
            usize::from(reactive)
        );
    }
}

#[test]
fn scoring_does_not_spend_the_last_500_graphql_points() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["rate_limits"] = serde_json::json!({
        "graphql": {"remaining": 500, "reset_in_seconds": 10800},
    });
    scenario.write_gh_state(&state);

    let result = scenario.run(&["score"]);
    assert!(
        scenario.gh_calls_of("api", "graphql").is_empty(),
        "{}",
        result.stderr
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Quota wait would exceed the two-hour Command cap"),
        "{}",
        result.stderr
    );
    assert!(weeks(&scenario).is_empty());
}

#[test]
fn repeated_scoring_rate_limit_with_stale_probe_reports_wait_cap() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = (1..=51)
        .map(|number| pr(number, "acme/widgets", "claude", "opus", false))
        .collect();
    state["rate_limits"] = serde_json::json!({
        "graphql": {"remaining": 600, "reset_in_seconds": 10800},
    });
    state["fail_next"] = serde_json::json!({
        "call": "api graphql", "with_arg": "after=50", "times": 2,
        "error": "gh: API rate limit exceeded for user ID 42",
    });
    scenario.write_gh_state(&state);

    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        candidate_searches(&scenario)
            .iter()
            .any(|call| call.iter().any(|arg| arg == "after=50"))
    );
    assert!(
        result
            .stderr
            .contains("Quota wait would exceed the two-hour Command cap"),
        "{}",
        result.stderr
    );
    assert!(weeks(&scenario).is_empty());
}

#[test]
fn scoring_keeps_the_week_when_a_rest_only_packet_read_hits_the_wait_cap() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    let merge = scenario.origin_git(&["rev-parse", "main"]);
    state["scoring_prs"] = serde_json::json!([pr(1, "acme/widgets", "claude", "opus", false)]);
    state["fail_next"] = serde_json::json!({
        "call": "api --paginate",
        "with_arg": format!("repos/acme/widgets/commits/{}/check-runs?per_page=100", merge.trim()),
        "times": 1,
        "error": "gh: API rate limit exceeded for user ID 42",
        "rate_limits": {"core": {"remaining": 0, "reset_in_seconds": 10800}},
    });
    scenario.write_gh_state(&state);

    let result = scenario.run(&["score"]);
    assert_eq!(scenario.gh_state()["fail_next"]["times"], 0);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("skipping Scoring packet"),
        "{}",
        result.stderr
    );
    let retained = saved_weeks(&scenario);
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0]["sample"], serde_json::json!([]));
}

#[test]
fn scoring_rechecks_reserve_after_identity_lookup_spends_a_point() {
    let scenario = scenario();
    let gh = scenario.path("bin/gh");
    let delegate = scenario.path("delegate/gh");
    std::fs::create_dir_all(delegate.parent().unwrap()).unwrap();
    std::fs::rename(&gh, &delegate).unwrap();
    support::write_executable(
        &gh,
        r#"#!/bin/sh
set -eu
case "$1 $2" in
    'api user')
        printf '%s\n' 'gh: Resource not accessible by integration (HTTP 403)' >&2
        exit 1
        ;;
    'api rate_limit')
        remaining=501
        if [ -f "$SCORING_POINT_SPENT" ]; then remaining=499; fi
        reset=$(($(date +%s) + 10800))
        printf '{"resources":{"graphql":{"remaining":%s,"reset":%s}}}\n' "$remaining" "$reset"
        exit 0
        ;;
esac
for arg do
    case "$arg" in
        'query={viewer{__typename login id}}')
            touch "$SCORING_POINT_SPENT"
            printf '%s\n' '{"data":{"viewer":{"login":"scoring-app"}}}'
            exit 0
            ;;
        'query=query ScoringPullRequests('*)
            if [ -f "$SCORING_POINT_SPENT" ]; then
                touch "$SCORING_SEARCH_BELOW_RESERVE"
            fi
            ;;
    esac
done
exec "$SCORING_GH_DELEGATE" "$@"
"#,
    );
    let spent = scenario.path("point-spent");
    let searched_below_reserve = scenario.path("searched-below-reserve");
    let result = scenario.run_with_env(
        &["score"],
        &[
            ("SCORING_GH_DELEGATE", delegate.to_str().unwrap()),
            ("SCORING_POINT_SPENT", spent.to_str().unwrap()),
            (
                "SCORING_SEARCH_BELOW_RESERVE",
                searched_below_reserve.to_str().unwrap(),
            ),
        ],
    );
    assert!(
        spent.exists(),
        "the fixture must exercise the GraphQL viewer lookup"
    );
    assert!(!searched_below_reserve.exists(), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Quota wait would exceed the two-hour Command cap"),
        "{}",
        result.stderr
    );
}

#[test]
fn scoring_records_a_wait_for_an_app_identified_through_graphql() {
    let scenario = scenario();
    let gh = scenario.path("bin/gh");
    let delegate = scenario.path("delegate/gh");
    std::fs::create_dir_all(delegate.parent().unwrap()).unwrap();
    std::fs::rename(&gh, &delegate).unwrap();
    support::write_executable(
        &gh,
        r#"#!/bin/sh
set -eu
case "$1 $2" in
    'api user'|'auth status') exit 1 ;;
    'api rate_limit')
        remaining=900
        if [ -f "$SCORING_SEARCH_RAN" ]; then remaining=499; fi
        reset=$(($(date +%s) + 10800))
        printf '{"resources":{"graphql":{"remaining":%s,"reset":%s}}}\n' "$remaining" "$reset"
        exit 0
        ;;
esac
for arg do
    case "$arg" in
        'query={viewer{__typename login id}}')
            printf '%s\n' '{"data":{"viewer":{"login":"scoring-app"}}}'
            exit 0
            ;;
        'query=query ScoringPullRequests('*) touch "$SCORING_SEARCH_RAN" ;;
    esac
done
exec "$SCORING_GH_DELEGATE" "$@"
"#,
    );
    let searched = scenario.path("search-ran");
    let result = scenario.run_with_env(
        &["score"],
        &[
            ("SCORING_GH_DELEGATE", delegate.to_str().unwrap()),
            ("SCORING_SEARCH_RAN", searched.to_str().unwrap()),
        ],
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Quota wait would exceed the two-hour Command cap"),
        "{}",
        result.stderr
    );
    let path = scenario.path("home/.thirdshift/github-quota.json");
    let record: Value = serde_json::from_slice(
        &std::fs::read(path).expect("Scoring should record the shared Quota wait"),
    )
    .unwrap();
    assert_eq!(record["waits"][0]["login"], "scoring-app");
    assert_eq!(record["waits"][0]["resource"], "graphql");
    assert_eq!(record["waits"][0]["remaining"], 499);
}

#[test]
fn cheaper_candidate_pages_keep_the_same_seeded_sample() {
    use sha2::{Digest, Sha256};
    use std::cmp::Reverse;

    let scenario = scenario();
    let mut state = scenario.gh_state();
    // At least three of the pull requests must come from the final page.
    let eligible = |number| !matches!(number, 18..=100);
    state["scoring_prs"] = (1..=105)
        .map(|number| pr(number, "acme/widgets", "claude", "opus", !eligible(number)))
        .collect();
    scenario.write_gh_state(&state);
    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let retained = saved_weeks(&scenario);
    let sample = retained[0]["sample"].as_array().unwrap();
    let seed = retained[0]["seed"].as_u64().unwrap().to_le_bytes();
    // The old draw removed ineligible PRs first. All candidates in this
    // fixture share one Harness and Model, so that draw took the highest
    // twenty eligible hashes. The weekly draw is a prefix of that list.
    let mut ranked: Vec<_> = (1..=105)
        .map(|number| {
            let url = format!("https://github.com/acme/widgets/pull/{number}");
            (
                Sha256::digest([seed.as_slice(), url.as_bytes()].concat()),
                number,
            )
        })
        .collect();
    ranked.sort_unstable_by_key(|&(rank, _)| Reverse(rank));
    let expected: Vec<_> = ranked
        .iter()
        .filter_map(|&(_, number)| eligible(number).then_some(number))
        .take(20)
        .collect();
    let actual: Vec<_> = sample
        .iter()
        .map(|pr| pr["number"].as_u64().unwrap())
        .collect();
    assert_eq!(actual, expected);
    assert!(sample.iter().all(|pr| pr["for_you"] == true));

    let calls = scenario.gh_calls_of("api", "graphql");
    let search: Vec<_> = calls
        .iter()
        .flatten()
        .filter(|arg| arg.starts_with("query=query ScoringPullRequests("))
        .collect();
    assert_eq!(search.len(), 6, "{search:?}");
    for query in search {
        let fields: Vec<_> = query
            .split(|character: char| !character.is_ascii_alphanumeric())
            .collect();
        for field in [
            "number",
            "url",
            "body",
            "mergedAt",
            "repository",
            "nameWithOwner",
        ] {
            assert!(fields.contains(&field), "missing {field}: {query}");
        }
        // GitHub estimates cost by counting connection fetches, dividing by
        // 100 and rounding (minimum one point). The old selection fetched
        // search, 50 closing-issue lists and 2,500 label lists per page.
        assert!(!query.contains("closingIssuesReferences"), "{query}");
        assert!(!query.contains("labels"), "{query}");
        let estimated_points = |requests: usize| ((requests + 50) / 100).max(1);
        let compact: String = query
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        let connections = compact.matches("first:").count();
        assert_eq!(connections, 1, "{query}");
        assert!(estimated_points(connections) < estimated_points(1 + 50 + 50 * 50));
    }
    assert_eq!(
        calls
            .iter()
            .flatten()
            .filter(|arg| arg.starts_with("query=query ScoringEligibility("))
            .count(),
        ranked
            .iter()
            .position(|&(_, number)| Some(&number) == expected.last())
            .unwrap()
            + 1,
        "Scoring should read eligibility only as needed and reuse overlapping reads",
    );
}

#[test]
fn initial_scoring_resumes_after_a_failed_candidate_page() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = (1..=51)
        .map(|number| pr(number, "acme/widgets", "claude", "opus", false))
        .collect();
    let first_page = scenario.path("first-page-requested");
    state["on_scoring_search"] = format!(
        "test ! -e '{path}'\ntouch '{path}'",
        path = first_page.display()
    )
    .into();
    scenario.write_gh_state(&state);

    let failed = scenario.run(&["score"]);
    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    assert!(
        failed.stderr.contains("scoring search hook failed"),
        "{}",
        failed.stderr
    );
    assert!(weeks(&scenario).is_empty());
    let first_attempt = candidate_searches(&scenario);
    assert_eq!(first_attempt.len(), 2);
    assert!(first_attempt[1].iter().any(|arg| arg == "after=50"));
    let checkpoint = scenario.path(CALIBRATION_CHECKPOINT);
    let acquisition = std::fs::read(&checkpoint);

    state.as_object_mut().unwrap().remove("on_scoring_search");
    scenario.write_gh_state(&state);
    let resumed = scenario.run(&["score"]);
    assert_eq!(resumed.code, Some(0), "{}", resumed.stderr);
    let calls = candidate_searches(&scenario);
    assert_eq!(
        calls.len() - first_attempt.len(),
        3,
        "resume should request only weekly page two and both historical pages"
    );
    assert_eq!(calls[2], first_attempt[1]);
    let published = weeks(&scenario);
    assert_eq!(published.len(), 1);
    let acquisition: Value = serde_json::from_slice(&acquisition.unwrap()).unwrap();
    for key in ["window_start", "window_end", "seed"] {
        assert_eq!(published[0][key], acquisition[key], "{key}");
    }
    assert!(!checkpoint.exists());
}

#[test]
fn resumed_scoring_keeps_unread_candidates_when_a_saved_page_shrinks() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    let merged_at = (Utc::now() - chrono::TimeDelta::days(30))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    state["scoring_prs"] = (1..=51)
        .map(|number| {
            let mut candidate = pr(number, "acme/widgets", "claude", "opus", false);
            candidate["mergedAt"] = merged_at.as_str().into();
            if number < 51 {
                candidate["body"] = "<!-- thirdshift:built-with -->".into();
            }
            candidate
        })
        .collect();
    state["fail_next"] = serde_json::json!({
        "call": "api graphql", "with_arg": "after=50", "times": 1,
        "error": "interrupted page acquisition",
    });
    scenario.write_gh_state(&state);

    let failed = scenario.run(&["score"]);
    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    assert!(failed.stderr.contains("interrupted page acquisition"));
    assert!(weeks(&scenario).is_empty());
    assert!(scenario.path(CALIBRATION_CHECKPOINT).exists());

    let mut state = scenario.gh_state();
    state["scoring_prs"][0]["body"] = "Marker removed by a PR body edit".into();
    scenario.write_gh_state(&state);

    let resumed = scenario.run(&["score"]);
    assert_eq!(resumed.code, Some(0), "{}", resumed.stderr);
    let retained = saved_weeks(&scenario);
    assert_eq!(retained.len(), 1);
    assert_eq!(
        retained[0]["sample"][0]["number"], 51,
        "{:?}",
        retained[0]["sample"]
    );
}

#[test]
fn resume_omits_candidates_whose_issues_gain_security_fix() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = (1..=51)
        .map(|number| pr(number, "acme/widgets", "claude", "opus", false))
        .collect();
    let first_page = scenario.path("first-page-requested");
    state["on_scoring_search"] = format!(
        "test ! -e '{path}'\ntouch '{path}'",
        path = first_page.display()
    )
    .into();
    scenario.write_gh_state(&state);

    let failed = scenario.run(&["score"]);
    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    assert!(
        failed.stderr.contains("scoring search hook failed"),
        "{}",
        failed.stderr
    );
    assert!(weeks(&scenario).is_empty());

    let mut state = scenario.gh_state();
    for candidate in state["scoring_prs"].as_array_mut().unwrap() {
        let mut updated_links = candidate["closingIssuesReferences"].clone();
        updated_links["nodes"][0]["labels"]["nodes"] =
            serde_json::json!([{"name": "security-fix"}]);
        if candidate["number"] == 1 {
            // This candidate gains the label after the resumed draw.
            candidate["packetClosingIssuesReferences"] = updated_links;
        } else {
            candidate["closingIssuesReferences"] = updated_links;
        }
    }
    state.as_object_mut().unwrap().remove("on_scoring_search");
    scenario.write_gh_state(&state);

    let resumed = scenario.run(&["score"]);
    assert_eq!(resumed.code, Some(0), "{}", resumed.stderr);
    let calls = scenario.gh_calls_of("api", "graphql");
    assert!(
        calls
            .iter()
            .flatten()
            .any(|arg| arg.starts_with("query=query ScoringPacket("))
    );
    let published = saved_weeks(&scenario);
    assert_eq!(published.len(), 1);
    assert_eq!(
        published[0]["sample"],
        serde_json::json!([]),
        "labels applied before the draw or before packet preparation should exclude the candidate"
    );
}

#[test]
fn initial_scoring_resumes_at_the_next_historical_partition() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    state["scoring_prs"] = (1..=1001)
        .map(|number| {
            let mut candidate = pr(number, "acme/widgets", "claude", "opus", false);
            // Fill the search pages without issuing eligibility requests for the filler.
            if !matches!(number, 1 | 501) {
                candidate["body"] = "<!-- thirdshift:built-with -->".into();
            }
            candidate["mergedAt"] = if number <= 500 {
                "1990-01-01T00:00:00Z".into()
            } else {
                "2010-01-01T00:00:00Z".into()
            };
            candidate
        })
        .collect();
    state["on_scoring_search"] = format!(
        "printf '\\n' >> {path:?}\ntest \"$(wc -l < {path:?})\" -lt 13",
        path = scenario.path("candidate-searches")
    )
    .into();
    scenario.write_gh_state(&state);
    let failed = scenario.run(&["score"]);
    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    assert!(failed.stderr.contains("scoring search hook failed"));
    assert!(weeks(&scenario).is_empty());
    let first_attempt = candidate_searches(&scenario);
    // The weekly window is empty. The historical search splits, reads ten
    // pages of the earlier partition, then fails opening the later partition.
    assert_eq!(first_attempt.len(), 13);
    assert!(first_attempt[11].iter().any(|arg| arg == "after=450"));
    assert!(
        !first_attempt[12]
            .iter()
            .any(|arg| arg.starts_with("after="))
    );

    state.as_object_mut().unwrap().remove("on_scoring_search");
    scenario.write_gh_state(&state);
    let resumed = scenario.run(&["score"]);
    assert_eq!(resumed.code, Some(0), "{}", resumed.stderr);
    let calls = candidate_searches(&scenario);
    assert_eq!(calls.len() - first_attempt.len(), 11);
    assert_eq!(calls[13], first_attempt[12]);
    let published = weeks(&scenario);
    assert_eq!(published.len(), 1);
    let sample = published[0]["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 2);
    for number in [1, 501] {
        assert!(sample.iter().any(|pr| pr["number"] == number));
    }
}

#[test]
fn resume_does_not_replay_a_completed_page_when_a_partition_grows() {
    let scenario = scenario();
    scenario.issue_labelled(7, &["security-fix"]);
    let candidate = |number| {
        let mut candidate = pr(number, "acme/widgets", "claude", "opus", false);
        candidate["mergedAt"] = if number <= 50 {
            "1990-01-01T00:00:00Z".into()
        } else {
            "2010-01-01T00:00:00Z".into()
        };
        if number == 1 {
            candidate["headRefName"] = "issue-7".into();
        } else {
            candidate["body"] = "<!-- thirdshift:built-with -->".into();
        }
        candidate
    };
    let mut state = scenario.gh_state();
    state["scoring_prs"] = (1..=1000).map(candidate).collect();
    state["on_scoring_search"] = format!(
        "printf '\\n' >> {path:?}\ntest \"$(wc -l < {path:?})\" -lt 3",
        path = scenario.path("candidate-searches")
    )
    .into();
    scenario.write_gh_state(&state);

    let label_reads = || {
        scenario
            .gh_calls_of("api", "graphql")
            .iter()
            .filter(|call| {
                call.iter()
                    .any(|arg| arg.starts_with("query=query ScoringBranchIssue("))
            })
            .count()
    };
    let stopped = scenario.run(&["score"]);
    assert_eq!(stopped.code, Some(1), "{}", stopped.stderr);
    assert!(stopped.stderr.contains("scoring search hook failed"));
    assert_eq!(label_reads(), 0, "label reads should wait for the draw");

    let prior_calls = candidate_searches(&scenario).len();
    state.as_object_mut().unwrap().remove("on_scoring_search");
    state["scoring_prs"]
        .as_array_mut()
        .unwrap()
        .push(candidate(1001));
    scenario.write_gh_state(&state);

    let resumed = scenario.run(&["score"]);
    assert_eq!(resumed.code, Some(0), "{}", resumed.stderr);
    assert_eq!(
        label_reads(),
        1,
        "the retained candidate should be checked once"
    );
    assert!(
        !candidate_searches(&scenario)[prior_calls..]
            .iter()
            .any(|call| {
                call.iter().any(|arg| {
                    arg.starts_with("search=is:pr") && arg.contains("merged:1970-01-01T00:00:00Z..")
                }) && !call.iter().any(|arg| arg.starts_with("after="))
            }),
        "resume fetched a child page containing only already completed results"
    );
}

#[test]
fn a_calibration_checkpoint_saved_before_the_upgrade_resumes_with_its_selection() {
    let scenario = scenario();
    let historical_merge = |number: u64| {
        (DateTime::<Utc>::UNIX_EPOCH + chrono::TimeDelta::days(14_610 + number as i64))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    };
    let window_end = Utc::now() - chrono::TimeDelta::hours(1);
    let window_start = window_end - chrono::TimeDelta::days(7);
    let weekly_merge = (window_end - chrono::TimeDelta::days(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut state = scenario.gh_state();
    state["scoring_prs"] = (1..=60)
        .chain(900..=902)
        .map(|number| {
            let mut candidate = pr(number, "acme/widgets", "claude", "opus", false);
            candidate["mergedAt"] = if number >= 900 {
                weekly_merge.as_str().into()
            } else {
                historical_merge(number).into()
            };
            if number >= 900 {
                // Saved weekly candidates, kept out of the historical pages
                // so the draw shows which sample size applies.
                candidate["body"] = "Closes #7".into();
            } else if !matches!(number, 1 | 55 | 58) {
                candidate["body"] = "<!-- thirdshift:built-with -->".into();
            }
            candidate
        })
        .collect();
    scenario.write_gh_state(&state);
    let saved = |number: u64| {
        serde_json::json!({
            "key": {"repository": "acme/widgets", "number": number},
            "merged_at": historical_merge(number),
        })
    };
    let attributed = |number: u64, merged_at: &str| {
        serde_json::json!({
            "repository": "acme/widgets",
            "number": number,
            "url": format!("https://github.com/acme/widgets/pull/{number}"),
            "merged_at": merged_at,
            "harness": "claude",
            "harness_version": null,
            "model": "opus",
            "effort": "high",
            "for_you": false,
        })
    };
    // A checkpoint saved by an earlier thirdshift version: weekly search
    // exhausted, historical search at a saved cursor with no result count,
    // and a sample size that differs from the current User config.
    let checkpoint = serde_json::json!({
        "window_start": window_start,
        "window_end": window_end,
        "seed": 42,
        "sample_size": 1,
        "searches": [
            {
                "pending": [],
                "candidates": (900..=902)
                    .map(|number| attributed(number, &weekly_merge))
                    .collect::<Vec<_>>(),
            },
            {
                "pending": [{
                    "owner": "acme",
                    "start": "1970-01-01T00:00:00Z",
                    "end": window_end,
                    "after": "50",
                    "screened": (1..=50).map(saved).collect::<Vec<_>>(),
                    "overlap": [saved(55)],
                }],
                "candidates": [
                    attributed(1, &historical_merge(1)),
                    attributed(55, &historical_merge(55)),
                ],
            },
        ],
    });
    let path = scenario.path(CALIBRATION_CHECKPOINT);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&checkpoint).unwrap()).unwrap();

    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);

    let searches: Vec<_> = scenario
        .gh_calls_of("api", "graphql")
        .into_iter()
        .filter(|call| {
            call.iter().any(|arg| {
                arg.starts_with("query=query ScoringPullRequests(")
                    || arg.starts_with("query=query ScoringCandidateIdentities(")
            })
        })
        .filter_map(|call| {
            let range = call.iter().find_map(|arg| {
                arg.strip_prefix("search=")
                    .or_else(|| arg.strip_prefix("partition="))
            })?;
            assert!(range.contains("merged:1970-01-01T00:00:00Z.."), "{range}");
            let read = if call.iter().any(|arg| arg.starts_with("partition=")) {
                "identities"
            } else {
                "attribution"
            };
            let after = call
                .iter()
                .find_map(|arg| arg.strip_prefix("after="))
                .map(str::to_owned);
            Some((read, after))
        })
        .collect();
    // The search's own request sequence is covered in
    // src/scoring/search/tests.rs; here it shows the GitHub adapter sends
    // each read kind as its query with the saved cursor.
    let at = |cursor: &str| Some(cursor.to_owned());
    assert_eq!(
        searches,
        [
            ("identities", at("50")),
            ("identities", None),
            ("identities", at("50")),
            ("attribution", at("50")),
        ]
    );
    let published = saved_weeks(&scenario);
    assert_eq!(published.len(), 1);
    assert_eq!(published[0]["seed"], 42);
    for (key, time) in [("window_start", window_start), ("window_end", window_end)] {
        let saved = DateTime::parse_from_rfc3339(published[0][key].as_str().unwrap()).unwrap();
        assert_eq!(saved, time, "{key}");
    }
    let mut sampled: Vec<_> = published[0]["sample"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pr| pr["number"].as_u64().unwrap())
        .collect();
    sampled.sort_unstable();
    // One weekly candidate under the saved sample size, not the User
    // config's three, then the historical draw of every attributed candidate.
    assert_eq!(sampled.len(), 4, "{sampled:?}");
    assert_eq!(sampled[..3], [1, 55, 58]);
    assert!((900..=902).contains(&sampled[3]), "{sampled:?}");
    assert!(!path.exists());
}

#[test]
fn incomplete_issue_labels_fail_without_advancing_the_window() {
    let scenario = scenario();
    let mut state = scenario.gh_state();
    let mut candidate = pr(10, "acme/widgets", "claude", "opus", false);
    candidate["closingIssuesReferences"]["nodes"][0]["labels"]["pageInfo"]["hasNextPage"] =
        true.into();
    state["scoring_prs"] = serde_json::json!([candidate]);
    scenario.write_gh_state(&state);
    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("cannot verify all linked issue labels"),
        "{}",
        result.stderr
    );
    assert!(weeks(&scenario).is_empty());
}

#[test]
fn setup_completes_scoring_defaults_and_preserves_configured_choices() {
    let scenario = Scenario::new();
    scenario.user_config_is("[scoring]\nowners = [\"acme\"] # retain my owners\nsample_size = 4\nharness = 'codex'\nmodel = 'gpt'\nfallback_harness = 'claude'\nfallback_model = 'opus'\n");
    let result = scenario.run(&["setup"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let text = std::fs::read_to_string(scenario.path("home/.thirdshift/config.toml")).unwrap();
    assert!(text.contains("# retain my owners"));
    let parsed: toml::Table = text.parse().unwrap();
    assert_eq!(parsed["scoring"]["sample_size"].as_integer(), Some(4));
    assert_eq!(parsed["scoring"]["harness"].as_str(), Some("codex"));
    assert_eq!(parsed["scoring"]["model"].as_str(), Some("gpt"));
    assert_eq!(
        parsed["scoring"]["fallback_harness"].as_str(),
        Some("claude")
    );
    assert_eq!(parsed["scoring"]["fallback_model"].as_str(), Some("opus"));
    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let record = scenario.command_record(LOGS);
    assert_eq!(record["harness"], "codex");
    assert_eq!(record["model"], "gpt");
}

#[test]
fn scoring_samples_and_metrics_agree_on_normalized_chronological_attribution() {
    let scenario = scenario();
    scenario.origin_has_commit("main", "feature", "work\n", "Feature");
    let records = support::scoring::continuations(
        &scenario,
        ["2026-10-19T01:00:00+02:00", "2026-10-19T00:30:00Z"],
    );
    let mut state = scenario.gh_state();
    state["scoring_prs"] = serde_json::json!([pr(23, "acme/widgets", "codex", "model", false)]);
    scenario.write_gh_state(&state);
    let run = scenario.run(&["score"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let mut week = saved_weeks(&scenario).remove(0);
    assert_eq!(
        week["sample"][0]["command_record"],
        records[1].0.to_str().unwrap()
    );
    // The read-only metrics decoder needs only settlement identities from this checkpoint.
    week["bug_origins"] = serde_json::json!([{
        "issue":scenario.issue_url(99), "state":"confirmed", "settlement":{
            "pull_request":{"url":"https://github.com/acme/widgets/pull/23", "run":null}
        }
    }]);
    std::fs::write(rename_sample(&scenario), serde_json::to_vec(&week).unwrap()).unwrap();
    let calls = scenario.gh_calls();
    let run = scenario.run(&["metrics", "--json"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let metrics: Value = serde_json::from_str(&run.stdout).unwrap();
    let rows: Vec<_> = metrics["weeks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["session_kind"].is_null())
        .collect();
    assert_eq!(
        rows.iter()
            .map(|row| row["confirmed_bug_origins"]["sum"].as_f64().unwrap())
            .sum::<f64>(),
        1.0
    );
    assert_eq!(
        rows.iter()
            .find(|row| row["confirmed_bug_origins"]["sum"] == 1.0)
            .unwrap()["week"],
        "2026-10-19"
    );
    assert_eq!(scenario.gh_calls(), calls);
    for (path, bytes) in records {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}

#[test]
fn scoring_reads_the_built_with_line_written_by_a_factory_run() {
    let scenario = scenario();
    scenario.agent_does(
        r#"
echo feature > feature.txt
git add feature.txt
git commit -q -m 'Add feature'
gh pr create --base main --head issue-7 --title 'Add feature' --body 'Closes #7'
"#,
    );
    let result = scenario.run(&[&scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let mut state = scenario.gh_state();
    let mut candidate = pr(1, "acme/widgets", "claude", "opus", false);
    candidate["body"] = state["prs"][0]["body"].clone();
    candidate["url"] = state["prs"][0]["url"].clone();
    state["scoring_prs"] = serde_json::json!([candidate]);
    scenario.write_gh_state(&state);
    grading::grader(&scenario);
    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let retained = weeks(&scenario);
    let sample = retained[0]["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 1);
    assert_eq!(sample[0]["harness"], "claude");
    assert_eq!(sample[0]["harness_version"], "9.8.7");
    assert_eq!(sample[0]["model"], "default model");
    assert_eq!(sample[0]["effort"], "default effort");
    let record = sample[0]["command_record"]
        .as_str()
        .expect("local Command record link");
    let record: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    assert_eq!(record["pull_request"], sample[0]["url"]);
}

#[test]
fn first_window_looks_back_seven_days_and_is_a_recorded_command() {
    let scenario = scenario();
    let result = scenario.run(&["score"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let weeks = weeks(&scenario);
    assert_eq!(weeks.len(), 1);
    let start = DateTime::parse_from_rfc3339(weeks[0]["window_start"].as_str().unwrap()).unwrap();
    let end = DateTime::parse_from_rfc3339(weeks[0]["window_end"].as_str().unwrap()).unwrap();
    assert_eq!((end - start).num_seconds(), 7 * 24 * 60 * 60);
    assert!((Utc::now() - end.with_timezone(&Utc)).num_seconds() < 60);
    assert!(weeks[0]["seed"].as_u64().is_some());
    assert_eq!(weeks[0]["sample"], serde_json::json!([]));
    let record = scenario.command_record(LOGS);
    assert_eq!(record["kind"], "Scoring run");
    assert_eq!(record["outcome"], "sampled");
    assert_eq!(scenario.log_files(LOGS, "log").len(), 1);
    use std::os::unix::fs::PermissionsExt;
    let sample_dir = scenario.path("home/.thirdshift/evals/scoring");
    assert_eq!(
        std::fs::metadata(&sample_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for entry in std::fs::read_dir(sample_dir).unwrap() {
        let metadata = entry.unwrap().metadata().unwrap();
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            if metadata.is_dir() { 0o700 } else { 0o600 }
        );
    }
    let activity = std::fs::read_to_string(
        scenario.path("home/.thirdshift/logs/JacobStephens2/thirdshift/activity.log"),
    )
    .unwrap();
    assert!(activity.contains("Scoring run started:"), "{activity}");
    assert!(
        activity.contains("Scoring run ended: sampled 0 pull requests"),
        "{activity}"
    );
}
