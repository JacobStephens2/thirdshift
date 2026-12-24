//! Shared machine-local Quota waits, Pass admission and running Command recovery.
use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::GitHub;

pub(crate) mod command;
mod identity;
mod store;
#[cfg(test)]
mod tests;
pub(crate) mod wait;

pub(crate) use store::QuotaWait;
use store::Store;
pub(crate) use store::{lock_exclusive, try_lock_exclusive};

pub(super) fn default_host() -> String {
    identity::host(&[])
}

/// An ordinary successful call can refresh a remembered App's last use.
/// It takes a separate identity response from GitHub to add an App.
pub(super) fn record_app_use(args: &[&str]) {
    let host = identity::host(args);
    let lookup = Store::machine().and_then(|store| identity::cached(&store, &host));
    if let Ok(Some(identity)) = lookup
        && let Some(login) = identity.app_login
        && let Err(error) = super::trusted_apps::used(&host, &login)
    {
        crate::progress::step(format_args!("warning: {error:#}"));
    }
}

/// Passes and Commands leave this much of each resource for the Day shift.
const RESERVE: u64 = 500;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Policy {
    RecordOnly,
    WaitOnLimit,
    Scoring,
}

impl Policy {
    pub(super) fn can_wait(self) -> bool {
        self != Self::RecordOnly
    }

    fn allows_viewer_without_probe(self) -> bool {
        self != Self::Scoring
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Resource {
    Core,
    Graphql,
}

impl Resource {
    fn name(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Graphql => "graphql",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Quota {
    remaining: u64,
    reset_at: DateTime<Utc>,
}

impl Quota {
    pub(super) fn graphql(json: &Value) -> Result<Self> {
        let reset_at = json["resetAt"]
            .as_str()
            .context("GitHub quota has no resetAt")?;
        Ok(Self {
            remaining: json["remaining"]
                .as_u64()
                .context("GitHub quota has no remaining")?,
            reset_at: DateTime::parse_from_rfc3339(reset_at)
                .context("invalid GitHub quota resetAt")?
                .with_timezone(&Utc),
        })
    }

    fn rest(json: &Value) -> Result<Self> {
        let reset = json["reset"]
            .as_i64()
            .context("GitHub quota has no reset")?;
        Ok(Self {
            remaining: json["remaining"]
                .as_u64()
                .context("GitHub quota has no remaining")?,
            reset_at: DateTime::from_timestamp(reset, 0).context("invalid GitHub quota reset")?,
        })
    }

    fn reserve_available(&self) -> bool {
        self.remaining >= RESERVE
    }

    fn low(&self, now: DateTime<Utc>) -> bool {
        !self.reserve_available() && self.reset_at > now
    }

    fn pass_reason(&self, resource: Resource) -> String {
        format!(
            "GitHub Quota wait until {} ({}: {} left)",
            self.reset_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            resource.name(),
            self.remaining,
        )
    }
}

impl QuotaWait {
    /// One stable reason, held until the last depleted resource resets.
    pub fn pass_reason(waits: &[Self]) -> Option<String> {
        let wait = waits
            .iter()
            .filter(|wait| wait.reset_at() > Utc::now())
            .max_by_key(|wait| wait.reset_at())?;
        Some(wait.quota.pass_reason(wait.resource))
    }

    pub fn reset_at(&self) -> DateTime<Utc> {
        self.quota.reset_at
    }

    pub fn remaining(&self) -> u64 {
        self.quota.remaining
    }

    pub fn warning(waits: &[Self]) -> Option<String> {
        let reasons: Vec<_> = waits
            .iter()
            .filter(|wait| wait.reset_at() > Utc::now())
            .map(|wait| {
                let name = match wait.resource {
                    Resource::Graphql => "GraphQL points",
                    Resource::Core => "REST requests",
                };
                format!(
                    "{} {name} remaining (fewer than {RESERVE}); Inbox reads paused until {}",
                    wait.remaining(),
                    wait.reset_at().to_rfc3339_opts(SecondsFormat::Secs, true),
                )
            })
            .collect();
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }
}

impl GitHub {
    /// A known wait needs no probe. Non-quota probe failures fail open;
    /// exhaustion recorded by a failed probe still skips this Pass.
    pub(crate) fn pass_quota_wait(&self) -> Option<String> {
        if let Some(reason) = QuotaWait::pass_reason(&self.quota_waits().unwrap_or_default()) {
            return Some(reason);
        }
        // Admission records exhaustion and skips; only admitted Commands
        // wait and retry. Keep the probe's ordinary read-failure handling.
        let probe = Self {
            quota_policy: Policy::RecordOnly,
            ..self.clone()
        };
        if let Ok(quotas) = probe.current_quotas() {
            // Admission depends on GitHub's observation even when an
            // exhausted account cannot identify itself for shared storage.
            let reason = quotas
                .iter()
                .filter(|(_, quota)| quota.low(Utc::now()))
                .max_by_key(|(_, quota)| quota.reset_at)
                .map(|(resource, quota)| quota.pass_reason(*resource));
            for (resource, quota) in quotas {
                let _ = probe.observe_quota(resource, quota);
            }
            return reason;
        }
        QuotaWait::pass_reason(&self.quota_waits().unwrap_or_default())
    }

    // Quota probes deliberately bypass failure recording: learning a reset or
    // identity must never recursively probe another failure.
    fn quota_json(&self, args: &[&str]) -> Result<Value> {
        let output = self.raw_output_with_input(args, None)?;
        anyhow::ensure!(output.status.success(), "GitHub quota probe failed");
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    /// Read-only access for the Inbox and later GitHub callers. With a known
    /// identity this makes no GitHub calls, even across process restarts.
    pub(crate) fn quota_waits(&self) -> Result<Vec<QuotaWait>> {
        let host = default_host();
        self.quota_waits_for(&host)
    }

    pub(crate) fn quota_waits_for(&self, host: &str) -> Result<Vec<QuotaWait>> {
        let store = Store::machine()?;
        let host = host.to_ascii_lowercase();
        match identity::cached(&store, &host)? {
            Some(identity) => store.waiting(&identity.account, Utc::now()),
            None => Ok(Vec::new()),
        }
    }

    /// The login this machine's gh credentials act as on the default host,
    /// and whether that account is confirmed as a person or a GitHub App.
    /// Cached with the Quota wait's identity, so a known credential costs
    /// no GitHub call.
    pub(crate) fn acting_account(&self) -> Result<ActingAccount> {
        let store = Store::machine()?;
        let host = default_host();
        let identity = identity::resolve(self, &store, &host, || {
            self.quota_policy.allows_viewer_without_probe()
        })?;
        Ok(ActingAccount {
            confirmed: identity.confirmed_person || identity.app_login.is_some(),
            login: identity
                .app_login
                .unwrap_or_else(|| identity.account.login().to_owned()),
        })
    }

    pub(super) fn observe_quota(&self, resource: Resource, quota: Quota) -> Result<()> {
        let host = default_host();
        self.observe_quota_on(&host, resource, quota, || {
            self.quota_policy.allows_viewer_without_probe()
        })
    }

    fn observe_quota_on(
        &self,
        host: &str,
        resource: Resource,
        quota: Quota,
        allow_viewer: impl FnOnce() -> bool,
    ) -> Result<()> {
        let store = Store::machine()?;
        let identity = identity::resolve(self, &store, host, allow_viewer)?;
        store.observe(&identity.account, resource, quota, Utc::now())
    }

    /// Each Scoring GraphQL read checks the account's reserve. Use the shared
    /// observation if a fresh probe is unavailable, then fall back to the
    /// ordinary reactive handling if neither can establish a wait.
    pub(super) fn wait_for_graphql_reserve(&self, args: &[&str]) -> Result<()> {
        if !command::active() {
            return Ok(());
        }
        let host = identity::host(args);
        let resource = Resource::Graphql;
        let mut viewer_attempted = false;
        loop {
            let reset = match self
                .quota_probe(&host)
                .and_then(|json| Quota::rest(&json["resources"][resource.name()]))
            {
                Ok(quota) => {
                    let above_reserve = quota.remaining > RESERVE;
                    let reset =
                        (!above_reserve && quota.reset_at > Utc::now()).then_some(quota.reset_at);
                    // An uncached App may need GraphQL to identify itself.
                    // Leave room for that point and probe again if it was used.
                    let allow_viewer = !viewer_attempted && above_reserve;
                    let mut recheck = false;
                    self.record_observation(&host, resource, quota, || {
                        recheck = allow_viewer;
                        allow_viewer
                    });
                    if recheck {
                        viewer_attempted = true;
                        continue;
                    }
                    reset
                }
                Err(_) => self
                    .quota_waits_for(&host)
                    .unwrap_or_default()
                    .into_iter()
                    .find(|wait| wait.resource == resource)
                    .map(|wait| wait.reset_at()),
            };
            let Some(reset) = reset else { return Ok(()) };
            if !command::wait(reset, resource, self.interruption)? {
                return Ok(());
            }
        }
    }

    fn quota_probe(&self, host: &str) -> Result<Value> {
        self.quota_json(&["api", "rate_limit", "--hostname", host])
    }

    fn record_observation(
        &self,
        host: &str,
        resource: Resource,
        quota: Quota,
        allow_viewer: impl FnOnce() -> bool,
    ) {
        let low = quota.low(Utc::now());
        if self
            .observe_quota_on(host, resource, quota, allow_viewer)
            .is_err()
            && low
        {
            // A storage or identity failure must not prevent the wait.
            crate::progress::step("warning: could not record GitHub Quota wait");
        }
    }

    /// This endpoint reports both quotas and does not spend REST requests:
    /// https://docs.github.com/en/rest/rate-limit/rate-limit
    fn current_quotas(&self) -> Result<[(Resource, Quota); 2]> {
        let json = self.gh_json(&["api", "rate_limit"])?;
        Ok([
            (
                Resource::Graphql,
                Quota::rest(&json["resources"]["graphql"])?,
            ),
            (Resource::Core, Quota::rest(&json["resources"]["core"])?),
        ])
    }

    pub(crate) fn inbox_quotas(&self) -> Result<Vec<QuotaWait>> {
        for (resource, quota) in self.current_quotas()? {
            self.observe_quota(resource, quota)?;
        }
        self.quota_waits()
    }

    /// A probe with available reserve normally gives the caller an immediate
    /// retry. A repeated Scoring GraphQL rejection can outweigh that reading
    /// for this Command. The shared store still keeps the measured balance.
    pub(super) fn record_quota_failure(
        &self,
        args: &[&str],
        resource: Resource,
        repeated_scoring_rejection: bool,
    ) -> Option<DateTime<Utc>> {
        let host = identity::host(args);
        let json = self.quota_probe(&host).unwrap_or(Value::Null);
        let observed = &json["resources"][resource.name()];
        let quota = Quota {
            remaining: observed["remaining"].as_u64().unwrap_or(0),
            reset_at: observed["reset"]
                .as_i64()
                .and_then(|reset| DateTime::from_timestamp(reset, 0))
                .unwrap_or_else(|| Utc::now() + chrono::Duration::minutes(15)),
        };
        // A failed probe leaves no remaining count and so assumes exhaustion,
        // observed as a wait until the fallback reset. Below the reserve the
        // Command waits even for a reset just passed (to it plus the safety
        // minute), though only a future reset is recorded as a Quota wait.
        let reset = (!quota.reserve_available()
            || (repeated_scoring_rejection && quota.reset_at > Utc::now()))
        .then_some(quota.reset_at);
        self.record_observation(&host, resource, quota, || {
            self.quota_policy.allows_viewer_without_probe()
        });
        reset
    }
}

/// The account the credentials act as. `confirmed` is false while its type
/// is still unresolved, including a bare App name whose alias lookup failed.
pub(crate) struct ActingAccount {
    pub login: String,
    pub confirmed: bool,
}

impl ActingAccount {
    /// Whether `login` is this account. A bare login counts only once the
    /// account is confirmed, and only as that exact login. A confirmed App
    /// is `<app>[bot]`, not the person who holds the bare name, and a
    /// person's login is not `<login>[bot]`.
    pub(crate) fn matches_login(&self, login: &str) -> bool {
        if !self.confirmed && !login.to_ascii_lowercase().ends_with("[bot]") {
            return false;
        }
        login.eq_ignore_ascii_case(&self.login)
    }
}

pub(super) enum Limit {
    Primary(Resource),
    Secondary,
}

impl Limit {
    pub(super) fn of(args: &[&str], stderr: &[u8]) -> Option<Self> {
        let diagnostic = String::from_utf8_lossy(stderr).to_ascii_lowercase();
        if diagnostic.contains("secondary rate limit") || diagnostic.contains("abuse detection") {
            return Some(Self::Secondary);
        }
        if !(diagnostic.contains("api rate limit exceeded")
            || diagnostic.contains("api rate limit already exceeded")
            || diagnostic.contains("rate_limit_exceeded")
            || diagnostic.contains("rate_limited"))
        {
            return None;
        }
        let graphql = diagnostic.contains("graphql:")
            || args.starts_with(&["api", "graphql"])
            || args.first() != Some(&"api")
                && (diagnostic.contains("rate_limit_exceeded")
                    || diagnostic.contains("rate_limited"));
        Some(Self::Primary(if graphql {
            Resource::Graphql
        } else {
            Resource::Core
        }))
    }
}
