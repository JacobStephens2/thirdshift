//! Skill and Review checkout allocation, each run in a child with its own temp root.

use std::fs;
use std::path::Path;

use super::*;

const CHILD: &str = "THIRDSHIFT_SKILL_ALLOCATION_TEST";
const MISSING_COMMIT: &str = "1234567890123456789012345678901234567890";

/// Run the calling test again in a child whose temp root holds only its
/// fixtures, so allocation leftovers can be counted.
pub(super) fn ran_in_isolated_child(
    configure: impl FnOnce(&Path, &mut std::process::Command),
) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return false;
    }
    let root = tempfile::tempdir().unwrap();
    let name = std::thread::current().name().unwrap().to_string();
    // The launch fixture's empty clone warns, so judge only the child's status.
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", &name, "--nocapture"])
        .env(CHILD, "1")
        .env("TMPDIR", root.path());
    configure(root.path(), &mut command);
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

pub(super) fn shim_git(root: &Path, command: &mut std::process::Command, script: &str) {
    let real = std::process::Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    assert!(real.status.success());
    let real = std::str::from_utf8(&real.stdout).unwrap().trim();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    crate::test_support::write_executable(
        &bin.join("git"),
        &format!(
            "#!/bin/sh\nreal_git=$THIRDSHIFT_TEST_REAL_GIT\n{script}\nexec \"$real_git\" \"$@\"\n"
        ),
    );
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    command
        .env("PATH", path)
        .env("THIRDSHIFT_TEST_REAL_GIT", real);
}

fn allocations() -> Vec<String> {
    fs::read_dir(std::env::temp_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.starts_with("thirdshift-review-") || name.starts_with("thirdshift-skill-")
        })
        .collect()
}

#[test]
fn a_failed_skill_checkout_leaves_no_allocation_behind() {
    if ran_in_isolated_child(|_, _| {}) {
        return;
    }
    let (_temp, launch) = super::tests::launch_directory();

    assert!(SkillWorktree::at(&launch, MISSING_COMMIT).is_err());

    assert_eq!(allocations(), Vec::<String>::new());
}

#[test]
fn a_failed_review_checkout_leaves_no_allocation_behind() {
    if ran_in_isolated_child(|_, _| {}) {
        return;
    }
    let (_temp, launch) = super::tests::launch_directory();

    assert!(SkillWorktree::on_pull_request(&launch, "feature", MISSING_COMMIT).is_err());

    assert_eq!(allocations(), Vec::<String>::new());
    assert_eq!(local_head(&launch, "feature").unwrap(), None);
}

#[test]
fn a_branch_occupied_after_review_preflight_keeps_the_occupier_and_no_allocation() {
    if ran_in_isolated_child(|root, command| {
        // Occupy the branch once, between preflight and Git's add.
        shim_git(
            root,
            command,
            r#"if [ "$1 $2 $3" = 'worktree add -b' ] && [ ! -e "$TMPDIR/occupier" ]; then
    "$real_git" worktree add -q -b "$4" "$TMPDIR/occupier" "$6" || exit 97
fi"#,
        );
    }) {
        return;
    }
    let (_temp, launch) = super::tests::launch_directory();
    let start = launch.run(&["rev-parse", "HEAD"]).unwrap();

    let Err(error) = SkillWorktree::on_pull_request(&launch, "feature", &start) else {
        panic!("a branch occupied after preflight was acquired");
    };

    assert!(format!("{error:#}").contains("feature"), "{error:#}");
    assert_eq!(allocations(), Vec::<String>::new());
    let occupier = std::env::temp_dir().join("occupier");
    assert_eq!(
        Git::new(&occupier).run(&["rev-parse", "HEAD"]).unwrap(),
        start
    );
    assert_eq!(local_head(&launch, "feature").unwrap(), Some(start));
}

#[test]
fn review_advice_uses_the_registration_that_decided_admission() {
    if ran_in_isolated_child(|root, command| {
        shim_git(
            root,
            command,
            r#"if [ "$1 $2 $3 $4" = 'worktree list --porcelain -z' ]; then
    if [ ! -e "$TMPDIR/listed" ]; then
        touch "$TMPDIR/listed" || exit 97
    elif [ ! -e "$TMPDIR/occupier" ]; then
        "$real_git" worktree add -q "$TMPDIR/occupier" feature || exit 97
    fi
fi"#,
        );
    }) {
        return;
    }
    let (_temp, launch) = super::tests::launch_directory();
    let start = launch.run(&["rev-parse", "HEAD"]).unwrap();
    launch.run(&["branch", "feature", &start]).unwrap();
    launch
        .run(&[
            "commit",
            "--allow-empty",
            "-m",
            "Captured pull request head",
        ])
        .unwrap();
    let captured = launch.run(&["rev-parse", "HEAD"]).unwrap();
    let occupier = std::env::temp_dir().join("occupier");

    let first = SkillWorktree::pull_request_conflict(&launch, "feature", &captured)
        .unwrap()
        .expect("the unoccupied local branch differs from the captured head");
    let advice = format!("{:#}", first.error);
    assert!(
        advice.contains("the local branch feature differs from origin/feature"),
        "{advice}"
    );
    assert!(!advice.contains("Occupied checkout"), "{advice}");
    assert!(!occupier.exists());

    let second = SkillWorktree::pull_request_conflict(&launch, "feature", &captured)
        .unwrap()
        .expect("the branch now has an occupied checkout");
    let advice = format!("{:#}", second.error);
    assert!(
        advice.contains(&format!("Occupied checkout {}", occupier.display())),
        "{advice}"
    );
    assert_ne!(first.fingerprint, second.fingerprint);
    assert!(SkillWorktree::on_pull_request(&launch, "feature", &captured).is_err());
    assert_eq!(
        Git::new(occupier).run(&["rev-parse", "HEAD"]).unwrap(),
        start
    );
}

#[test]
fn a_branch_occupied_before_review_is_refused_before_allocation() {
    if ran_in_isolated_child(|_, _| {}) {
        return;
    }
    let (_temp, launch) = super::tests::launch_directory();
    let start = launch.run(&["rev-parse", "HEAD"]).unwrap();
    let occupier = std::env::temp_dir().join("occupier");
    launch
        .run(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            occupier.to_str().unwrap(),
        ])
        .unwrap();

    let Err(error) = SkillWorktree::on_pull_request(&launch, "feature", &start) else {
        panic!("an occupied branch was acquired");
    };

    assert!(
        format!("{error:#}").contains("Occupied checkout"),
        "{error:#}"
    );
    assert_eq!(allocations(), Vec::<String>::new());
    assert_eq!(local_head(&launch, "feature").unwrap(), Some(start));
}

#[test]
fn hook_work_from_a_failed_skill_or_review_checkout_survives() {
    if ran_in_isolated_child(|_, _| {}) {
        return;
    }
    let (temp, launch) = super::tests::launch_directory();
    let start = launch.run(&["rev-parse", "HEAD"]).unwrap();
    crate::test_support::write_executable(
        &temp.path().join("hooks/post-checkout"),
        "#!/bin/sh\necho hook work > hook.txt\nexit 1\n",
    );

    assert!(SkillWorktree::at(&launch, &start).is_err());
    assert!(SkillWorktree::on_pull_request(&launch, "feature", &start).is_err());

    let mut retained = allocations();
    retained.sort_by_key(|name| name.starts_with("thirdshift-review-"));
    assert!(
        retained.len() == 2
            && retained[0].starts_with("thirdshift-skill-")
            && retained[1].starts_with("thirdshift-review-"),
        "{retained:?}"
    );
    for name in retained {
        let path = std::env::temp_dir().join(name);
        assert_eq!(
            fs::read_to_string(path.join("hook.txt")).unwrap(),
            "hook work\n"
        );
    }
    assert_eq!(local_head(&launch, "feature").unwrap(), Some(start));
}

#[test]
fn successful_skill_and_review_checkouts_are_cleaned_up() {
    if ran_in_isolated_child(|_, _| {}) {
        return;
    }
    let (_temp, launch) = super::tests::launch_directory();
    let start = launch.run(&["rev-parse", "HEAD"]).unwrap();

    drop(SkillWorktree::at(&launch, &start).unwrap());
    drop(SkillWorktree::on_pull_request(&launch, "feature", &start).unwrap());

    assert_eq!(allocations(), Vec::<String>::new());
}
