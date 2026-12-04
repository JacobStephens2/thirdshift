use super::*;

#[test]
fn a_spec_review_replacement_keeps_its_opening_body() {
    let scenario = Scenario::new();
    scenario.spec_has_tickets(7, &[(8, &[])]);
    scenario.agent_does_for(8, &agent_lands_ticket(8, "issue-7"));
    scenario.agent_does_for(
        7,
        r#"
set -e
gh fake pr issue-7 state '"CLOSED"'
gh pr create --base main --head issue-7 --title Replacement --body 'Closes #7

Release Lane: stakeholder-review'
gh pr edit issue-7 --body 'Closes #7

Release Lane: auto-ship'
"#,
    );
    scenario.origin_has_commit(
        "main",
        "check",
        r#"#!/bin/sh
set -eu
start_lane=$(printf '%s\n' "$PR_BODY_AT_START" | sed -n '/^Release Lane: /p')
current_lane=$(printf '%s\n' "$PR_BODY" | sed -n '/^Release Lane: /p')
if [ -n "$start_lane" ] && [ "$start_lane" != "$current_lane" ]; then
    echo 'Release Lane changed during the Spec review'
    exit 1
fi
"#,
        "Add policy",
    );
    scenario.user_config_is("[merge]\nself_merge_check = { \"acme/widgets\" = \"check\" }\n");

    let result = scenario.run(&["merge", &scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Release Lane changed during the Spec review"),
        "{}",
        result.stderr
    );
    assert_eq!(pr_from(&scenario, "issue-7")["state"], "OPEN");
}

#[test]
fn the_compiled_spec_run_is_listed_shown_and_passes_check() {
    let scenario = Scenario::new();
    scenario.spec_has_tickets(7, &[(8, &[])]);
    let source = assert_compiled_process(
        &scenario,
        "spec-run",
        &[
            "land-tickets",
            "spec-review",
            "security-review",
            "delivery",
            "self-merge",
        ],
        Some("7"),
    );
    assert!(source.contains("kind = \"spec-branch\""));
}

#[test]
fn the_built_in_spec_run_checks_its_final_self_merge_only() {
    let scenario = Scenario::new();
    scenario.spec_has_tickets(7, &[(8, &[]), (9, &[8])]);
    scenario.agent_does_for(8, &agent_lands_ticket(8, "issue-7"));
    scenario.agent_does_for(9, &agent_lands_ticket(9, "issue-7"));
    scenario.agent_does_for(7, "true");
    let calls = scenario.path("home/check-calls");
    scenario.origin_has_commit(
        "main",
        "check",
        r#"#!/bin/sh
printf '%s %s\n' "$PR_NUMBER" "$BASE_BRANCH" >> "$HOME/check-calls"
echo built-in spec hold
exit 1
"#,
        "Add check",
    );
    scenario.user_config_is("[merge]\nself_merge_check = { \"acme/widgets\" = \"check\" }\n");

    let result = scenario.run(&["merge", &scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("built-in spec hold"),
        "{}",
        result.stderr
    );
    for branch in ["issue-8", "issue-9"] {
        let ticket = pr_from(&scenario, branch);
        assert_eq!(ticket["base"], "issue-7");
        assert_eq!(ticket["state"], "MERGED");
    }
    let spec = pr_from(&scenario, "issue-7");
    assert_eq!(spec["state"], "OPEN");
    assert_eq!(spec["isDraft"], false);
    assert_eq!(
        std::fs::read_to_string(calls).unwrap(),
        format!("{} main\n", spec["number"])
    );
    assert!(scenario.issue_labels(7).is_empty());
}

#[test]
fn the_spec_check_receives_the_opening_body() {
    let scenario = Scenario::new();
    scenario.spec_has_tickets(7, &[(8, &[])]);
    scenario.agent_does_for(8, &agent_lands_ticket(8, "issue-7"));
    scenario.agent_does_for(7, "true");
    let original = scenario.path("original/gh");
    std::fs::create_dir_all(original.parent().unwrap()).unwrap();
    std::fs::rename(scenario.path("bin/gh"), &original).unwrap();
    support::write_executable(
        &scenario.path("bin/gh"),
        &format!(
            r#"#!/bin/sh
set -eu
original='{}'
case " $* " in
    ' pr create '*" --head issue-7 "*)
        url=$("$original" "$@")
        "$original" fake pr issue-7 body '"Edited after creation"' >&2
        printf '%s\n' "$url"
        ;;
    *) exec "$original" "$@" ;;
esac
"#,
            original.display()
        ),
    );
    scenario.origin_has_commit(
        "main",
        "check",
        r#"#!/bin/sh
case "$PR_BODY_AT_START" in *'Edited after creation'*) exit 0 ;; esac
case "$PR_BODY" in *'Edited after creation'*) echo original body retained; exit 1 ;; esac
exit 2
"#,
        "Add check",
    );
    scenario.user_config_is("[merge]\nself_merge_check = { \"acme/widgets\" = \"check\" }\n");
    let result = scenario.run(&["merge", &scenario.issue_url(7)]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("original body retained"),
        "{}",
        result.stderr
    );
    assert_eq!(pr_from(&scenario, "issue-7")["state"], "OPEN");
}
