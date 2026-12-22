//! The Harness a session runs on, with its Model and Effort. A Command
//! chooses one, by the command, else the User config, else the default,
//! checked before any work. A Step defaults to that Command's choice and
//! may name its own. A Security review may still run on another: the User
//! config's `security.harness`, when set, falling back to the default
//! Harness when it can't start (ADR-0021).

use std::fmt;
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};

mod adapter;
pub(crate) mod agy;
pub(crate) mod built_with;
pub(crate) mod claude;
pub(crate) mod codex;
pub(crate) mod grok;
mod instructions;
pub(crate) mod interpretation;
#[cfg(test)]
pub(crate) mod interpretation_tests;
pub(crate) mod kimi;
pub(crate) mod muse;
pub(crate) mod opencode;
pub(crate) mod process;
pub(crate) mod settings;
mod skill_load;
pub(crate) mod version;

pub use adapter::{Adapter, Probe};

/// A private Harness home's data directory, relative to that home.
pub(crate) const PRIVATE_HOME_DATA: &str = ".local/share";

/// Each XDG base directory of a private Harness home, relative to it. The
/// Triage sandbox points a session at these, and the readers of a
/// session's retained files look in the same places after it ends.
pub(crate) const PRIVATE_HOME_XDG: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", ".config"),
    ("XDG_DATA_HOME", PRIVATE_HOME_DATA),
    ("XDG_CACHE_HOME", ".cache"),
    ("XDG_STATE_HOME", ".local/state"),
];

/// The headless agent CLI a Command's sessions run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Harness {
    Claude,
    Codex,
    Agy,
    Grok,
    Muse,
    OpenCode,
    Kimi,
}

impl Harness {
    /// The Harness named `name`, as the command line and the User config
    /// write it, if it is one.
    pub fn named(name: &str) -> Option<Harness> {
        adapter::REGISTERED
            .iter()
            .find(|(_, adapter)| adapter.name() == name)
            .map(|(harness, _)| *harness)
    }

    /// Its name, which is also its CLI's.
    pub fn name(self) -> &'static str {
        self.adapter().name()
    }

    /// Messages protocols report uncached input separately from cache usage.
    pub(crate) fn input_excludes_cache(self) -> bool {
        matches!(self, Self::Claude | Self::Grok)
    }

    /// Select the adapter once; session callers retain it for their lifetime.
    pub fn adapter(self) -> &'static dyn Adapter {
        adapter::REGISTERED
            .iter()
            .find(|(harness, _)| *harness == self)
            .map(|(_, adapter)| *adapter)
            .expect("every Harness has an adapter")
    }

    /// Every Harness, in the order its adapters register for Setup.
    pub const ALL: [Harness; adapter::REGISTERED.len()] = {
        let mut all = [adapter::REGISTERED[0].0; adapter::REGISTERED.len()];
        let mut at = 0;
        while at < all.len() {
            all[at] = adapter::REGISTERED[at].0;
            at += 1;
        }
        all
    };

    /// Whether sessions can run on it here: its CLI is on `PATH`.
    pub fn installed(self) -> bool {
        on_path(self.name())
    }
}

/// The names a Harness is chosen by, for the messages that list them.
pub fn names() -> String {
    adapter::REGISTERED
        .iter()
        .map(|(_, adapter)| adapter.name())
        .collect::<Vec<_>>()
        .join(" or ")
}

/// A Model and an Effort, each none where it is left to the Harness.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ModelAndEffort {
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// The User config's `[harness]` section: the default Harness, if it names
/// one, and a Model and Effort for each Harness.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Settings {
    /// `harness.default`.
    pub default: Option<Harness>,
    /// `[harness.claude]`.
    pub claude: ModelAndEffort,
    /// `[harness.codex]`.
    pub codex: ModelAndEffort,
    /// `[harness.agy]`.
    pub agy: ModelAndEffort,
    /// `[harness.grok]`.
    pub grok: ModelAndEffort,
    /// `[harness.muse]`.
    pub muse: ModelAndEffort,
    /// `[harness.opencode]`.
    pub opencode: ModelAndEffort,
    /// `[harness.kimi]`.
    pub kimi: ModelAndEffort,
}

impl Settings {
    /// The Model and Effort set for `harness`.
    pub fn of(&self, harness: Harness) -> &ModelAndEffort {
        harness.adapter().settings(self)
    }

    /// The Model and Effort set for `harness`, to set them.
    pub fn of_mut(&mut self, harness: Harness) -> &mut ModelAndEffort {
        harness.adapter().settings_mut(self)
    }
}

/// What a command asked for, each none if it said nothing about it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Asked {
    /// What `harness <name>` asked for.
    pub harness: Option<Harness>,
    /// What `model <name>` and `effort <level>` asked for.
    pub model_and_effort: ModelAndEffort,
}

/// What chose the Harness, for a failure to name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ChosenBy {
    /// The command's `harness` flag, or for a child Run, the command that
    /// started it.
    Command,
    /// The User config's `harness.default`.
    UserConfig,
    /// The User config's `harness.routes`: Plan usage may move each of the
    /// Command's session Steps to another route.
    Routes,
    /// A Trusted account selected the issue's route in the User config.
    IssueLabel,
    /// A Spec run selected the Ticket's trusted Issue route.
    Ticket,
    /// The User config's `security.harness`.
    SecurityConfig,
    /// The User config's Security routes for a fix run's ordinary sessions.
    SecurityFix,
    /// A command pins a Security fix with at least one explicit setting.
    /// Recovery repeats only the settings it named.
    SecurityFixOverride {
        harness: bool,
        model: bool,
        effort: bool,
    },
    /// Neither: Claude Code, the default.
    Default,
    /// A Process Step named its Harness.
    Step,
}

/// The Harness, Model and Effort a session runs on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Choice {
    pub harness: Harness,
    /// The Model, or none to leave it to the Harness.
    pub model: Option<String>,
    /// The Effort, or none to leave it to the Harness.
    pub effort: Option<String>,
    pub chosen_by: ChosenBy,
}

impl Default for Choice {
    /// Claude Code, with its own Model and Effort: a Command's sessions with
    /// nothing asked and nothing set.
    fn default() -> Self {
        Choice {
            harness: Harness::Claude,
            model: None,
            effort: None,
            chosen_by: ChosenBy::Default,
        }
    }
}

impl Choice {
    /// What a Security review runs on when the User config's
    /// `security.harness` names `security`: that Harness, with the Model and
    /// Effort its own section in `settings` sets, whatever the command asked.
    /// None when `security` is none, and the review runs on the Command's.
    pub fn of_security_review(security: Option<Harness>, settings: &Settings) -> Option<Choice> {
        let harness = security?;
        let set = settings.of(harness);
        Some(Choice {
            harness,
            model: set.model.clone(),
            effort: set.effort.clone(),
            chosen_by: ChosenBy::SecurityConfig,
        })
    }

    /// Whether sessions on this run as they do on `other`: the same Harness,
    /// Model and Effort, whatever chose them.
    pub fn runs_as(&self, other: &Choice) -> bool {
        (self.harness, &self.model, &self.effort) == (other.harness, &other.model, &other.effort)
    }

    /// What a command that `asked` for it runs on, given the User config's
    /// `settings`: for each of the Harness, Model and Effort, what the
    /// command asked, else what the User config sets, else the default. The
    /// Model and Effort it sets are those of the Harness chosen.
    pub fn of(asked: &Asked, settings: &Settings) -> Choice {
        let (harness, chosen_by) = match (asked.harness, settings.default) {
            (Some(harness), _) => (harness, ChosenBy::Command),
            (None, Some(harness)) => (harness, ChosenBy::UserConfig),
            (None, None) => (Harness::Claude, ChosenBy::Default),
        };
        let set = settings.of(harness);
        let asked = &asked.model_and_effort;
        Choice {
            harness,
            model: asked.model.clone().or_else(|| set.model.clone()),
            effort: asked.effort.clone().or_else(|| set.effort.clone()),
            chosen_by,
        }
    }

    /// The line thirdshift writes in a pull request's body and a Run
    /// notification, given the owning Command's detected Harness version.
    pub fn built_with(&self, version: &str) -> String {
        built_with::BuiltWith::new(self, version).to_string()
    }

    // Compatibility for the existing argument tests; production callers
    // use the adapter's complete session invocation.
    #[cfg(test)]
    pub fn claude_args(&self) -> Vec<&str> {
        claude::model_args(self)
    }
    #[cfg(test)]
    pub fn codex_args(&self) -> Vec<String> {
        codex::model_args(self)
    }

    /// Check, before any work, that the CLI is on `PATH`, then settle the
    /// Model and Effort through its adapter's catalog or minimal test call.
    /// Each failure says what to change.
    pub fn check(&mut self) -> Result<()> {
        self.check_with_probe(Probe::Allow)
    }

    /// Settle catalog-backed choices without starting a trial session.
    /// Invalid remote Models fail in the actual session instead.
    pub fn check_without_probe(&mut self) -> Result<()> {
        self.check_with_probe(Probe::Skip)
    }

    fn check_with_probe(&mut self, probe: Probe) -> Result<()> {
        let adapter = self.harness.adapter();
        let cli = adapter.name();
        if !on_path(cli) {
            bail!(
                "{cli} is not on PATH, and the Harness {cli} is chosen by {}: install it, \
                 or choose another Harness",
                self.chosen_by
            );
        }
        adapter.check(self, probe)
    }

    /// Check the Command and review before work. An unusable non-default
    /// review choice is replaced by the configured default, after checking it.
    pub fn check_with_security_review(
        &mut self,
        security_review: &mut Option<Choice>,
        default: Option<&mut Choice>,
    ) -> Result<()> {
        let shared = security_review
            .as_ref()
            .filter(|review| review.runs_as(self))
            .map(|review| review.chosen_by);
        if self.chosen_by == ChosenBy::SecurityFix {
            // The primary may be in cooldown. Let Plan usage choose the Step's
            // Harness. An uninstalled primary is also handled by the Step.
            if self.harness.installed() {
                self.check_without_probe()?;
            }
        } else {
            self.check()?;
        }
        if let Some(chosen_by) = shared {
            *security_review = Some(Self {
                chosen_by,
                ..self.clone()
            });
            return Ok(());
        }
        let Some(default) = default else {
            return Ok(());
        };
        let Some(review) = security_review else {
            return Ok(()); // The review shares the checked Command's choice.
        };
        review.check_review(default, Some(self))
    }

    /// Settle an implicitly chosen Security review with the same fallback
    /// policy as a Ticket run. Explicit Step Harnesses use `check` instead.
    pub fn check_security_review(&mut self, default: &mut Choice) -> Result<()> {
        self.check_review(default, None)
    }

    fn check_review(&mut self, default: &mut Choice, checked: Option<&Choice>) -> Result<()> {
        if let Err(error) = self.check() {
            crate::interrupt::check()?;
            if self.harness == default.harness {
                return Err(error).with_context(|| {
                    format!(
                        "the Security review's default Harness {} can't run",
                        self.harness.name()
                    )
                });
            }
            warn_review_fallback(self.harness, default.harness, &format!("{error:#}"));
            if let Some(checked) = checked.filter(|checked| default.runs_as(checked)) {
                *default = checked.clone();
            } else {
                default.check()?;
            }
            *self = default.clone();
        }
        Ok(())
    }
}

/// Both preflight and a startup failure report the same single-line warning.
pub fn warn_review_fallback(from: Harness, to: Harness, reason: &str) {
    let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::progress::step(format!(
        "warning: Security review on {} can't be used ({reason}); reviewing on {}, the default Harness",
        from.name(),
        to.name()
    ));
}

/// A routed Security review that could not start moves to its next
/// configured route, with the same single-line warning.
pub fn warn_review_reroute(from: Harness, to: Harness, reason: &str) {
    let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::progress::step(format!(
        "warning: Security review on {} can't be used ({reason}); reviewing on {}, its next route",
        from.name(),
        to.name()
    ));
}

/// What a CLI said on stderr and stdout, trimmed, each on its own lines.
fn said(output: &Output) -> String {
    [&output.stderr, &output.stdout]
        .map(|said| String::from_utf8_lossy(said).trim().to_string())
        .into_iter()
        .filter(|said| !said.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A CLI's non-billed sign-in status, before any Model test call.
fn check_sign_in(adapter: &dyn Adapter, args: &[&str]) -> Result<()> {
    let cli = adapter.name();
    let output = process::output(adapter, Command::new(cli).args(args), None)
        .with_context(|| format!("could not check whether {cli} is signed in"))?;
    if !output.status.success() {
        bail!("{cli} is not signed in: {}", said(&output));
    }
    Ok(())
}

impl fmt::Display for Choice {
    /// `<harness> · <model> · <effort>`, as in `claude · claude-opus-5-5 ·
    /// high`, saying `default model` or `default effort` for one left to the
    /// Harness.
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        built_with::describe(self, f)
    }
}

impl fmt::Display for ChosenBy {
    /// The setting that chose the Harness, as a failure names it.
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            ChosenBy::Command => "the harness flag",
            ChosenBy::UserConfig => "harness.default in the User config",
            ChosenBy::Routes => "harness.routes in the User config",
            ChosenBy::IssueLabel => "the issue's route label",
            ChosenBy::Ticket => "the Ticket's route label",
            ChosenBy::SecurityConfig => "security.harness in the User config",
            ChosenBy::SecurityFix => "the Security fix routing settings in the User config",
            ChosenBy::SecurityFixOverride { .. } => {
                "the command's Harness, Model or Effort override"
            }
            ChosenBy::Default => {
                "the default, as neither the harness flag nor harness.default in the User \
                 config names one"
            }
            ChosenBy::Step => "the Step",
        })
    }
}

/// Whether an executable file named `cli` is in a directory on `PATH`.
fn on_path(cli: &str) -> bool {
    crate::process::find_executable(cli).is_some()
}

#[cfg(test)]
mod tests {
    use super::codex::Catalog;
    use super::*;

    fn set(model: &str, effort: &str) -> ModelAndEffort {
        let named = |value: &str| (!value.is_empty()).then(|| value.to_string());
        ModelAndEffort {
            model: named(model),
            effort: named(effort),
        }
    }

    /// A User config whose default is Codex, with a Model and Effort for
    /// each Harness.
    fn codex_default() -> Settings {
        Settings {
            default: Some(Harness::Codex),
            claude: set("opus", "high"),
            codex: set("gpt-6.1-sol", "max"),
            ..Settings::default()
        }
    }

    fn choice(harness: Harness, model: &str, effort: &str, chosen_by: ChosenBy) -> Choice {
        let set = set(model, effort);
        Choice {
            harness,
            model: set.model,
            effort: set.effort,
            chosen_by,
        }
    }

    #[test]
    fn with_nothing_asked_and_nothing_set_sessions_run_on_claude_with_its_own_model_and_effort() {
        let chosen = Choice::of(&Asked::default(), &Settings::default());

        assert_eq!(chosen, Choice::default());
        assert!(chosen.claude_args().is_empty());
    }

    #[test]
    fn the_user_config_chooses_the_harness_and_its_own_model_and_effort() {
        let chosen = Choice::of(&Asked::default(), &codex_default());

        assert_eq!(
            chosen,
            choice(Harness::Codex, "gpt-6.1-sol", "max", ChosenBy::UserConfig)
        );
    }

    #[test]
    fn a_harness_on_the_command_takes_that_harnesss_model_and_effort_from_the_user_config() {
        let asked = Asked {
            harness: Some(Harness::Claude),
            ..Asked::default()
        };

        let chosen = Choice::of(&asked, &codex_default());

        assert_eq!(
            chosen,
            choice(Harness::Claude, "opus", "high", ChosenBy::Command)
        );
    }

    #[test]
    fn a_model_or_effort_on_the_command_applies_to_whichever_harness_is_chosen() {
        for (asked, model, effort) in [
            (set("sonnet", ""), "sonnet", "max"),
            (set("", "low"), "gpt-6.1-sol", "low"),
            (set("sonnet", "low"), "sonnet", "low"),
        ] {
            let asked = Asked {
                harness: None,
                model_and_effort: asked,
            };

            let chosen = Choice::of(&asked, &codex_default());

            assert_eq!(
                chosen,
                choice(Harness::Codex, model, effort, ChosenBy::UserConfig),
                "{asked:?}"
            );
        }
    }

    #[test]
    fn a_harness_with_nothing_set_leaves_its_model_and_effort_to_it() {
        let settings = Settings {
            default: Some(Harness::Claude),
            ..codex_default()
        };
        let asked = Asked {
            harness: Some(Harness::Codex),
            ..Asked::default()
        };
        let chosen = Choice::of(
            &asked,
            &Settings {
                codex: ModelAndEffort::default(),
                ..settings
            },
        );

        assert_eq!(chosen, choice(Harness::Codex, "", "", ChosenBy::Command));
    }

    #[test]
    fn claude_is_given_the_model_and_effort_that_are_set() {
        for (model, effort, args) in [
            ("opus", "", vec!["--model", "opus"]),
            ("", "max", vec!["--effort", "max"]),
            (
                "claude-opus-5-5",
                "high",
                vec!["--model", "claude-opus-5-5", "--effort", "high"],
            ),
        ] {
            let chosen = choice(Harness::Claude, model, effort, ChosenBy::Command);

            assert_eq!(chosen.claude_args(), args);
        }
    }

    #[test]
    fn the_built_with_line_names_the_harness_model_and_effort_or_the_harnesss_default() {
        for (chosen, version, line) in [
            (
                choice(
                    Harness::Claude,
                    "claude-opus-5-5",
                    "high",
                    ChosenBy::Command,
                ),
                "2.1.11",
                "Built with claude 2.1.11 · claude-opus-5-5 · high",
            ),
            (
                Choice::default(),
                "unknown",
                "Built with claude unknown · default model · default effort",
            ),
            (
                choice(Harness::Codex, "", "max", ChosenBy::UserConfig),
                "codex-cli 0.160.0",
                "Built with codex codex-cli 0.160.0 · default model · max",
            ),
        ] {
            assert_eq!(chosen.built_with(version), line);
        }
    }

    #[test]
    fn codex_is_given_the_model_and_the_effort_in_its_config() {
        for (model, effort, args) in [
            ("", "", vec![]),
            ("gpt-6.1-sol", "", vec!["-m", "gpt-6.1-sol"]),
            (
                "gpt-6.1-sol",
                "max",
                vec!["-m", "gpt-6.1-sol", "-c", "model_reasoning_effort=\"max\""],
            ),
        ] {
            let chosen = choice(Harness::Codex, model, effort, ChosenBy::Command);

            assert_eq!(chosen.codex_args(), args);
        }
    }

    /// A catalog as `codex debug models` prints one, trimmed to what is read.
    fn catalog() -> Catalog {
        Catalog::parse(
            r#"{"models": [
                {"slug": "gpt-6.1-sol", "display_name": "GPT-6.1-Sol", "visibility": "list",
                 "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}, {"effort": "max"}]},
                {"slug": "gpt-5.5", "display_name": "GPT-5.5 Classic", "visibility": "list",
                 "supported_reasoning_levels": [{"effort": "low"}, {"effort": "xhigh"}]},
                {"slug": "codex-auto-review", "display_name": "Auto review", "visibility": "hide",
                 "supported_reasoning_levels": [{"effort": "minimal"}]}
            ]}"#,
        )
        .unwrap()
    }

    fn settled(model: Option<&str>, effort: Option<&str>) -> Result<ModelAndEffort> {
        catalog().settle(model, effort)
    }

    #[test]
    fn a_codex_model_and_effort_match_regardless_of_case_and_become_codexs_names() {
        for (model, effort, settled_as) in [
            (Some("GPT-6.1-Sol"), Some("Max"), set("gpt-6.1-sol", "max")),
            (Some("gpt-6.1-sol"), None, set("gpt-6.1-sol", "")),
            (
                Some("gpt-5.5 classic"),
                Some("XHIGH"),
                set("gpt-5.5", "xhigh"),
            ),
            (
                Some("codex-auto-review"),
                None,
                set("codex-auto-review", ""),
            ),
            (None, Some("High"), set("", "high")),
            (None, None, set("", "")),
        ] {
            assert_eq!(
                settled(model, effort).unwrap(),
                settled_as,
                "{model:?} {effort:?}"
            );
        }
    }

    #[test]
    fn an_unknown_codex_model_fails_naming_the_listed_models() {
        let error = settled(Some("gpt-7"), Some("max")).unwrap_err();

        assert_eq!(
            error.to_string(),
            "the Model gpt-7 is not in Codex's catalog: choose one of gpt-6.1-sol, gpt-5.5"
        );
    }

    #[test]
    fn an_effort_the_codex_model_does_not_support_fails_naming_those_it_does() {
        let error = settled(Some("GPT-5.5"), Some("max")).unwrap_err();

        assert_eq!(
            error.to_string(),
            "the Effort max is not one the Codex Model gpt-5.5 supports: choose one of low, xhigh"
        );
    }

    #[test]
    fn with_no_codex_model_the_effort_must_be_one_some_model_supports() {
        let error = settled(None, Some("ultra")).unwrap_err();

        assert_eq!(
            error.to_string(),
            "the Effort ultra is not one any Codex Model supports: choose one of low, high, max, \
             xhigh, minimal"
        );
    }

    #[test]
    fn the_catalog_lists_its_listed_models_by_slug_and_display_name() {
        assert_eq!(
            catalog().listed(),
            ["gpt-6.1-sol (GPT-6.1-Sol)", "gpt-5.5 (GPT-5.5 Classic)"]
        );
    }

    #[test]
    fn the_efforts_are_the_models_or_with_no_model_any_models_each_once() {
        let catalog = catalog();

        assert_eq!(catalog.efforts(Some("gpt-5.5")), ["low", "xhigh"]);
        assert_eq!(
            catalog.efforts(None),
            ["low", "high", "max", "xhigh", "minimal"]
        );
    }

    #[test]
    fn output_that_is_no_catalog_fails() {
        for output in ["", "not json", r#"{"models": 3}"#] {
            assert!(Catalog::parse(output).is_err(), "{output}");
        }
    }
}
