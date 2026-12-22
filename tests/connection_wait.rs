//! The Connection wait: while a dropped connection keeps GitHub from being
//! reached, through `gh` or `git`, a running Command waits and tries again,
//! for up to fifteen minutes in one outage, before it fails. Reads are tried
//! again freely; a write is sent again only when it never left, or when a
//! read shows it did not take effect. These tests shorten the wait with
//! `THIRDSHIFT_CONNECTION_WAIT_MS` and the time between tries with
//! `THIRDSHIFT_CONNECTION_RETRY_MS`.

mod support;

use std::fs;

use serde_json::json;
use support::{Scenario, write_executable};

const COMMIT: &str =
    "echo feature > feature.txt\ngit add feature.txt\ngit commit -qm 'Add feature'\n";
const PR: &str =
    "gh pr create --base main --head issue-7 --title 'Add feature' --body 'Closes #7'\n";

/// gh's words for a request that could not connect, so never left.
const REFUSED: &str =
    "Get https://api.github.com/graphql: dial tcp 140.82.112.6:443: connect: connection refused";
/// gh's words for a connection that dropped with the request sent, so its
/// answer was lost.
const RESET: &str = "Post https://api.github.com/graphql: read tcp 10.0.0.2:50000->140.82.112.6:443: read: connection reset by peer";

/// A Connection wait long enough for any test's outage, whose tries come
/// every 20ms, so a test spends little time waiting.
const QUICK_TRIES: [(&str, &str); 2] = [
    ("THIRDSHIFT_CONNECTION_WAIT_MS", "60000"),
    ("THIRDSHIFT_CONNECTION_RETRY_MS", "20"),
];

/// Put a `git` first on PATH that, while the number in `git-offline` in the
/// scenario root is above zero, fails each call matching the `case` pattern
/// `calls` as git does when it cannot resolve github.com, counting down.
fn git_drops(scenario: &Scenario, calls: &str) {
    let git = std::process::Command::new("which")
        .arg("git")
        .output()
        .unwrap();
    assert!(git.status.success());
    let git = String::from_utf8(git.stdout).unwrap();
    write_executable(
        &scenario.path("bin/git"),
        &format!(
            r#"#!/bin/sh
counter='{counter}'
case " $* " in
  {calls})
    n=$(cat "$counter" 2>/dev/null || echo 0)
    if [ "$n" -gt 0 ]; then
      echo $((n - 1)) > "$counter"
      echo "fatal: unable to access 'https://github.com/acme/widgets.git/': Could not resolve host: github.com" >&2
      exit 128
    fi ;;
esac
exec "{git}" "$@"
"#,
            counter = scenario.path("git-offline").display(),
            git = git.trim(),
        ),
    );
}

/// thirdshift's own reads and writes of origin, not the fake GitHub's.
const THIRDSHIFT_REACHES_ORIGIN: &str =
    "*' ls-remote '*|*' fetch --no-auto-maintenance '*|*' push --no-verify '*";

/// A script line that makes the next `times` calls of `call` fail with
/// `error` on the fake GitHub.
fn fail_next(call: &str, times: u32, error: &str) -> String {
    format!(
        r#"python3 - <<'PY'
import json, os
path = os.environ['FAKE_GH_STATE']
with open(path) as f: state = json.load(f)
state['fail_next'] = {fail}
with open(path, 'w') as f: json.dump(state, f)
PY
"#,
        fail = json!({"call": call, "times": times, "error": error}),
    )
}

fn git_offline(scenario: &Scenario) -> String {
    fs::read_to_string(scenario.path("git-offline"))
        .unwrap()
        .trim()
        .to_string()
}

#[test]
fn a_run_watching_ci_waits_out_a_dropped_connection_then_finishes() {
    let scenario = Scenario::new();
    git_drops(&scenario, THIRDSHIFT_REACHES_ORIGIN);
    // Twelve failed check reads are more than the nine today's short
    // retries allow, nested as they are; five failed reads and pushes of
    // origin are more than git's three.
    scenario.agent_does(&format!(
        r#"{COMMIT}{PR}gh fake checks "$(git rev-parse HEAD)" '[{{"name":"test","conclusion":"success","pending_polls":2}}]'
echo 5 > '{offline}'
{fail}"#,
        offline = scenario.path("git-offline").display(),
        fail = fail_next("api --paginate --jq .check_runs[]", 12, REFUSED),
    ));

    let result = scenario.run_with_env(&[&scenario.issue_url(7)], &QUICK_TRIES);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(result.stderr.contains("CI passed"), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("GitHub could not be reached (gh api: connection refused); trying again"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains(
            "GitHub could not be reached (git ls-remote: name did not resolve); trying again"
        ) || result.stderr.contains(
            "GitHub could not be reached (git push to refs/heads/issue-7: name did not resolve)"
        ),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("GitHub reachable again after"),
        "{}",
        result.stderr
    );
    assert_eq!(git_offline(&scenario), "0", "git never failed to connect");
    assert_eq!(scenario.gh_state()["fail_next"]["times"], 0);
    assert!(
        !scenario
            .issue_labels(7)
            .iter()
            .any(|label| label == "agent-failed")
    );
}

#[test]
fn a_self_merge_whose_connection_drops_and_loses_its_answer_merges_exactly_once() {
    let scenario = Scenario::new();
    // Four merge requests cannot connect, so never leave; the fifth merges
    // but loses its answer, and the connection stays down for the next six
    // calls, the reads that find the pull request merged among them.
    scenario.agent_does(&format!(
        r#"{COMMIT}{PR}gh fake checks "$(git rev-parse HEAD)" '[{{"name":"test","conclusion":"success"}}]'
gh fake on-merge 1 'gh fake offline 6 "{REFUSED}"'
gh fake lose-merge-answer 1 '{RESET}'
{fail}"#,
        fail = fail_next("pr merge", 4, REFUSED),
    ));

    let result = scenario.run_with_env(&["merge", &scenario.issue_url(7)], &QUICK_TRIES);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let state = scenario.gh_state();
    assert_eq!(state["prs"][0]["state"], "MERGED", "{}", result.stderr);
    assert_eq!(state["offline"]["times"], 0, "the connection never dropped");
    assert_eq!(state["lose_merge_answer"]["times"], 0);
    assert_eq!(
        scenario.gh_calls_of("pr", "merge").len(),
        5,
        "{}",
        result.stderr
    );
    assert_eq!(
        scenario
            .origin_git(&["rev-list", "--merges", "--count", "main"])
            .trim(),
        "1",
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains(
            "GitHub could not be reached (gh pr merge: connection refused); trying again"
        ),
        "{}",
        result.stderr
    );
}

#[test]
fn a_self_merge_whose_lost_answer_did_not_take_effect_is_sent_again_once() {
    let scenario = Scenario::new();
    // Two merge requests lose their answer without merging: each time a
    // read shows the pull request still open before it is sent again.
    scenario.agent_does(&format!(
        r#"{COMMIT}{PR}gh fake checks "$(git rev-parse HEAD)" '[{{"name":"test","conclusion":"success"}}]'
{fail}"#,
        fail = fail_next("pr merge", 2, RESET),
    ));

    let result = scenario.run_with_env(&["merge", &scenario.issue_url(7)], &QUICK_TRIES);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(
        scenario.gh_state()["prs"][0]["state"],
        "MERGED",
        "{}",
        result.stderr
    );
    assert_eq!(
        scenario.gh_calls_of("pr", "merge").len(),
        3,
        "{}",
        result.stderr
    );
    assert_eq!(
        scenario
            .origin_git(&["rev-list", "--merges", "--count", "main"])
            .trim(),
        "1"
    );
}

#[test]
fn a_connection_that_returns_during_cleanup_leaves_no_claim_label_or_reservation() {
    let scenario = Scenario::new();
    scenario.issue_is(7, "OPEN");
    scenario.issue_labelled(7, &["ready-for-agent"]);
    git_drops(&scenario, "*' origin :refs/heads/thirdshift/pickup/7 '*");
    // The agent's work is done: from here the label removal loses its
    // answer three times, and the reservation's release cannot resolve
    // github.com four times.
    scenario.agent_does(&format!(
        r#"{COMMIT}{PR}echo 4 > '{offline}'
{fail}"#,
        offline = scenario.path("git-offline").display(),
        fail = fail_next("api --method DELETE", 3, RESET),
    ));

    let result = scenario.run_with_env(&["pickup"], &QUICK_TRIES);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("is ready for review"),
        "{}",
        result.stderr
    );
    assert!(
        scenario.issue_labels(7).is_empty(),
        "{:?}\n{}",
        scenario.issue_labels(7),
        result.stderr
    );
    assert_eq!(
        scenario.origin_git(&["for-each-ref", "refs/heads/thirdshift/pickup"]),
        "",
        "{}",
        result.stderr
    );
    assert_eq!(git_offline(&scenario), "0");
    assert_eq!(scenario.gh_state()["fail_next"]["times"], 0);
    assert!(
        !result.stderr.contains("by hand"),
        "cleanup left work for the Day shift: {}",
        result.stderr
    );
}

#[test]
fn a_connection_that_never_returns_fails_the_run_once_the_wait_is_over() {
    let scenario = Scenario::new();
    git_drops(&scenario, THIRDSHIFT_REACHES_ORIGIN);
    // Once CI watch first reads the checks, neither gh nor git connects
    // again.
    scenario.agent_does(&format!(
        r#"{COMMIT}{PR}gh fake checks "$(git rev-parse HEAD)" '[{{"name":"test","conclusion":"success","pending_polls":1000}}]'
gh fake on-ci-read 1 'gh fake offline 100000 "{REFUSED}"; echo 100000 > {offline}'
"#,
        offline = scenario.path("git-offline").display(),
    ));

    let result = scenario.run_with_env(
        &[&scenario.issue_url(7)],
        &[("THIRDSHIFT_CONNECTION_WAIT_MS", "300")],
    );

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("GitHub could not be reached (gh api: connection refused); trying again"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("the Connection wait is over"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("Stopped at: CI watching"),
        "{}",
        result.stderr
    );
    let pushed = scenario
        .origin_git(&["rev-parse", "issue-7"])
        .trim()
        .to_string();
    assert!(
        result
            .stderr
            .contains("push was not confirmed; origin last matched the local work at ")
            && result.stderr.contains(&format!("({})", &pushed[..7])),
        "{}",
        result.stderr
    );
}
