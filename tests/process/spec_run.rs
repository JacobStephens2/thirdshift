use super::*;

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
    scenario.spec_has_tickets(7, &[(8, &[])]);
    scenario.agent_does_for(8, &agent_lands_ticket(8, "issue-7"));
    scenario.agent_does_for(7, "true");
    scenario.origin_has_commit("main", "check", "#!/bin/sh\necho built-in spec hold\nexit 1\n", "Add check");
    scenario.user_config_is("[merge]\nself_merge_check = { \"acme/widgets\" = \"check\" }\n");

    let result = scenario.run(&["merge", &scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(result.stderr.contains("built-in spec hold"), "{}", result.stderr);
    assert_eq!(pr_from(&scenario, "issue-8")["state"], "MERGED");
    assert_eq!(pr_from(&scenario, "issue-7")["state"], "OPEN");
    assert_eq!(pr_from(&scenario, "issue-7")["isDraft"], false);
    assert!(scenario.issue_labels(7).is_empty());
}
