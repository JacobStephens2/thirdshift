//! What a run is asked: its command's flags, and, for whatever the command
//! says nothing about, the User config. The argument parser fills in the
//! [`Flags`] as the command gave them; what they come to, for each kind of
//! run, is its [`Asks`].

use std::num::NonZeroUsize;

use crate::args;
use crate::base_fix::BaseFixAsk;
use crate::child_run::{self, Given};
use crate::config::{EmailSettings, UserConfig};
use crate::harness::{self, Choice};
use crate::issue::IssueUrl;
use crate::notification::NotificationAsk;
use crate::run::Goal;

/// An explicit Command choice about the repository's Self-merge check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfMergeCheckAsk {
    Require,
    Skip,
}

/// The flags a Run and a Pass share, as the command
/// gave them: each is none if the command said nothing about it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Flags {
    /// The goal `merge` or `no-merge` asked for.
    pub goal: Option<Goal>,
    pub self_merge_check: Option<SelfMergeCheckAsk>,
    /// What `email`, `email-unless-merged` or `no-email` asked for.
    pub email: Option<NotificationAsk>,
    /// How many Tickets a Spec run runs at once, as `parallel <n>` gave it.
    pub parallel: Option<NonZeroUsize>,
    /// What `base-fix` or `no-base-fix` asked for.
    pub base_fix: Option<BaseFixAsk>,
    /// What `security-fix` or `no-security-fix` asked for.
    pub security_fix: Option<crate::security::FixAsk>,
    /// What `security-close` or `no-security-close` asked for.
    pub security_close: Option<crate::security::CloseAsk>,
    /// What security-review or no-security-review asked for.
    pub security_review: Option<crate::security::review::Ask>,
    /// What `harness <name>`, `model <name>` and `effort <level>` asked for.
    pub harness: harness::Asked,
    /// Explicit named authors for an Issue URL run or a Pickup Pass.
    pub trust_authors: Vec<String>,
}

/// Everything a Run, or a Spec run, is asked, resolved.
#[derive(Debug, PartialEq, Eq)]
pub struct Asks {
    pub delivery_limits: crate::delivery::Limits,
    /// Explicit named authors for an Issue URL run or a Pickup Pass.
    pub trust_authors: Vec<String>,
    pub sign_off_hold: Option<crate::config::SignOffHold>,
    pub self_merge_check: Option<crate::self_merge_check::Check>,
    pub self_merge_check_override: Option<SelfMergeCheckAsk>,
    /// Whether it is a Merge run.
    pub goal: Goal,
    /// The logins that may supply a merge request when none was given.
    pub merge_label_from: Vec<String>,
    /// What it is asked about its Run notification.
    pub notification: NotificationAsk,
    /// How many Tickets a Spec run runs at once.
    pub tickets_at_once: NonZeroUsize,
    /// Whether the command asked for that with `parallel <n>`, rather than
    /// the User config deciding: only a Spec can be asked it.
    pub parallel_asked: bool,
    /// What it is asked about a Base fix.
    pub base_fix: BaseFixAsk,
    /// Whether a Security run may fix reproduced findings, passed to child Runs.
    pub security_fix: bool,
    /// Whether a merged Security fix may close its finding, passed to child Runs.
    pub security_close: bool,
    /// Whether Delivery runs the optional guidance Security review.
    pub security_review: bool,
    /// Whether it first brings the Launch directory's checkout of the Base
    /// branch up to date with origin.
    pub launch_pull: bool,
    /// The Harness, Model and Effort its sessions run on.
    pub harness: Choice,
    /// The command's explicit settings. A Spec run applies them to each
    /// Ticket before consulting its Issue route.
    pub harness_flags: harness::Asked,
    /// Whether a Spec Continuation can resolve named routes for its Tickets.
    pub has_issue_routes: bool,
    /// The Spec run's route if this Ticket's own route becomes unavailable.
    pub ticket_fallback: Option<Choice>,
    /// What its Security review, and its child Runs', run on instead of
    /// [`Asks::harness`], if anything: see [`Flags::security_review_harness`].
    pub security_review_harness: Option<Choice>,
    /// The configured default Harness to use if the Security review cannot start.
    pub security_review_default: Option<Choice>,
}

impl Asks {
    /// What the Run, or the Spec run, started on `issue`'s URL is asked: by
    /// `flags`, else by `config`. Where neither decided about a Base fix,
    /// the command that retries `issue` is the one on its Issue URL with
    /// `flags`.
    pub fn of_run(issue: &IssueUrl, flags: &Flags, config: &UserConfig) -> Asks {
        let goal = Goal::from_flag(flags.goal, config.merge_always);
        let base_fix = flags.base_fix.clone().unwrap_or_else(|| {
            if config.base_fix {
                BaseFixAsk::Allow
            } else {
                let retry = args::retry_with_base_fix(issue, flags);
                BaseFixAsk::Undecided { retry }
            }
        });
        let harness = flags.harness(config);
        let merge_label_from = if flags.goal.is_none() && goal == Goal::ReadyForReview {
            config
                .merge_label_from
                .get(&issue.repo_slug().to_ascii_lowercase())
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Asks {
            goal,
            merge_label_from,
            delivery_limits: crate::delivery::Limits::default(),
            trust_authors: flags.trust_authors.clone(),
            sign_off_hold: config.sign_off_hold(&issue.repo()).cloned(),
            self_merge_check: flags.merge_check_for(&issue.repo(), config).cloned(),
            self_merge_check_override: flags.self_merge_check,
            notification: flags.notification(config),
            tickets_at_once: flags.parallel.unwrap_or(config.spec_parallel),
            parallel_asked: flags.parallel.is_some(),
            base_fix,
            security_fix: flags.security_fix_allowed(config),
            security_close: flags.security_close_allowed(config),
            security_review: flags.security_review(config),
            launch_pull: config.launch_pull,
            security_review_harness: flags.security_review_harness(config, &harness),
            security_review_default: flags
                .security_review(config)
                .then(|| Choice::of(&harness::Asked::default(), &config.harness)),
            harness,
            harness_flags: flags.harness.clone(),
            has_issue_routes: !config.issue_routes.is_empty(),
            ticket_fallback: None,
        }
    }

    /// What a child Run, a Ticket's Run in a Spec run or a Base fix, is
    /// asked, from what it was `given`: it is always a Merge run, sends no
    /// Run notification, leaves the Launch directory alone, and asks about a
    /// Base fix what it was given, running its sessions on the Harness,
    /// Model and Effort it was given. Neither its flags nor `config` decide
    /// any of that: those are for what started it. A Sign-off hold can apply
    /// to a Base fix. A Ticket lands into the Spec branch, whose changes
    /// reach sign-off on the Spec PR.
    pub fn of_child_run(issue: &IssueUrl, given: &Given, config: &UserConfig) -> Asks {
        Asks {
            goal: Goal::Merged,
            merge_label_from: Vec::new(),
            delivery_limits: given.asks.delivery_limits.clone(),
            trust_authors: vec![],
            sign_off_hold: match &given.kind {
                child_run::Kind::Ticket { .. } => None,
                child_run::Kind::BaseFix { .. } => config.sign_off_hold(&issue.repo()).cloned(),
            },
            self_merge_check: match &given.kind {
                child_run::Kind::Ticket { .. } => None,
                child_run::Kind::BaseFix { .. } => given.asks.self_merge_check.clone(),
            },
            self_merge_check_override: None,
            notification: NotificationAsk::Skip,
            tickets_at_once: config.spec_parallel,
            parallel_asked: false,
            base_fix: given.base_fix.clone(),
            security_fix: given.asks.security_fix,
            security_close: given.asks.security_close,
            security_review: given.asks.security_review,
            launch_pull: false,
            harness: given.asks.harness.clone(),
            harness_flags: harness::Asked::default(),
            has_issue_routes: false,
            ticket_fallback: given.asks.ticket_fallback.clone(),
            security_review_harness: given.asks.security_review_harness.clone(),
            security_review_default: given.asks.security_review_default.clone(),
        }
    }

    /// What the Spec run or Run an Architect run dispatches its Architect
    /// plan `plan` as is asked by the Architect run's `flags`, else by
    /// `config`: see [`Asks::dispatched`]. The command a Base fix is offered
    /// with retries the plan as a Run of its own: another Architect run
    /// would start a new review instead.
    pub fn of_architect_plan(plan: &IssueUrl, flags: &Flags, config: &UserConfig) -> Asks {
        Asks::dispatched(plan, flags, config)
    }

    /// What the Spec run or Run a Pickup run dispatches the Ready issue
    /// `issue` as is asked by the Pickup run's `flags`, else by `config`:
    /// see [`Asks::dispatched`]. `parallel` is ignored for an issue that is
    /// not a Spec, as `is_spec` says, since the command can't know which
    /// the Pickup run will take. It is left out of the command a Base fix is
    /// offered with too, which retries the issue as a Run of its own:
    /// another Pickup run needs a deliberate hand-back after the last
    /// Claim ended before it can take started work again.
    pub fn of_ready_issue(
        issue: &IssueUrl,
        is_spec: bool,
        flags: &Flags,
        config: &UserConfig,
    ) -> Asks {
        let flags = Flags {
            parallel: flags.parallel.filter(|_| is_spec),
            ..flags.clone()
        };
        Asks::dispatched(issue, &flags, config)
    }

    /// What the Spec run or Run that a Pass
    /// dispatches `issue` as is asked: what [`Asks::of_run`] would ask a Run
    /// started on the Issue URL with `flags`, except that it sends no Run
    /// notification of its own. The run that dispatched it sends the one, as
    /// [`Flags::notification`] asks.
    fn dispatched(issue: &IssueUrl, flags: &Flags, config: &UserConfig) -> Asks {
        Asks {
            notification: NotificationAsk::Skip,
            ..Asks::of_run(issue, flags, config)
        }
    }
}

impl Flags {
    pub(crate) fn merge_check_for<'a>(
        &self,
        repo: &crate::issue::Repo,
        config: &'a UserConfig,
    ) -> Option<&'a crate::self_merge_check::Check> {
        config
            .self_merge_check(repo)
            .filter(|_| self.self_merge_check != Some(SelfMergeCheckAsk::Skip))
    }

    pub(crate) fn requires_merge_check(&self) -> bool {
        self.self_merge_check == Some(SelfMergeCheckAsk::Require)
    }

    pub(crate) fn required_merge_check<'a>(
        &self,
        repo: &crate::issue::Repo,
        config: &'a UserConfig,
    ) -> anyhow::Result<Option<&'a crate::self_merge_check::Check>> {
        if !self.requires_merge_check() {
            return Ok(None);
        }
        config
            .self_merge_check(repo)
            .map(Some)
            .ok_or_else(|| MissingSelfMergeCheck(repo.slug()).into())
    }

    pub(crate) fn required_launch_merge_check<'a>(
        &self,
        config: &'a UserConfig,
    ) -> anyhow::Result<Option<&'a crate::self_merge_check::Check>> {
        if self.requires_merge_check() {
            self.required_merge_check(&crate::launch::repo()?, config)
        } else {
            Ok(None)
        }
    }
}

#[derive(Debug)]
pub(crate) struct MissingSelfMergeCheck(String);

impl std::fmt::Display for MissingSelfMergeCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "self-merge-check requires merge.self_merge_check for {}",
            self.0
        )
    }
}

impl std::error::Error for MissingSelfMergeCheck {}

impl Flags {
    /// Whether a Run with these flags runs a Security review: as
    /// `security-review` or `no-security-review` asked, else as `config`
    /// says.
    pub fn security_review(&self, config: &UserConfig) -> bool {
        self.security_review
            .map(|ask| ask == crate::security::review::Ask::Allow)
            .unwrap_or(config.security_review)
    }

    /// What the Security review of a run with these flags runs on, if not
    /// the Command's `harness`: `security.harness` in `config`, with that
    /// Harness's own Model and Effort, whatever the command's `harness`,
    /// `model` and `effort` words asked. None when no Security review is
    /// asked or `security.harness` is blank. A shared choice needs a
    /// separate Security choice only when routes are configured.
    pub fn security_review_harness(&self, config: &UserConfig, harness: &Choice) -> Option<Choice> {
        if !self.security_review(config) {
            return None;
        }
        security_review_choice(config, harness)
    }

    /// Whether a Security run may fix reproduced findings.
    pub fn security_fix_allowed(&self, config: &UserConfig) -> bool {
        match self.security_fix {
            Some(crate::security::FixAsk::Allow) => true,
            Some(crate::security::FixAsk::Forbid) => false,
            None => config.security_fix.unwrap_or(false),
        }
    }

    /// Whether a Security run whose fix merged may close the finding it
    /// fixed: as `security-close` or `no-security-close` asked, else as
    /// `config` says, defaulting to closing, and only when fixing is also allowed.
    pub fn security_close_allowed(&self, config: &UserConfig) -> bool {
        if !self.security_fix_allowed(config) {
            return false;
        }
        match self.security_close {
            Some(crate::security::CloseAsk::Allow) => true,
            Some(crate::security::CloseAsk::Forbid) => false,
            None => config.security_close.unwrap_or(true),
        }
    }
    /// Whether any flag here is for the Spec run or Run that a Pass
    /// dispatches: every one but `email`, `email-unless-merged` and `no-email`,
    /// which ask that run for its own Run notification.
    pub fn any_for_dispatched_run(&self) -> bool {
        let for_dispatched_run = Flags {
            email: None,
            ..self.clone()
        };
        for_dispatched_run != Flags::default()
    }

    /// What a run with these flags is asked about its own Run notification:
    /// what `email`, `email-unless-merged` or `no-email` asked for, else what
    /// `config` says, `email.unless_merged` with or without `email.always`
    /// asking as `email-unless-merged` does. It is a Run's ask, and a Pass's
    /// for the one notification it sends itself.
    pub fn notification(&self, config: &UserConfig) -> NotificationAsk {
        match (&self.email, &config.email) {
            (Some(asked), _) => asked.clone(),
            (
                None,
                EmailSettings {
                    unless_merged: true,
                    ..
                },
            ) => NotificationAsk::SendUnlessMerged(None),
            (None, EmailSettings { always: true, .. }) => NotificationAsk::Send(None),
            (None, _) => NotificationAsk::Skip,
        }
    }

    /// The Harness, Model and Effort a command with these flags runs its
    /// sessions on: each as its flag asked, else as `config` sets it, else
    /// the default. It is a Run's, and a Pass's
    /// for its own sessions as for the run it dispatches.
    pub fn harness(&self, config: &UserConfig) -> Choice {
        choice(&self.harness, config)
    }

    /// The Harness of a Security run: command, Security setting, default
    /// Harness, then Claude Code. Model and Effort follow the chosen Harness.
    pub fn security_harness(&self, config: &UserConfig) -> Choice {
        let settings = harness::Settings {
            default: config.security_harness.or(config.harness.default),
            ..config.harness.clone()
        };
        if config.security_harness.is_none() {
            return self.harness(config);
        }
        let mut choice = Choice::of(&self.harness, &settings);
        if self.harness.harness.is_none() {
            choice.chosen_by = harness::ChosenBy::SecurityConfig;
        }
        choice
    }

    /// The starting choice for a Security fix's ordinary sessions. Explicit
    /// command settings pin the choice. Otherwise each Step uses the
    /// Security routing settings when configured.
    pub fn security_fix_harness(&self, config: &UserConfig, mut choice: Choice) -> Choice {
        if config.security_harness.is_none() && config.routing.security_routes.is_empty() {
            return choice;
        }
        if self.harness != harness::Asked::default() {
            choice.chosen_by = harness::ChosenBy::SecurityFixOverride {
                harness: self.harness.harness.is_some(),
                model: self.harness.model_and_effort.model.is_some(),
                effort: self.harness.model_and_effort.effort.is_some(),
            };
            return choice;
        }
        if config.security_harness.is_none()
            && let Some(first) = config.routing.security_routes.first()
        {
            return first.choice(&config.harness, harness::ChosenBy::SecurityFix);
        }
        choice.chosen_by = harness::ChosenBy::SecurityFix;
        choice
    }
}

/// Whether a Ticket run on an issue with `labels` starts on the Security
/// routes: it carries `security-fix` or `security-finding`. An explicit
/// command choice still wins over that start.
pub(crate) fn issue_uses_security_routes(labels: &crate::labels::Labels) -> bool {
    labels.has(crate::security::fixing::SECURITY_FIX)
        || labels.names().any(crate::github::is_security_finding_label)
}

/// The separate review choice when a Security review is enabled.
pub(crate) fn security_review_choice(config: &UserConfig, ordinary: &Choice) -> Option<Choice> {
    Choice::of_security_review(config.security_harness, &config.harness)
        .filter(|choice| {
            !choice.runs_as(ordinary)
                || !config.routing.security_routes.is_empty()
                || !config.routing.routes.is_empty()
        })
        .or_else(|| {
            if !matches!(
                ordinary.chosen_by,
                harness::ChosenBy::IssueLabel | harness::ChosenBy::Ticket
            ) {
                return None;
            }
            config
                .routing
                .security_routes
                .first()
                .or_else(|| config.routing.routes.first())
                .map(|route| route.choice(&config.harness, harness::ChosenBy::Routes))
        })
}

/// What a factory Command that `asked` for its Harness, Model and Effort
/// runs its sessions on: as asked, else `config`'s. A Command that asked
/// for none of them takes the first of `harness.routes`, which Plan usage
/// may route each session Step away from.
pub fn choice(asked: &harness::Asked, config: &UserConfig) -> Choice {
    if *asked == harness::Asked::default()
        && let Some(first) = config.routing.first(&config.harness)
    {
        return first;
    }
    Choice::of(asked, &config.harness)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::child_run::Kind;
    use crate::harness::{ChosenBy, Harness, ModelAndEffort};

    const URL: &str = "https://github.com/acme/widgets/issues/7";

    fn issue() -> IssueUrl {
        IssueUrl::parse(URL).unwrap()
    }

    fn n(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).unwrap()
    }

    fn to(address: &str) -> NotificationAsk {
        NotificationAsk::Send(Some(address.to_string()))
    }

    /// A User config that sets nothing: three Tickets at once is its own
    /// default.
    fn no_settings() -> UserConfig {
        UserConfig::parse("", Path::new("config.toml"), Path::new("/home/me")).unwrap()
    }

    /// A User config that sets every default a Run can be asked by.
    fn every_setting() -> UserConfig {
        let mut config = no_settings();
        config.merge_always = true;
        config.base_fix = true;
        config.launch_pull = true;
        config.email.always = true;
        config.email.to = Some("config@example.com".to_string());
        config.spec_parallel = n(5);
        config.harness.default = Some(Harness::Codex);
        config.harness.claude = model_and_effort("opus", "high");
        config.harness.codex = model_and_effort("gpt-6.1-sol", "max");
        config
    }

    fn model_and_effort(model: &str, effort: &str) -> ModelAndEffort {
        ModelAndEffort {
            model: Some(model.to_string()),
            effort: Some(effort.to_string()),
        }
    }

    /// The sessions [`every_setting`] chooses with no flag.
    fn configured_codex() -> Choice {
        Choice {
            harness: Harness::Codex,
            model: Some("gpt-6.1-sol".to_string()),
            effort: Some("max".to_string()),
            chosen_by: ChosenBy::UserConfig,
        }
    }

    /// Claude on the Model `sonnet`, as the command chose, with `effort`.
    fn sonnet(effort: Option<&str>) -> Choice {
        Choice {
            harness: Harness::Claude,
            model: Some("sonnet".to_string()),
            effort: effort.map(str::to_string),
            chosen_by: ChosenBy::Command,
        }
    }

    #[test]
    fn only_a_command_that_asks_nothing_takes_the_first_route_and_may_route() {
        let mut config = every_setting();
        config.routing.routes = vec![
            crate::plan_usage::route::Route::named(Harness::Claude),
            crate::plan_usage::route::Route::named(Harness::Codex),
        ];
        let routed = Flags::default().harness(&config);
        assert_eq!(
            routed,
            Choice {
                harness: Harness::Claude,
                model: Some("opus".to_string()),
                effort: Some("high".to_string()),
                chosen_by: ChosenBy::Routes,
            }
        );
        assert_eq!(Flags::default().security_harness(&config), routed);
        // A Harness or Model named on the command stays pinned.
        let named = Flags {
            harness: claude_on_sonnet(),
            ..Flags::default()
        };
        assert_eq!(named.harness(&config).chosen_by, ChosenBy::Command);
        let model_only = Flags {
            harness: harness::Asked {
                harness: None,
                model_and_effort: model_and_effort("gpt-6-luna", "low"),
            },
            ..Flags::default()
        };
        assert_eq!(model_only.harness(&config).chosen_by, ChosenBy::UserConfig);
        // Its continuation command is routed again, not pinned to the route.
        let asks = Asks::of_run(&issue(), &Flags::default(), &config);
        assert!(!args::continuation(&issue(), &asks, false).contains("harness"));
    }

    /// The flags that choose Claude, on the Model `sonnet`.
    fn claude_on_sonnet() -> harness::Asked {
        harness::Asked {
            harness: Some(Harness::Claude),
            model_and_effort: ModelAndEffort {
                model: Some("sonnet".to_string()),
                effort: None,
            },
        }
    }

    /// The command that starts the Run on [`URL`] again with a Base fix
    /// allowed, `flags` being its other flags as the command would spell
    /// them.
    fn undecided(flags: &str) -> BaseFixAsk {
        BaseFixAsk::Undecided {
            retry: format!("thirdshift {URL}{flags} base-fix"),
        }
    }

    #[test]
    fn a_run_with_neither_a_flag_nor_a_setting_does_only_what_a_run_does() {
        let asks = Asks::of_run(&issue(), &Flags::default(), &no_settings());

        assert_eq!(
            asks,
            Asks {
                trust_authors: vec![],
                merge_label_from: Vec::new(),
                delivery_limits: crate::delivery::Limits::default(),
                sign_off_hold: None,
                self_merge_check: None,
                self_merge_check_override: None,
                security_review_harness: None,
                security_review_default: None,
                security_fix: false,
                security_close: false,
                security_review: false,
                goal: Goal::ReadyForReview,
                notification: NotificationAsk::Skip,
                tickets_at_once: n(3),
                parallel_asked: false,
                base_fix: undecided(""),
                launch_pull: false,
                harness: Choice::default(),
                harness_flags: Default::default(),
                has_issue_routes: false,
                ticket_fallback: None,
            }
        );
    }

    #[test]
    fn the_user_config_decides_each_ask_the_command_says_nothing_about() {
        let asks = Asks::of_run(&issue(), &Flags::default(), &every_setting());

        assert_eq!(
            asks,
            Asks {
                trust_authors: vec![],
                merge_label_from: Vec::new(),
                delivery_limits: crate::delivery::Limits::default(),
                sign_off_hold: None,
                self_merge_check: None,
                self_merge_check_override: None,
                security_review_harness: None,
                security_review_default: None,
                security_fix: false,
                security_close: false,
                security_review: false,
                goal: Goal::Merged,
                notification: NotificationAsk::Send(None),
                tickets_at_once: n(5),
                parallel_asked: false,
                base_fix: BaseFixAsk::Allow,
                launch_pull: true,
                harness: configured_codex(),
                harness_flags: Default::default(),
                has_issue_routes: false,
                ticket_fallback: None,
            }
        );
    }

    #[test]
    fn each_flag_decides_its_ask_whatever_the_user_config_says() {
        let against = Flags {
            trust_authors: vec![],
            security_fix: None,
            security_close: None,
            security_review: None,
            goal: Some(Goal::ReadyForReview),
            self_merge_check: None,
            email: Some(NotificationAsk::Skip),
            parallel: Some(n(2)),
            base_fix: Some(BaseFixAsk::Forbid),
            harness: claude_on_sonnet(),
        };
        let asks = Asks::of_run(&issue(), &against, &every_setting());
        assert_eq!(
            asks,
            Asks {
                trust_authors: vec![],
                merge_label_from: Vec::new(),
                delivery_limits: crate::delivery::Limits::default(),
                sign_off_hold: None,
                self_merge_check: None,
                self_merge_check_override: None,
                security_review_harness: None,
                security_review_default: None,
                security_fix: false,
                security_close: false,
                security_review: false,
                goal: Goal::ReadyForReview,
                notification: NotificationAsk::Skip,
                tickets_at_once: n(2),
                parallel_asked: true,
                base_fix: BaseFixAsk::Forbid,
                // No flag sets it.
                launch_pull: true,
                harness: sonnet(Some("high")),
                harness_flags: claude_on_sonnet(),
                has_issue_routes: false,
                ticket_fallback: None,
            }
        );

        let for_it = Flags {
            trust_authors: vec![],
            security_fix: None,
            security_close: None,
            security_review: None,
            goal: Some(Goal::Merged),
            self_merge_check: None,
            email: Some(to("flag@example.com")),
            parallel: Some(n(2)),
            base_fix: Some(BaseFixAsk::Allow),
            harness: claude_on_sonnet(),
        };
        let asks = Asks::of_run(&issue(), &for_it, &no_settings());
        assert_eq!(
            asks,
            Asks {
                trust_authors: vec![],
                merge_label_from: Vec::new(),
                delivery_limits: crate::delivery::Limits::default(),
                sign_off_hold: None,
                self_merge_check: None,
                self_merge_check_override: None,
                security_review_harness: None,
                security_review_default: None,
                security_fix: false,
                security_close: false,
                security_review: false,
                goal: Goal::Merged,
                notification: to("flag@example.com"),
                tickets_at_once: n(2),
                parallel_asked: true,
                base_fix: BaseFixAsk::Allow,
                launch_pull: false,
                harness: sonnet(None),
                harness_flags: claude_on_sonnet(),
                has_issue_routes: false,
                ticket_fallback: None,
            }
        );
    }

    /// What a child Run of `kind` is given, asked `base_fix` about a Base
    /// fix, its sessions on Claude's `sonnet`.
    fn given(kind: Kind, base_fix: BaseFixAsk) -> Given {
        Given {
            named_author: None,
            process: None,
            command: crate::logs::CommandKind::Issue,
            suppress_otlp: false,
            kind,
            stamp: "20261003T120000-0400".to_string(),
            base_fix,
            asks: crate::child_run::ChildAsks {
                harness: sonnet(None),
                ..crate::child_run::ChildAsks::default()
            },
        }
    }

    fn ticket() -> Kind {
        Kind::Ticket {
            spec_branch: "issue-20".to_string(),
            spec_pr: None,
        }
    }

    fn base_fix() -> Kind {
        Kind::BaseFix {
            base: "main".to_string(),
            spec_pr: None,
        }
    }

    #[test]
    fn a_child_run_is_a_merge_run_that_sends_nothing_pulls_nothing_and_starts_no_base_fix() {
        for child in [ticket(), base_fix()] {
            for config in [no_settings(), every_setting()] {
                let given = given(child.clone(), BaseFixAsk::Forbid);

                let asks = Asks::of_child_run(&issue(), &given, &config);

                assert_eq!(asks.goal, Goal::Merged, "{child:?}");
                assert_eq!(asks.notification, NotificationAsk::Skip, "{child:?}");
                assert!(!asks.launch_pull, "{child:?}");
                assert!(!asks.parallel_asked, "{child:?}");
                assert_eq!(asks.base_fix, BaseFixAsk::Forbid, "{child:?}");
            }
        }
    }

    #[test]
    fn a_child_run_runs_its_sessions_on_what_it_was_given_whatever_the_user_config_says() {
        for config in [no_settings(), every_setting()] {
            let asks = Asks::of_child_run(&issue(), &given(ticket(), BaseFixAsk::Forbid), &config);

            assert_eq!(asks.harness, sonnet(None));
        }
    }

    #[test]
    fn a_child_run_asks_about_a_base_fix_what_it_was_given_whatever_the_user_config_says() {
        let offer = BaseFixAsk::Undecided {
            retry: format!("thirdshift {URL} base-fix"),
        };
        for asked in [BaseFixAsk::Allow, offer] {
            for config in [no_settings(), every_setting()] {
                let asks = Asks::of_child_run(&issue(), &given(ticket(), asked.clone()), &config);

                assert_eq!(asks.base_fix, asked);
            }
        }
    }

    #[test]
    fn security_close_needs_fixing_and_follows_word_then_setting() {
        use crate::security::{CloseAsk, FixAsk};
        for (fix_word, fix_setting, close_word, close_setting, expected) in [
            (Some(FixAsk::Allow), None, Some(CloseAsk::Allow), None, true),
            (Some(FixAsk::Allow), None, None, Some(true), true),
            (Some(FixAsk::Allow), None, None, None, true),
            (Some(FixAsk::Allow), None, None, Some(false), false),
            (
                Some(FixAsk::Allow),
                None,
                Some(CloseAsk::Forbid),
                None,
                false,
            ),
            (
                Some(FixAsk::Allow),
                None,
                Some(CloseAsk::Allow),
                Some(false),
                true,
            ),
            (
                Some(FixAsk::Allow),
                None,
                Some(CloseAsk::Forbid),
                Some(true),
                false,
            ),
            (None, Some(true), None, Some(true), true),
            (None, Some(true), None, None, true),
            (None, Some(true), Some(CloseAsk::Forbid), Some(true), false),
            // Closing never takes effect when fixing is not allowed.
            (None, None, None, None, false),
            (
                Some(FixAsk::Allow),
                Some(false),
                Some(CloseAsk::Allow),
                Some(true),
                true,
            ),
            (None, Some(false), Some(CloseAsk::Allow), Some(true), false),
            (None, Some(false), None, Some(true), false),
            (
                Some(FixAsk::Forbid),
                Some(true),
                Some(CloseAsk::Allow),
                Some(true),
                false,
            ),
            (Some(FixAsk::Forbid), Some(true), None, Some(true), false),
        ] {
            let flags = Flags {
                security_fix: fix_word,
                security_close: close_word,
                ..Flags::default()
            };
            let mut config = no_settings();
            config.security_fix = fix_setting;
            config.security_close = close_setting;
            assert_eq!(
                flags.security_close_allowed(&config),
                expected,
                "fix {fix_word:?}/{fix_setting:?} close {close_word:?}/{close_setting:?}"
            );
        }
    }

    /// Every flag a Pass takes for the run it
    /// dispatches, with `email` for its own Run notification.
    fn dispatch_flags() -> Flags {
        Flags {
            trust_authors: vec![],
            security_fix: None,
            security_close: None,
            security_review: None,
            goal: Some(Goal::Merged),
            self_merge_check: None,
            email: Some(to("flag@example.com")),
            parallel: Some(n(2)),
            base_fix: None,
            harness: claude_on_sonnet(),
        }
    }

    #[test]
    fn a_dispatched_architect_plan_sends_no_notification_whoever_decides_its_asks() {
        let asks = Asks::of_architect_plan(&issue(), &dispatch_flags(), &no_settings());
        assert_eq!(
            asks,
            Asks {
                trust_authors: vec![],
                merge_label_from: Vec::new(),
                delivery_limits: crate::delivery::Limits::default(),
                sign_off_hold: None,
                self_merge_check: None,
                self_merge_check_override: None,
                security_review_harness: None,
                security_review_default: None,
                security_fix: false,
                security_close: false,
                security_review: false,
                goal: Goal::Merged,
                notification: NotificationAsk::Skip,
                tickets_at_once: n(2),
                parallel_asked: true,
                base_fix: undecided(
                    " merge --email flag@example.com parallel 2 harness claude model sonnet"
                ),
                launch_pull: false,
                harness: sonnet(None),
                harness_flags: claude_on_sonnet(),
                has_issue_routes: false,
                ticket_fallback: None,
            }
        );

        let asks = Asks::of_architect_plan(&issue(), &Flags::default(), &every_setting());
        assert_eq!(
            asks,
            Asks {
                trust_authors: vec![],
                merge_label_from: Vec::new(),
                delivery_limits: crate::delivery::Limits::default(),
                sign_off_hold: None,
                self_merge_check: None,
                self_merge_check_override: None,
                security_review_harness: None,
                security_review_default: None,
                security_fix: false,
                security_close: false,
                security_review: false,
                goal: Goal::Merged,
                // Whatever `email.always` says: the Architect run sends it.
                notification: NotificationAsk::Skip,
                tickets_at_once: n(5),
                parallel_asked: false,
                base_fix: BaseFixAsk::Allow,
                launch_pull: true,
                harness: configured_codex(),
                harness_flags: Default::default(),
                has_issue_routes: false,
                ticket_fallback: None,
            }
        );
    }

    #[test]
    fn a_dispatched_ready_issue_that_is_a_spec_sends_no_notification_whoever_decides_its_asks() {
        let asks = Asks::of_ready_issue(&issue(), true, &dispatch_flags(), &no_settings());
        assert_eq!(
            asks,
            Asks {
                trust_authors: vec![],
                merge_label_from: Vec::new(),
                delivery_limits: crate::delivery::Limits::default(),
                sign_off_hold: None,
                self_merge_check: None,
                self_merge_check_override: None,
                security_review_harness: None,
                security_review_default: None,
                security_fix: false,
                security_close: false,
                security_review: false,
                goal: Goal::Merged,
                notification: NotificationAsk::Skip,
                tickets_at_once: n(2),
                parallel_asked: true,
                base_fix: undecided(
                    " merge --email flag@example.com parallel 2 harness claude model sonnet"
                ),
                launch_pull: false,
                harness: sonnet(None),
                harness_flags: claude_on_sonnet(),
                has_issue_routes: false,
                ticket_fallback: None,
            }
        );

        let asks = Asks::of_ready_issue(&issue(), true, &Flags::default(), &every_setting());
        assert_eq!(
            asks,
            Asks {
                trust_authors: vec![],
                merge_label_from: Vec::new(),
                delivery_limits: crate::delivery::Limits::default(),
                sign_off_hold: None,
                self_merge_check: None,
                self_merge_check_override: None,
                security_review_harness: None,
                security_review_default: None,
                security_fix: false,
                security_close: false,
                security_review: false,
                goal: Goal::Merged,
                // Whatever `email.always` says: the Pickup run sends it.
                notification: NotificationAsk::Skip,
                tickets_at_once: n(5),
                parallel_asked: false,
                base_fix: BaseFixAsk::Allow,
                launch_pull: true,
                harness: configured_codex(),
                harness_flags: Default::default(),
                has_issue_routes: false,
                ticket_fallback: None,
            }
        );
    }

    #[test]
    fn only_the_email_flags_are_not_for_a_dispatched_run() {
        let email_only = Flags {
            email: Some(to("flag@example.com")),
            ..Flags::default()
        };
        assert!(!Flags::default().any_for_dispatched_run());
        assert!(!email_only.any_for_dispatched_run());
        for flags in [
            Flags {
                goal: Some(Goal::ReadyForReview),
                ..email_only.clone()
            },
            Flags {
                parallel: Some(n(1)),
                ..Flags::default()
            },
            Flags {
                base_fix: Some(BaseFixAsk::Forbid),
                ..Flags::default()
            },
            Flags {
                harness: claude_on_sonnet(),
                ..Flags::default()
            },
        ] {
            assert!(flags.any_for_dispatched_run(), "{flags:?}");
        }
    }

    #[test]
    fn parallel_is_ignored_for_a_dispatched_ready_issue_that_is_not_a_spec() {
        let asks = Asks::of_ready_issue(&issue(), false, &dispatch_flags(), &every_setting());

        assert!(!asks.parallel_asked);
        assert_eq!(asks.tickets_at_once, n(5));

        // Nor is it in the command that retries the issue, which would fail
        // a Run on an issue that is not a Spec.
        let asks = Asks::of_ready_issue(&issue(), false, &dispatch_flags(), &no_settings());
        assert_eq!(
            asks.base_fix,
            undecided(" merge --email flag@example.com harness claude model sonnet")
        );
        let asks = Asks::of_ready_issue(&issue(), true, &dispatch_flags(), &no_settings());
        assert_eq!(
            asks.base_fix,
            undecided(" merge --email flag@example.com parallel 2 harness claude model sonnet")
        );
    }

    #[test]
    fn all_dispatches_offer_the_original_issue_with_only_non_spec_parallel_removed() {
        let flags = dispatch_flags();
        let expected = BaseFixAsk::Undecided {
            retry: args::retry_with_base_fix(&issue(), &flags),
        };
        for asks in [
            Asks::of_run(&issue(), &flags, &no_settings()),
            Asks::of_architect_plan(&issue(), &flags, &no_settings()),
            Asks::of_ready_issue(&issue(), true, &flags, &no_settings()),
        ] {
            assert_eq!(asks.base_fix, expected);
        }
        let without_parallel = Flags {
            parallel: None,
            ..flags.clone()
        };
        assert_eq!(
            Asks::of_ready_issue(&issue(), false, &flags, &no_settings()).base_fix,
            BaseFixAsk::Undecided {
                retry: args::retry_with_base_fix(&issue(), &without_parallel),
            }
        );
    }

    #[test]
    fn an_architect_run_or_a_pickup_run_is_asked_for_its_own_notification_as_a_run_is() {
        for (email, config, asked) in [
            (None, no_settings(), NotificationAsk::Skip),
            (None, every_setting(), NotificationAsk::Send(None)),
            (
                Some(NotificationAsk::Skip),
                every_setting(),
                NotificationAsk::Skip,
            ),
            (
                Some(NotificationAsk::Send(None)),
                no_settings(),
                NotificationAsk::Send(None),
            ),
            (
                Some(to("flag@example.com")),
                every_setting(),
                to("flag@example.com"),
            ),
            (
                Some(NotificationAsk::SendUnlessMerged(None)),
                no_settings(),
                NotificationAsk::SendUnlessMerged(None),
            ),
            (
                None,
                unless_merged_with_always(true),
                NotificationAsk::SendUnlessMerged(None),
            ),
            (
                None,
                unless_merged_with_always(false),
                NotificationAsk::SendUnlessMerged(None),
            ),
            (
                Some(NotificationAsk::Send(None)),
                unless_merged_with_always(true),
                NotificationAsk::Send(None),
            ),
            (
                Some(NotificationAsk::Skip),
                unless_merged_with_always(false),
                NotificationAsk::Skip,
            ),
        ] {
            let flags = Flags {
                email,
                ..dispatch_flags()
            };

            assert_eq!(flags.notification(&config), asked, "{flags:?}");
        }
    }

    /// A User config with `email.unless_merged` set, and `email.always` as
    /// `always` says.
    fn unless_merged_with_always(always: bool) -> UserConfig {
        let mut config = no_settings();
        config.email.always = always;
        config.email.unless_merged = true;
        config
    }

    #[test]
    fn an_address_after_the_email_flag_wins_over_email_always() {
        let flags = Flags {
            email: Some(to("flag@example.com")),
            ..Flags::default()
        };

        let asks = Asks::of_run(&issue(), &flags, &every_setting());

        assert_eq!(asks.notification, to("flag@example.com"));
    }

    #[test]
    fn email_to_alone_asks_for_no_notification() {
        let mut config = no_settings();
        config.email.to = Some("config@example.com".to_string());

        let asks = Asks::of_run(&issue(), &Flags::default(), &config);

        assert_eq!(asks.notification, NotificationAsk::Skip);
    }

    #[test]
    fn a_security_review_runs_on_security_harness_with_its_own_settings_whatever_the_command_asked()
    {
        let reviewed = || {
            let mut config = every_setting();
            config.security_review = true;
            config.security_harness = Some(Harness::Claude);
            config
        };
        let on_claude = Choice {
            harness: Harness::Claude,
            model: Some("opus".to_string()),
            effort: Some("high".to_string()),
            chosen_by: ChosenBy::SecurityConfig,
        };
        let on_codex = Flags {
            harness: harness::Asked {
                harness: Some(Harness::Codex),
                ..harness::Asked::default()
            },
            ..Flags::default()
        };
        let asks = Asks::of_run(&issue(), &on_codex, &reviewed());
        assert_eq!(asks.security_review_harness, Some(on_claude.clone()));

        // Words for Claude choose the Command's Harness; the review keeps
        // [harness.claude]'s Model and Effort.
        let words = Flags {
            harness: claude_on_sonnet(),
            ..Flags::default()
        };
        let asks = Asks::of_run(&issue(), &words, &reviewed());
        assert_eq!(asks.security_review_harness, Some(on_claude));

        // Where it comes to the Command's own, or isn't set, or no review is
        // asked, the review runs on the Command's.
        let same = Flags {
            harness: harness::Asked {
                harness: Some(Harness::Claude),
                ..harness::Asked::default()
            },
            ..Flags::default()
        };
        let mut no_harness = reviewed();
        no_harness.security_harness = None;
        let mut no_review = reviewed();
        no_review.security_review = false;
        for (flags, config) in [
            (&same, reviewed()),
            (&on_codex, no_harness),
            (&on_codex, no_review),
        ] {
            let asks = Asks::of_run(&issue(), flags, &config);
            assert_eq!(asks.security_review_harness, None, "{flags:?}");
        }
    }
}
