//! Own an add's partial effects while its caller holds the acquisition lock.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::ownership::{self, Checkout, Directory, RetainedReview, remove_local_ref};
use super::skill::ReviewConflict;
use super::{index_hides_tracked_work, local_head};
use crate::git::Git;

pub(super) fn add(
    launch: &Git,
    branch: Option<&str>,
    path: &Path,
    start: &str,
) -> Result<super::ownership::Checkout> {
    let _refs_lock = launch.lock_worktree_refs()?;
    acquire(launch, branch, path, start, false)
}

/// Review cleanup owns a branch it created, but never a pre-existing local
/// branch. Sample that ownership under the same lock as acquisition.
pub(super) fn add_review(
    launch: &Git,
    branch: &str,
    path: &Path,
    start: &str,
) -> Result<super::ownership::Checkout> {
    let _refs_lock = launch.lock_worktree_refs()?;
    acquire(launch, Some(branch), path, start, true)
}

pub(super) fn recover_pull_request(
    launch: &Git,
    branch: &str,
    start: &str,
) -> Result<Option<Checkout>> {
    let _refs_lock = launch.lock_worktree_refs()?;
    match inspect_review(launch, branch, start)? {
        ReviewAdmission::Available => Ok(None),
        ReviewAdmission::Retained(retained) => retained.clean(launch).map(Some),
        ReviewAdmission::Conflict { error, .. } => Err(error),
    }
}

/// The caller holds the Worktree and refs locks. Only a Pass hashes conflicts.
pub(super) fn pull_request_conflict(
    launch: &Git,
    branch: &str,
    start: &str,
) -> Result<Option<ReviewConflict>> {
    match inspect_review(launch, branch, start)? {
        ReviewAdmission::Available | ReviewAdmission::Retained(_) => Ok(None),
        ReviewAdmission::Conflict {
            error,
            occupied,
            local,
        } => {
            let fingerprint = ownership::conflict_fingerprint(
                branch,
                start,
                &error,
                occupied.as_ref(),
                local.as_deref(),
            );
            Ok(Some(ReviewConflict { fingerprint, error }))
        }
    }
}

enum ReviewAdmission {
    Available,
    Retained(Box<RetainedReview>),
    Conflict {
        error: anyhow::Error,
        occupied: Option<Registration>,
        local: Option<String>,
    },
}

/// Inspect and explain the same registration and local ref under both locks.
fn inspect_review(launch: &Git, branch: &str, start: &str) -> Result<ReviewAdmission> {
    let mut entries = registrations(launch)?;
    let local = local_head(launch, branch)?;
    let reference = format!("refs/heads/{branch}");
    let occupied = entries
        .iter()
        .position(|entry| entry.branch.as_deref() == Some(&reference));
    if let Some(index) = occupied {
        let entry = &entries[index];
        let retained = RetainedReview::inspect(launch, entry, branch, local.as_deref(), start)
            .and_then(|retained| {
                entry.require_sole_checkout(&entries)?;
                Ok(retained)
            });
        return match retained {
            Ok(retained) => Ok(ReviewAdmission::Retained(Box::new(retained))),
            Err(error) => {
                let error = super::advice::occupied_advice_from(
                    launch,
                    branch,
                    &entry.path,
                    error,
                    &entries,
                );
                Ok(ReviewAdmission::Conflict {
                    error,
                    occupied: Some(entries.swap_remove(index)),
                    local,
                })
            }
        };
    }
    match super::check_local_branch(branch, local.as_deref(), Some(start)) {
        Ok(()) => Ok(ReviewAdmission::Available),
        Err(error) => Ok(ReviewAdmission::Conflict {
            error: super::advice::local_branch_advice_with(
                launch,
                error,
                super::Retry::OriginalCommand,
                || Ok(entries),
            ),
            occupied: None,
            local,
        }),
    }
}

fn acquire(
    launch: &Git,
    branch: Option<&str>,
    path: &Path,
    start: &str,
    preserve_existing_branch: bool,
) -> Result<super::ownership::Checkout> {
    let mut owner = Acquisition::inspect(launch, branch, path, start)?;
    let mut args = vec!["worktree", "add"];
    match branch {
        Some(branch) if owner.branch_before.is_none() => args.extend(["-b", branch]),
        Some(_) => {}
        None => args.push("--detach"),
    }
    args.extend([
        path.to_str().context("worktree path is not UTF-8")?,
        if owner.branch_before.is_some() {
            // Worktree add attaches only a short local branch name; a
            // qualified ref makes Git detach instead. Inspections use the
            // qualified ref and the pinned commit throughout.
            branch.context("missing Issue branch")?
        } else {
            start
        },
    ]);
    // Arm before the first possible mutation, including unwinding in Git.
    owner.armed = true;
    match launch.run(&args).and_then(|_| {
        owner.capture_checkout(launch)?;
        if branch.is_none() || preserve_existing_branch {
            owner.publication.publish(
                launch,
                owner.checkout.captured()?,
                start,
                owner.branch_before.is_some(),
            )?;
        }
        Ok(())
    }) {
        Ok(()) => {
            owner.armed = false;
            match std::mem::replace(&mut owner.checkout, CheckoutCapture::Unattempted) {
                CheckoutCapture::Complete(mut checkout) => {
                    if preserve_existing_branch && owner.branch_before.is_some() {
                        checkout.preserve_local_branch();
                    }
                    Ok(checkout)
                }
                CheckoutCapture::Unattempted | CheckoutCapture::Incomplete => {
                    bail!("missing captured checkout")
                }
            }
        }
        Err(cause) => {
            let retained = owner.recover();
            owner.armed = false;
            let error = if retained.is_empty() {
                cause
            } else {
                AcquisitionFailure { cause, retained }.into()
            };
            Err(super::advice::occupied_advice(launch, branch, path, error))
        }
    }
}

struct Acquisition<'a> {
    launch: &'a Git,
    path: &'a Path,
    branch: Option<&'a str>,
    start: &'a str,
    path_existed: bool,
    registration_path: PathBuf,
    registered_before: bool,
    branch_before: Option<String>,
    common: Directory,
    checkout: CheckoutCapture,
    publication: super::ownership::Publication,
    armed: bool,
}

impl<'a> Acquisition<'a> {
    fn inspect(
        launch: &'a Git,
        branch: Option<&'a str>,
        path: &'a Path,
        start: &'a str,
    ) -> Result<Self> {
        path.to_str().context("worktree path is not UTF-8")?;
        let common = Directory::open(launch.common_dir()?.canonicalize()?)?;
        let path_existed = path_exists(path)?;
        let registration_path = if path_existed {
            path.canonicalize()
                .with_context(|| format!("cannot resolve {} before adding", path.display()))?
        } else {
            path.to_path_buf()
        };
        let registered_before = registrations(launch)?
            .iter()
            .any(|entry| entry.path == registration_path);
        let branch_before = branch
            .map(|branch| local_head(launch, branch))
            .transpose()?
            .flatten();
        common.verify_repository(launch)?;
        if let Some(branch) = branch {
            super::check_local_branch(branch, branch_before.as_deref(), Some(start)).map_err(
                |error| super::local_branch_advice(launch, error, super::Retry::OriginalCommand),
            )?;
        }
        Ok(Self {
            launch,
            path,
            branch,
            start,
            path_existed,
            registration_path,
            registered_before,
            branch_before,
            common,
            checkout: CheckoutCapture::Unattempted,
            publication: super::ownership::Publication::default(),
            armed: false,
        })
    }

    fn capture_checkout(&mut self, launch: &Git) -> Result<()> {
        // Retain incomplete capture even during unwinding: it cannot grant
        // a replacement a fresh identity on entry to recovery.
        self.checkout = CheckoutCapture::Incomplete;
        let checkout = Checkout::capture(launch, self.path, self.branch)?;
        self.checkout = CheckoutCapture::Complete(checkout);
        Ok(())
    }

    fn recover(&mut self) -> Vec<String> {
        let launch = self.launch.completion();
        Recovery {
            acquisition: self,
            launch,
        }
        .run()
    }
}

enum CheckoutCapture {
    Unattempted,
    Incomplete,
    Complete(Checkout),
}

impl CheckoutCapture {
    fn captured(&self) -> Result<&Checkout> {
        match self {
            Self::Complete(checkout) => Ok(checkout),
            Self::Unattempted | Self::Incomplete => {
                bail!("checkout ownership capture is incomplete; current head unknown")
            }
        }
    }
}

/// Recovery alone owns clean-only authority and the verified checkout outcome.
/// Both caller locks remain held; outside writers still require fresh checks.
struct Recovery<'a, 'repo> {
    acquisition: &'a mut Acquisition<'repo>,
    launch: Git,
}

#[derive(Clone, Copy)]
enum CheckoutOutcome {
    NoEffect,
    Removed,
}

impl Recovery<'_, '_> {
    fn run(&mut self) -> Vec<String> {
        let mut retained = Vec::new();
        let outcome = match self.recover_checkout() {
            Ok(outcome) => Some(outcome),
            Err(error) => {
                retained.push(self.checkout_diagnostic(&error));
                None
            }
        };
        let owner = &self.acquisition;
        if let Some(branch) = owner.branch.filter(|_| owner.branch_before.is_none())
            && let Err(error) = self.recover_branch(branch, outcome)
        {
            retained.push(format!(
                "retaining local branch {branch} for {} (expected head {}): {error:#}",
                owner.path.display(),
                owner.start,
            ));
        }
        // Even an already-absent ref grants no permission to hide a changed
        // checkout outcome. Report resources that appeared during ref inspection.
        if let Some(outcome) = outcome
            && let Err(error) = self
                .verify_outcome(outcome)
                .context("final checkout outcome is uncertain; current checkout head unknown")
        {
            retained.push(self.checkout_diagnostic(&error));
        }
        retained
    }

    fn checkout_diagnostic(&self, error: &anyhow::Error) -> String {
        let owner = &self.acquisition;
        format!(
            "retaining checkout {} (expected {} at {}): {error:#}",
            owner.path.display(),
            owner.branch.unwrap_or("detached HEAD"),
            owner.start,
        )
    }

    fn verify_repository(&self) -> Result<()> {
        self.acquisition.common.verify_repository(&self.launch)
    }

    fn recover_checkout(&mut self) -> Result<CheckoutOutcome> {
        self.verify_repository().context("current head unknown")?;
        self.acquisition.publication.remove_artifacts()?;
        let entries = registrations(&self.launch)
            .context("cannot inspect registrations; current head unknown")?;
        self.verify_repository()?;
        let owner = &mut self.acquisition;
        let Some(entry) = entries
            .iter()
            .find(|entry| entry.path == owner.registration_path)
        else {
            self.verify_outcome(CheckoutOutcome::NoEffect)?;
            return Ok(CheckoutOutcome::NoEffect);
        };
        let identity = format!(
            "on {} at {}",
            entry.branch.as_deref().unwrap_or(if entry.detached {
                "detached HEAD"
            } else {
                "unknown identity"
            }),
            entry.head.as_deref().unwrap_or("unknown head"),
        );
        let mut capture = || -> Result<()> {
            if owner.path_existed || owner.registered_before {
                bail!("path or registration existed before this add");
            }
            if entry.locked {
                bail!("checkout is locked");
            }
            let reference = owner.branch.map(|branch| format!("refs/heads/{branch}"));
            if entry.branch != reference || entry.detached != owner.branch.is_none() {
                bail!("unexpected checkout identity");
            }
            if entry.head.as_deref() != Some(owner.start) {
                bail!("checkout HEAD changed from the sampled {}", owner.start);
            }
            if matches!(owner.checkout, CheckoutCapture::Unattempted) {
                owner.capture_checkout(&self.launch)?;
            }
            owner.checkout.captured()?;
            Ok(())
        };
        capture().context(identity.clone())?;
        self.launch
            .run_transition(
                &[
                    "worktree",
                    "remove",
                    self.acquisition
                        .path
                        .to_str()
                        .context("worktree path is not UTF-8")?,
                ],
                || self.verify_clean_checkout(),
                |result| {
                    if result.as_ref().is_ok_and(|output| output.status.success()) {
                        self.verify_outcome(CheckoutOutcome::Removed).map(|_| ())
                    } else {
                        self.verify_clean_checkout()
                    }
                },
            )
            .context(identity)?;
        Ok(CheckoutOutcome::Removed)
    }

    fn verify_clean_checkout(&self) -> Result<()> {
        self.verify_repository()?;
        let owner = &self.acquisition;
        let checkout = owner.checkout.captured()?;
        let head = checkout.inspect(&self.launch)?;
        if head != owner.start {
            bail!(
                "checkout HEAD changed from the sampled {} to {head}",
                owner.start
            );
        }
        let git = Git::new(owner.path).completion();
        // Hidden index entries cannot establish absence of tracked work.
        let entries = git.run(&["-c", "core.fsmonitor=false", "ls-files", "-v", "-z"])?;
        if index_hides_tracked_work(&entries) {
            bail!("checkout has uncertain index flags that can hide tracked work");
        }
        if !git
            .run(&[
                "-c",
                "core.fsmonitor=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignored=matching",
                "--ignore-submodules=none",
            ])?
            .is_empty()
        {
            bail!("checkout contains work");
        }
        if git
            .run(&["submodule", "status", "--recursive"])?
            .lines()
            .any(|line| !line.starts_with('-'))
        {
            bail!("checkout contains initialized submodules");
        }
        let head = checkout.inspect(&self.launch)?;
        if head != owner.start {
            bail!(
                "checkout HEAD changed from the sampled {} to {head}",
                owner.start
            );
        }
        self.verify_repository()?;
        checkout.verify_directory_identity()
    }

    fn verify_outcome(&self, outcome: CheckoutOutcome) -> Result<Vec<Registration>> {
        self.verify_repository()?;
        let owner = &self.acquisition;
        let entries = match outcome {
            CheckoutOutcome::NoEffect => {
                if !matches!(owner.checkout, CheckoutCapture::Unattempted)
                    || owner.registered_before
                {
                    bail!("original checkout registration disappeared; head unknown");
                }
                let entries = registrations(&self.launch)?;
                if entries
                    .iter()
                    .any(|entry| entry.path == owner.registration_path)
                {
                    bail!("unexpected checkout registration appeared; head unknown");
                }
                entries
            }
            CheckoutOutcome::Removed => owner.checkout.captured()?.verify_removed(&self.launch)?,
        };
        self.verify_repository()?;
        self.verify_outcome_paths(outcome)?;
        Ok(entries)
    }

    fn verify_outcome_paths(&self, outcome: CheckoutOutcome) -> Result<()> {
        let owner = &self.acquisition;
        match outcome {
            CheckoutOutcome::NoEffect => {
                if !owner.path_existed && path_exists(owner.path)? {
                    bail!("unregistered path has uncertain ownership; head unknown");
                }
                Ok(())
            }
            CheckoutOutcome::Removed => owner.checkout.captured()?.verify_removed_paths(),
        }
    }

    fn recover_branch(&self, branch: &str, outcome: Option<CheckoutOutcome>) -> Result<()> {
        self.verify_repository().context("current head unknown")?;
        let Some(head) =
            local_head(&self.launch, branch).context("cannot inspect local ref; head unknown")?
        else {
            return self.verify_repository();
        };
        if head != self.acquisition.start {
            bail!(
                "head {head} changed from the sampled {}",
                self.acquisition.start
            );
        }
        let outcome = outcome.with_context(|| {
            format!("head {head}; checkout was retained or could not be inspected")
        })?;
        remove_local_ref(&self.launch, branch, self.acquisition.start, |expected| {
            self.verify_branch(branch, outcome, expected)
        })
    }

    fn verify_branch(
        &self,
        branch: &str,
        outcome: CheckoutOutcome,
        expected: Option<&str>,
    ) -> Result<()> {
        if self.acquisition.branch_before.is_some() {
            bail!("Issue branch existed before this add");
        }
        let unused = || -> Result<()> {
            let entries = self.verify_outcome(outcome)?;
            let reference = format!("refs/heads/{branch}");
            if let Some(entry) = entries
                .iter()
                .find(|entry| entry.branch.as_deref() == Some(&reference))
            {
                bail!(
                    "head {}; still registered at {}",
                    entry.head.as_deref().unwrap_or("unknown"),
                    entry.path.display()
                );
            }
            Ok(())
        };
        unused()?;
        let head =
            local_head(&self.launch, branch).context("cannot inspect local ref; head unknown")?;
        if head.as_deref() != expected {
            bail!(
                "local branch head changed (expected {}, observed {})",
                expected.unwrap_or("absent"),
                head.as_deref().unwrap_or("absent")
            );
        }
        // Ref observations must not authorize recreated paths or new attachments.
        unused()?;
        self.verify_repository()?;
        self.verify_outcome_paths(outcome)
    }
}

impl Drop for Acquisition<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Remain inside the caller's lock, use completion execution, and
        // never turn an acquisition panic into a second panic.
        let recovered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for message in self.recover() {
                let _ = writeln!(std::io::stderr(), "thirdshift: {message}");
            }
        }));
        if recovered.is_err() {
            let _ = writeln!(
                std::io::stderr(),
                "thirdshift: retaining checkout {} and {}: recovery panicked; current head unknown (expected {})",
                self.path.display(),
                self.branch.unwrap_or("detached HEAD"),
                self.start
            );
        }
    }
}

#[derive(Debug)]
struct AcquisitionFailure {
    cause: anyhow::Error,
    retained: Vec<String>,
}

impl std::fmt::Display for AcquisitionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}\n{}", self.cause, self.retained.join("\n"))
    }
}

impl std::error::Error for AcquisitionFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

fn path_exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("cannot inspect {}", path.display())),
    }
}

pub(super) struct Registration {
    pub(super) path: PathBuf,
    pub(super) head: Option<String>,
    pub(super) branch: Option<String>,
    pub(super) detached: bool,
    pub(super) locked: bool,
}

impl Registration {
    pub(super) fn require_sole_checkout(&self, entries: &[Self]) -> Result<()> {
        if let Some(branch) = &self.branch
            && let Some(other) = entries
                .iter()
                .find(|entry| entry.path != self.path && entry.branch.as_ref() == Some(branch))
        {
            bail!("{branch} is also checked out at {}", other.path.display());
        }
        Ok(())
    }
}

/// The registration, main checkout included, that has `branch` checked out.
pub(super) fn registration_on(launch: &Git, branch: &str) -> Result<Option<Registration>> {
    let reference = format!("refs/heads/{branch}");
    Ok(registrations(launch)?
        .into_iter()
        .find(|entry| entry.branch.as_deref() == Some(&reference)))
}

pub(super) fn registrations(launch: &Git) -> Result<Vec<Registration>> {
    let listing = launch.run(&["worktree", "list", "--porcelain", "-z"])?;
    if listing.contains('\u{fffd}') {
        bail!("worktree registration is not unambiguous UTF-8; head unknown");
    }
    let entries: Vec<_> =
        listing
            .split("\0\0")
            .filter(|record| !record.is_empty())
            .map(|record| {
                let mut fields = record.split('\0');
                let path = fields
                    .next()
                    .and_then(|field| field.strip_prefix("worktree "))
                    .context("cannot inspect worktree registration; head unknown")?;
                let mut entry = Registration {
                    path: PathBuf::from(path),
                    head: None,
                    branch: None,
                    detached: false,
                    locked: false,
                };
                let mut bare = false;
                for field in fields {
                    if let Some(head) = field.strip_prefix("HEAD ")
                        && entry.head.replace(head.to_string()).is_some()
                    {
                        bail!("cannot inspect registration: duplicate HEAD");
                    }
                    if let Some(branch) = field.strip_prefix("branch ")
                        && entry.branch.replace(branch.to_string()).is_some()
                    {
                        bail!("cannot inspect registration: duplicate branch");
                    }
                    entry.detached |= field == "detached";
                    entry.locked |= field == "locked" || field.starts_with("locked ");
                    bare |= field == "bare";
                }
                if !bare
                    && (entry.head.as_deref().is_none_or(|head| {
                        head.is_empty() || head.bytes().all(|byte| byte == b'0')
                    }) || entry.branch.is_some() == entry.detached)
                {
                    bail!(
                        "cannot inspect registration at {}: checkout identity or head unknown",
                        entry.path.display()
                    );
                }
                Ok(entry)
            })
            .collect::<Result<_>>()?;
    let mut paths = std::collections::HashSet::new();
    for entry in &entries {
        if !paths.insert(&entry.path) {
            bail!(
                "cannot inspect duplicate registration at {}",
                entry.path.display()
            );
        }
    }
    // Git omits damaged administrative directories (e.g. a missing gitdir).
    // An incomplete listing cannot prove that a branch is unused.
    let admin = launch.common_dir()?.join("worktrees");
    let count = match std::fs::read_dir(&admin) {
        Ok(dirs) => {
            let mut count = 0;
            for dir in dirs {
                let dir = dir?;
                if !dir.file_type()?.is_dir() {
                    bail!(
                        "cannot inspect worktree administration at {}",
                        dir.path().display()
                    );
                }
                count += 1;
            }
            count
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", admin.display()));
        }
    };
    if entries.len() != count + 1 {
        bail!(
            "cannot inspect every registration in {}; checkout path and head unknown",
            admin.display()
        );
    }
    Ok(entries)
}
