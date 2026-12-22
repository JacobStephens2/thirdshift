//! A reservation expires only on local proof of death, never on age.
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{git::Git, issue::Repo, logs::process_identity, progress};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Owner {
    pub host: Option<String>,
    pub launch: Option<String>,
    pub process: Option<u32>,
    pub started: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    process_identity: Option<String>,
}

impl Owner {
    fn parse(message: &str) -> Self {
        // Duplicated or malformed fields cannot establish ownership.
        let field = |name: &str| {
            let prefix = format!("{name}:");
            let mut values = message
                .lines()
                .filter_map(|line| line.strip_prefix(&prefix));
            let value = values.next()?.strip_prefix(' ')?.trim();
            (values.next().is_none() && !value.is_empty()).then(|| value.to_owned())
        };
        Self {
            host: field("Host"),
            launch: field("Launch"),
            process: field("Process").and_then(|pid| pid.parse().ok()),
            started: field("Started"),
            process_identity: field("Process identity"),
        }
    }

    pub(super) fn started(&self) -> Option<DateTime<Utc>> {
        let value = self.started.as_deref()?;
        DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|time| time.with_timezone(&Utc))
            .or_else(|| {
                chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f UTC")
                    .ok()
                    .map(|time| time.and_utc())
            })
    }

    pub(super) fn testable(&self, host: Option<&str>) -> bool {
        self.local_pid(host).is_some() && self.identity().is_some()
    }

    fn local_pid(&self, host: Option<&str>) -> Option<u32> {
        let host = host.filter(|host| *host != "unknown" && !host.is_empty())?;
        (self.host.as_deref() == Some(host)).then_some(())?;
        self.process
            .filter(|pid| (1..=i32::MAX as u32).contains(pid))
    }

    fn identity(&self) -> Option<process_identity::Identity> {
        self.process_identity.as_deref()?.parse().ok()
    }

    fn orphaned(&self, processes: &impl Processes) -> bool {
        let Some(pid) = self.local_pid(processes.host().as_deref()) else {
            return false;
        };
        let Some(owner) = self.identity() else {
            return self.started().is_some() && matches!(processes.exists(pid), Ok(false));
        };
        if matches!(processes.exists(pid), Ok(false)) {
            return true;
        }
        let Ok(boot_id) = processes.boot_id() else {
            return false;
        };
        boot_id != owner.boot_id
            || (matches!(processes.start_ticks(pid), Ok(ticks) if ticks != owner.start_ticks)
                && matches!(processes.same_time_namespace(pid), Ok(true)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Observation {
    pub reference: String,
    pub sha: String,
    pub owner: Owner,
}

impl Observation {
    pub(super) fn read(git: &Git, reference: &str, sha: &str) -> Result<Self> {
        ensure!(
            valid_ref(reference) && valid_sha(sha),
            "invalid reservation ref or SHA"
        );
        // Fetch the observed object, not a newer owner, and create no tracking ref.
        git.run(&[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "origin",
            sha,
        ])?;
        let message = git.run(&["show", "-s", "--format=%B", sha])?;
        Ok(Self {
            reference: reference.into(),
            sha: sha.into(),
            owner: Owner::parse(&message),
        })
    }

    pub(super) fn blocking(&self, repo: &str) -> String {
        match self.reference.as_str() {
            "refs/heads/thirdshift/pickup/ci-red" => format!(
                "Fix run Passes on {repo} skip their Base branch CI step; Pickup cannot file CI-red Tickets"
            ),
            "refs/thirdshift/reservations/release" => format!("Release run Passes on {repo} skip"),
            reference if reference.starts_with("refs/thirdshift/reservations/") => format!(
                "Review and Fix runs on {repo} cannot take PR #{}",
                reference.rsplit('/').next().unwrap_or_default()
            ),
            reference => format!(
                "Pickup and Triage Passes on {repo} cannot take issue #{}; linked PRs wait for review",
                reference.rsplit('/').next().unwrap_or_default()
            ),
        }
    }
}

fn valid_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn valid_ref(reference: &str) -> bool {
    let numbered =
        |value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    reference
        .strip_prefix("refs/heads/thirdshift/pickup/")
        .is_some_and(|tail| tail == "ci-red" || numbered(tail))
        || reference
            .strip_prefix("refs/thirdshift/reservations/")
            .is_some_and(|tail| tail == "release" || numbered(tail))
}

pub(super) fn inventory(git: &Git) -> Result<Vec<(String, String)>> {
    let remote = git.run(&[
        "ls-remote",
        "--refs",
        "origin",
        "refs/heads/thirdshift/pickup/*",
        "refs/thirdshift/reservations/*",
    ])?;
    Ok(remote
        .lines()
        .filter_map(|line| {
            let (sha, reference) = line.split_once('\t')?;
            (valid_ref(reference) && valid_sha(sha)).then(|| (reference.into(), sha.into()))
        })
        .collect())
}

/// Shared Pass startup. Failed observations or leases only warn; work selection
/// continues and still observes whichever reservations origin currently holds.
pub(crate) fn recover(git: &Git, repo: &Repo) {
    let result = (|| -> Result<()> {
        let observed = inventory(git)?;
        if let Err(error) = super::inbox::reconcile(git, repo, &observed) {
            event(
                repo,
                format!("warning: could not reconcile reservation observations: {error:#}"),
            );
        }
        let native = Native;
        for (reference, sha) in observed {
            let reservation = match Observation::read(git, &reference, &sha) {
                Ok(reservation) => reservation,
                Err(error) => {
                    event(
                        repo,
                        format!("warning: could not inspect reservation {reference}: {error:#}"),
                    );
                    continue;
                }
            };
            if !reservation.owner.orphaned(&native) {
                continue;
            }
            let owner = &reservation.owner;
            let details = format!(
                "{reference} (Process: {}; Started: {}); {}",
                owner.process.unwrap(),
                owner.started.as_deref().unwrap_or_default(),
                reservation.blocking(&repo.slug())
            );
            match git.run(&[
                "push",
                "--no-verify",
                &format!("--force-with-lease={reference}:{sha}"),
                "origin",
                &format!(":{reference}"),
            ]) {
                Ok(_) => event(repo, format!("released orphaned reservation {details}")),
                Err(error) => event(
                    repo,
                    format!(
                        "warning: could not release orphaned reservation {details}; observed SHA {sha}; {error:#}"
                    ),
                ),
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        event(
            repo,
            format!("warning: could not check origin reservations: {error:#}"),
        );
    }
}

fn event(repo: &Repo, message: String) {
    crate::logs::activity_for(repo, &message);
    // Recovery must remain visible even when an idle Pass quiets its skips.
    crate::logs::show_held();
    progress::step(message);
}

pub(super) fn blocked(git: &Git, reference: &str, sha: &str) {
    let result = (|| -> Result<()> {
        let origin = git.run(&["config", "remote.origin.url"])?;
        let repo = Repo::of_origin(&origin).context("reservation origin is not GitHub")?;
        let observation = Observation::read(git, reference, sha)?;
        super::inbox::blocked(git, &repo, observation)
    })();
    if let Err(error) = result {
        progress::warn(
            &error,
            format_args!("could not keep blocked reservation {reference}"),
        );
    }
}

trait Processes {
    fn host(&self) -> Option<String>;
    fn exists(&self, pid: u32) -> Result<bool>;
    fn boot_id(&self) -> Result<String>;
    fn start_ticks(&self, pid: u32) -> Result<u64>;
    fn same_time_namespace(&self, pid: u32) -> Result<bool>;
}

struct Native;

/// The same conservative local proof used to release origin reservations.
pub(crate) fn owner_is_dead(
    host: Option<String>,
    process: u32,
    started: String,
    process_identity: Option<String>,
) -> bool {
    Owner {
        host,
        launch: None,
        process: Some(process),
        started: Some(started),
        process_identity,
    }
    .orphaned(&Native)
}

impl Processes for Native {
    fn host(&self) -> Option<String> {
        crate::host::name()
    }

    fn exists(&self, pid: u32) -> Result<bool> {
        // A hidden /proc entry can look absent. Only ESRCH establishes absence.
        // SAFETY: signal zero checks one positive PID without sending a signal.
        if unsafe { libc::kill(pid as i32, 0) } == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(error.into())
        }
    }

    fn boot_id(&self) -> Result<String> {
        process_identity::boot_id()
    }

    fn start_ticks(&self, pid: u32) -> Result<u64> {
        process_identity::start_ticks(pid)
    }

    fn same_time_namespace(&self, pid: u32) -> Result<bool> {
        // Linux adds the reader's time namespace offset to the reported ticks.
        let reader = std::fs::read_link("/proc/self/ns/time")?;
        let owner = std::fs::read_link(format!("/proc/{pid}/ns/time"))?;
        Ok(reader == owner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT: &str = "9265d3ff-46ed-4d31-905c-3ebc43048758";
    const OTHER_BOOT: &str = "33b2e274-622e-44cd-b96c-94890dbe77b5";
    const LEGACY: &str = "Host: local\nProcess: 42\nStarted: 2026-11-17 12:00:00 UTC";

    struct Probe {
        exists: Option<bool>,
        boot: Option<&'static str>,
        ticks: Option<u64>,
        same_time_namespace: Option<bool>,
    }

    impl Processes for Probe {
        fn host(&self) -> Option<String> {
            Some("local".into())
        }
        fn exists(&self, _: u32) -> Result<bool> {
            self.exists.context("failed PID probe")
        }
        fn boot_id(&self) -> Result<String> {
            self.boot.map(str::to_owned).context("unreadable boot ID")
        }
        fn start_ticks(&self, _: u32) -> Result<u64> {
            self.ticks.context("unreadable process stat")
        }
        fn same_time_namespace(&self, _: u32) -> Result<bool> {
            self.same_time_namespace
                .context("unreadable time namespace")
        }
    }

    #[test]
    fn only_local_proof_of_death_allows_recovery() {
        let owner = Owner::parse(&format!("{LEGACY}\nProcess identity: {BOOT}:120"));
        for (exists, boot, ticks, orphaned) in [
            (Some(true), Some(BOOT), Some(120), false),
            (Some(true), Some(BOOT), Some(130), true),
            (Some(true), Some(OTHER_BOOT), None, true),
            (Some(false), None, None, true),
            (None, None, None, false),
            (Some(true), None, Some(130), false),
            (Some(true), Some(BOOT), None, false),
        ] {
            assert_eq!(
                owner.orphaned(&Probe {
                    exists,
                    boot,
                    ticks,
                    same_time_namespace: Some(true),
                }),
                orphaned,
                "exists {exists:?}, boot {boot:?}, ticks {ticks:?}"
            );
        }
    }

    #[test]
    fn a_legacy_owner_requires_a_positively_missing_pid() {
        let owner = Owner::parse(LEGACY);
        for (exists, orphaned) in [(Some(false), true), (Some(true), false), (None, false)] {
            assert_eq!(
                owner.orphaned(&Probe {
                    exists,
                    boot: Some(OTHER_BOOT),
                    ticks: Some(130),
                    same_time_namespace: Some(true),
                }),
                orphaned
            );
        }
    }

    #[test]
    fn ambiguous_owner_fields_cannot_establish_death() {
        for message in [
            "Process: 42\nStarted: 2026-11-17T12:00:00Z",
            "Host: remote\nProcess: 42\nStarted: 2026-11-17T12:00:00Z",
            "Host: local\nStarted: 2026-11-17T12:00:00Z",
            "Host: local\nProcess: 42\nStarted: malformed",
            "Host: local\nHost: remote\nProcess: 42\nStarted: 2026-11-17T12:00:00Z",
            "Host: local\nProcess: 0\nStarted: 2026-11-17T12:00:00Z",
            "Host: local\nProcess: 4294967295\nStarted: 2026-11-17T12:00:00Z",
        ] {
            assert!(
                !Owner::parse(message).orphaned(&Probe {
                    exists: Some(false),
                    boot: Some(OTHER_BOOT),
                    ticks: None,
                    same_time_namespace: Some(true),
                }),
                "{message}"
            );
        }
    }

    #[test]
    fn malformed_or_duplicated_identities_cannot_establish_pid_reuse_or_reboot() {
        for identity in [
            "invalid:120".to_owned(),
            format!("{BOOT}:invalid"),
            format!("{BOOT}:120\nProcess identity: {BOOT}:120"),
        ] {
            let owner = Owner::parse(&format!("{LEGACY}\nProcess identity: {identity}"));
            assert!(
                !owner.orphaned(&Probe {
                    exists: Some(true),
                    boot: Some(OTHER_BOOT),
                    ticks: Some(130),
                    same_time_namespace: Some(true),
                }),
                "{identity}"
            );
        }
    }

    #[test]
    fn a_blank_duplicate_identity_is_not_proof_of_death() {
        let owner = Owner::parse(&format!(
            "{LEGACY}\nProcess identity: {BOOT}:120\nProcess identity:"
        ));
        assert!(!owner.orphaned(&Probe {
            exists: Some(true),
            boot: Some(OTHER_BOOT),
            ticks: Some(130),
            same_time_namespace: Some(true),
        }));
    }

    #[test]
    fn different_or_unknown_time_namespaces_cannot_prove_pid_reuse() {
        let owner = Owner::parse(&format!("{LEGACY}\nProcess identity: {BOOT}:120"));
        for same_time_namespace in [Some(false), None] {
            let probe = Probe {
                exists: Some(true),
                boot: Some(BOOT),
                ticks: Some(130),
                same_time_namespace,
            };
            assert!(
                !owner.orphaned(&probe),
                "namespace match: {:?}",
                probe.same_time_namespace
            );
        }
    }

    #[test]
    fn native_probe_distinguishes_a_reaped_process_from_this_live_process() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!Native.exists(pid).unwrap());
        assert!(Native.exists(std::process::id()).unwrap());
        assert!(Native.start_ticks(std::process::id()).is_ok());
    }
}
