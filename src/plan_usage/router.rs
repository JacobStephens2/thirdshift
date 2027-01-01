//! Per-Step routing across the User config's routes by machine-local Plan
//! usage: before a session Step starts, its first route that is installed,
//! out of cooldown and below its utilization ceiling; and, when a session
//! stops on structured Plan-usage evidence, the next route not yet tried in
//! that Step. Routing reads only this machine's snapshot and its own
//! non-billed reads, never a Fleet peer.

use std::collections::BTreeMap;

use chrono::{DateTime, TimeDelta, Utc};

use super::route::{Route, Routing};
use super::store::{State, Store};
use super::view::Availability;
use crate::config::UserConfig;
use crate::harness::{Asked, Choice, ChosenBy, Harness, Settings};

/// How old a snapshot of a Harness whose read reports Plan windows may grow
/// before routing refreshes it with that read.
const FRESH_MINUTES: i64 = 5;

/// One route a session Step may take: the configured entry, for its
/// ceiling and credits, and what a session on it runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub route: Route,
    pub choice: Choice,
}

impl Candidate {
    fn of(route: &Route, settings: &Settings, chosen_by: ChosenBy) -> Self {
        Self {
            route: route.clone(),
            choice: route.choice(settings, chosen_by),
        }
    }

    /// A choice made elsewhere, as a route of its own: a Harness named by
    /// `security.harness` or `harness.default`, with the Model and Effort
    /// its section sets.
    fn chosen(choice: &Choice) -> Self {
        Self {
            route: Route {
                model: choice.model.clone(),
                effort: choice.effort.clone(),
                ..Route::named(choice.harness)
            },
            choice: choice.clone(),
        }
    }

    fn resolved_route(&self) -> Route {
        self.route.with_model(self.choice.model.as_deref())
    }
}

/// The routes a Command's session Steps may take, in order: ordinary
/// sessions', and Security runs' and Security reviews'. With one route a
/// Step has nowhere to move, though its ceiling still holds it; with none
/// it is pinned.
#[derive(Debug, Clone, Default)]
pub struct Router {
    ordinary: Vec<Candidate>,
    security_fix: bool,
    security: Vec<Candidate>,
    routing: Routing,
}

/// A route picked for a Step, with why each earlier untried route was
/// passed over, as "claude is in cooldown".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub index: usize,
    pub passed: Vec<String>,
}

impl Router {
    /// No routing: every session runs on the choice it was given.
    pub fn pinned() -> Self {
        Self::default()
    }

    /// The routes for sessions on `harness`, and for Security sessions on
    /// `security_review`, else `harness`, given the User config.
    /// Choices pinned by a command or a Step stay pinned.
    /// A Security session walks `security.routes` after `security.harness`,
    /// else `harness.routes`, else `security_default` (`harness.default`).
    /// A Security fix uses the same chain for its ordinary sessions.
    pub fn of(
        config: &UserConfig,
        harness: &Choice,
        security_review: Option<&Choice>,
        security_default: Option<&Choice>,
    ) -> Self {
        let settings = &config.harness;
        let routing = &config.routing;
        let routes: Vec<Candidate> = routing
            .routes
            .iter()
            .map(|route| Candidate::of(route, settings, ChosenBy::Routes))
            .collect();
        let default = Choice::of(&Asked::default(), settings);
        let security_primary = config.security_harness.map(|_| Choice {
            chosen_by: ChosenBy::SecurityConfig,
            ..harness.clone()
        });
        let security_fix = harness.chosen_by == ChosenBy::SecurityFix;
        let ordinary = match harness.chosen_by {
            ChosenBy::Routes => routes.clone(),
            ChosenBy::SecurityFix => {
                Self::security_candidates(config, security_primary.as_ref(), &routes, &default)
            }
            ChosenBy::Command
            | ChosenBy::IssueLabel
            | ChosenBy::Ticket
            | ChosenBy::UserConfig
            | ChosenBy::SecurityConfig
            | ChosenBy::SecurityFixOverride { .. }
            | ChosenBy::Default
            | ChosenBy::Step => Vec::new(),
        };
        let review = security_review.unwrap_or(harness);
        let security = match review.chosen_by {
            ChosenBy::SecurityConfig | ChosenBy::Routes => Self::security_candidates(
                config,
                (review.chosen_by == ChosenBy::SecurityConfig).then_some(review),
                &routes,
                security_default.unwrap_or(&default),
            ),
            ChosenBy::SecurityFix => ordinary.clone(),
            // Pinned: a Security review keeps only its own fallback to
            // `harness.default` when it can't start.
            ChosenBy::Command
            | ChosenBy::IssueLabel
            | ChosenBy::Ticket
            | ChosenBy::SecurityFixOverride { .. }
            | ChosenBy::UserConfig
            | ChosenBy::Default
            | ChosenBy::Step => Vec::new(),
        };
        Self {
            ordinary,
            security_fix,
            security,
            routing: routing.clone(),
        }
    }

    /// A named Ticket can use its Spec run's route if its own route is
    /// unavailable. Keep the Ticket itself pinned at the normal full window.
    pub(crate) fn with_ticket_fallback(
        mut self,
        config: &UserConfig,
        ticket: &Choice,
        spec: &Choice,
        shared_review: bool,
    ) -> Self {
        let pinned = |choice: &Choice| Candidate {
            route: super::exhaustion::pinned(choice.harness, choice.model.clone()),
            choice: choice.clone(),
        };
        let mut fallback = Self::of(config, spec, None, None).ordinary;
        if fallback.is_empty() {
            fallback.push(pinned(spec));
        }
        fallback.retain(|candidate| !candidate.choice.runs_as(ticket));
        if !fallback.is_empty() {
            self.ordinary = std::iter::once(pinned(ticket)).chain(fallback).collect();
            if shared_review {
                self.security.clone_from(&self.ordinary);
            }
        }
        self
    }

    fn security_candidates(
        config: &UserConfig,
        primary: Option<&Choice>,
        ordinary: &[Candidate],
        default: &Choice,
    ) -> Vec<Candidate> {
        let mut candidates: Vec<_> = primary.into_iter().map(Candidate::chosen).collect();
        if !config.routing.security_routes.is_empty() {
            candidates.extend(
                config
                    .routing
                    .security_routes
                    .iter()
                    .map(|route| Candidate::of(route, &config.harness, ChosenBy::SecurityConfig)),
            );
        } else if !ordinary.is_empty() {
            candidates.extend_from_slice(ordinary);
        } else {
            candidates.push(Candidate::chosen(default));
        }
        // A route that runs as an earlier one adds nothing to try.
        let mut distinct: Vec<Candidate> = Vec::new();
        for candidate in candidates {
            if !distinct
                .iter()
                .any(|kept| kept.choice.runs_as(&candidate.choice))
            {
                distinct.push(candidate);
            }
        }
        distinct
    }

    /// The routes sessions of this kind walk, in order: Security sessions'
    /// when `security`.
    pub fn candidates(&self, security: bool) -> &[Candidate] {
        if security {
            &self.security
        } else {
            &self.ordinary
        }
    }

    /// Whether this Step takes routes from the User config. A Security
    /// Step can have an implicit default fallback even without routes.
    pub fn has_configured_routes(&self, security: bool) -> bool {
        !self.candidates(security).is_empty()
            && (!self.routing.routes.is_empty()
                || ((security || self.security_fix) && !self.routing.security_routes.is_empty()))
    }

    /// Every Harness a route names, so their Factory skills can be linked
    /// before a Step switches to one.
    pub fn harnesses(&self) -> Vec<Harness> {
        let mut all: Vec<Harness> = Vec::new();
        for candidate in self.ordinary.iter().chain(&self.security) {
            if !all.contains(&candidate.choice.harness) {
                all.push(candidate.choice.harness);
            }
        }
        all
    }

    /// The first route of this kind not in `tried` that could take a
    /// session now, by this machine's saved Plan usage, refreshing a stale
    /// snapshot with the Harness's non-billed read first. None when
    /// every untried route is unavailable, or there are fewer than two.
    pub fn pick(&self, security: bool, tried: &[usize]) -> Option<Picked> {
        let candidates = self.candidates(security);
        if candidates.len() < 2 {
            return None;
        }
        let saved = if cfg!(test) {
            BTreeMap::new()
        } else {
            let harnesses: Vec<Harness> = candidates
                .iter()
                .enumerate()
                .filter(|(index, _)| !tried.contains(index))
                .map(|(_, candidate)| candidate.choice.harness)
                .collect();
            Store::machine()
                .and_then(|store| {
                    let _ = super::refresh_for_routing(&store, &harnesses);
                    store.read()
                })
                .unwrap_or_default()
        };
        select(
            candidates,
            tried,
            &self.routing,
            &saved,
            Harness::installed,
            Utc::now(),
        )
    }
}

impl Router {
    /// The routes of this kind a session may take, in order, a lone
    /// configured route with its own ceiling and credits; else the one
    /// Harness it runs on, or `current`, as a pinned route held only at
    /// confirmed exhaustion.
    pub fn allowed(&self, security: bool, current: &Choice) -> Vec<Route> {
        let candidates = self.candidates(security);
        let configured = |route: &Route| {
            self.routing.routes.contains(route) || self.routing.security_routes.contains(route)
        };
        if candidates.len() >= 2
            || candidates
                .iter()
                .any(|candidate| configured(&candidate.route))
        {
            return candidates.iter().map(Candidate::resolved_route).collect();
        }
        let pinned = candidates
            .first()
            .map_or(current, |candidate| &candidate.choice);
        vec![super::exhaustion::pinned(
            pinned.harness,
            pinned.model.clone(),
        )]
    }

    /// Whether every route of this kind is unavailable by this machine's
    /// Plan usage, as a Step finds it before starting: the routes
    /// [`Router::allowed`] gives for `current`. Refresh a lone route's
    /// stale snapshot here, since it did not go through [`Router::pick`].
    pub fn exhaustion(&self, security: bool, current: &Choice) -> Option<super::Exhaustion> {
        if cfg!(test) {
            return None;
        }
        let routes = self.allowed(security, current);
        let store = Store::machine().ok()?;
        if let [route] = routes.as_slice() {
            let _ = super::refresh_for_routing(&store, &[route.harness]);
        }
        let saved = store.read().ok()?;
        super::exhaustion::judge(
            &routes,
            &self.routing,
            &saved,
            Harness::installed,
            Utc::now(),
        )
    }
}

/// The first of `candidates` not in `tried` whose route could take a
/// session now, by the `saved` Plan usage and which Harnesses are
/// `installed`. A route Plan usage does not watch is usable when installed.
fn select(
    candidates: &[Candidate],
    tried: &[usize],
    routing: &Routing,
    saved: &BTreeMap<String, State>,
    installed: impl Fn(Harness) -> bool,
    now: DateTime<Utc>,
) -> Option<Picked> {
    let mut passed = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        if tried.contains(&index) {
            continue;
        }
        let harness = candidate.choice.harness;
        let installed = installed(harness);
        let availability = if super::observation::subscription(harness) {
            saved
                .get(harness.name())
                .cloned()
                .unwrap_or_default()
                .availability(&candidate.resolved_route(), routing, installed, now)
        } else if installed {
            Availability::Available
        } else {
            Availability::NotInstalled
        };
        if availability.usable() {
            return Some(Picked { index, passed });
        }
        passed.push(format!("{} is {availability}", harness.name()));
    }
    None
}

/// Whether routing should refresh `state` with a non-billed read before
/// judging it: nothing saved, the last observation more than
/// [`FRESH_MINUTES`] old, or a window or cooldown past its reset.
pub(super) fn stale(state: Option<&State>, now: DateTime<Utc>) -> bool {
    let Some(state) = state else {
        return true;
    };
    state.observed_at.is_none_or(|observed| {
        observed > now || now - observed >= TimeDelta::minutes(FRESH_MINUTES)
    }) || state.windows.iter().any(|window| window.reset_by(now))
        || state
            .cooldown
            .as_ref()
            .is_some_and(|cooldown| cooldown.until <= now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan_usage::observation::{Exhausted, Observation, Window};
    use crate::plan_usage::store::Cooldown;

    fn routes(routes: &[Route]) -> Routing {
        Routing {
            routes: routes.to_vec(),
            ..Routing::default()
        }
    }

    fn routed(harness: Harness) -> Choice {
        Choice {
            harness,
            model: None,
            effort: None,
            chosen_by: ChosenBy::Routes,
        }
    }

    fn harnesses(candidates: &[Candidate]) -> Vec<Harness> {
        candidates.iter().map(|c| c.choice.harness).collect()
    }

    fn window(used: f64, resets_at: DateTime<Utc>) -> State {
        State {
            observed_at: Some(Utc::now()),
            windows: vec![Window {
                used_percent: Some(used),
                resets_at: Some(resets_at),
                ..Window::named("five_hour").unwrap()
            }],
            ..State::default()
        }
    }

    fn picked(
        router: &Router,
        security: bool,
        tried: &[usize],
        saved: &BTreeMap<String, State>,
        now: DateTime<Utc>,
    ) -> Option<usize> {
        select(
            router.candidates(security),
            tried,
            &router.routing,
            saved,
            |_| true,
            now,
        )
        .map(|picked| picked.index)
    }

    fn config(harness: Settings, routing: Routing) -> UserConfig {
        let mut config = UserConfig::parse(
            "",
            std::path::Path::new("config.toml"),
            std::path::Path::new("/home/test"),
        )
        .unwrap();
        config.harness = harness;
        config.routing = routing;
        config
    }

    #[test]
    fn only_a_choice_the_routes_made_routes_ordinary_sessions() {
        let routing = routes(&[Route::named(Harness::Claude), Route::named(Harness::Codex)]);
        let config = config(Settings::default(), routing);
        let router = Router::of(&config, &routed(Harness::Claude), None, None);
        assert_eq!(
            harnesses(router.candidates(false)),
            [Harness::Claude, Harness::Codex]
        );
        for chosen_by in [
            ChosenBy::Command,
            ChosenBy::Step,
            ChosenBy::UserConfig,
            ChosenBy::Default,
        ] {
            let pinned = Choice {
                chosen_by,
                ..routed(Harness::Claude)
            };
            let router = Router::of(&config, &pinned, None, None);
            assert!(router.candidates(false).is_empty(), "{chosen_by:?}");
            assert_eq!(router.pick(false, &[]), None, "{chosen_by:?}");
        }
    }

    #[test]
    fn muse_routes_to_codex_until_the_terminal_reset_despite_a_newer_read() {
        use crate::plan_usage::observation::terminal_failure;
        use crate::plan_usage::read::Reading;

        let rejected = "2026-12-31T16:07:02Z".parse::<DateTime<Utc>>().unwrap();
        let later = "2026-12-31T16:36:07Z".parse::<DateTime<Utc>>().unwrap();
        let reset = "2027-01-04T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let routing = routes(&[Route::named(Harness::Muse), Route::named(Harness::Codex)]);
        let config = config(Settings::default(), routing);
        let router = Router::of(&config, &routed(Harness::Muse), None, None);
        let failure = terminal_failure(
            Harness::Muse,
            "API error 429: Subscription quota exhausted. Your usage window resets at 2027-01-04T00:00:00Z. (rate_limit_error)",
        ).unwrap();
        let mut saved = BTreeMap::from([("muse".to_owned(), State::default())]);
        let state = saved.get_mut("muse").unwrap();
        state.observe(&failure, "session", rejected);
        assert_eq!(picked(&router, false, &[], &saved, later), Some(1));
        assert!(stale(saved.get("muse"), later));
        let usage = serde_json::json!({"result": {"usage": {
            "observedAtMs": later.timestamp_millis(),
            "weekly": {"usedPercent": 99, "resetsAtMs": reset.timestamp_millis()}
        }}});
        Reading::Muse(Ok(BTreeMap::from([(1, usage)])))
            .apply(saved.get_mut("muse").unwrap(), later);
        assert!(!stale(saved.get("muse"), later));
        assert_eq!(picked(&router, false, &[], &saved, later), Some(1));
        assert_eq!(saved["muse"].cooldown.as_ref().unwrap().until, reset);
        let before = reset - TimeDelta::seconds(1);
        assert_eq!(picked(&router, false, &[], &saved, before), Some(1));
        assert!(stale(saved.get("muse"), reset));
        assert_eq!(picked(&router, false, &[], &saved, reset), Some(0));

        let success = Observation {
            harness: Harness::Muse,
            windows: Vec::new(),
            exhausted: None,
        };
        let muse = saved.get_mut("muse").unwrap();
        muse.observe(&success, "session", reset + TimeDelta::seconds(1));
        assert_eq!(muse.cooldown, None);
    }

    #[test]
    fn a_reserve_ceiling_or_cooldown_routes_away_and_a_lapsed_cooldown_revalidates() {
        let now = Utc::now();
        let routing = Routing {
            max_utilization: 85,
            ..routes(&[Route::named(Harness::Claude), Route::named(Harness::Codex)])
        };
        let router = Router::of(
            &config(Settings::default(), routing),
            &routed(Harness::Claude),
            None,
            None,
        );
        let mut saved = BTreeMap::new();
        assert_eq!(picked(&router, false, &[], &saved, now), Some(0));
        saved.insert("claude".into(), window(90.0, now + TimeDelta::hours(1)));
        assert_eq!(picked(&router, false, &[], &saved, now), Some(1));
        // The window reset since: its utilization says nothing now.
        saved.insert("claude".into(), window(90.0, now - TimeDelta::minutes(1)));
        assert_eq!(picked(&router, false, &[], &saved, now), Some(0));
        let mut cooled = State::default();
        cooled.observe(
            &Observation {
                harness: Harness::Claude,
                windows: Vec::new(),
                exhausted: Some(Exhausted::default()),
            },
            "session",
            now,
        );
        saved.insert("claude".into(), cooled.clone());
        assert_eq!(picked(&router, false, &[], &saved, now), Some(1));
        // Each route is tried at most once in a Step.
        assert_eq!(picked(&router, false, &[1], &saved, now), None);
        // Past the backoff the next Step may try it once again.
        let later = cooled.cooldown.as_ref().unwrap().until + TimeDelta::minutes(1);
        assert_eq!(picked(&router, false, &[], &saved, later), Some(0));
    }

    #[test]
    fn credits_hold_a_used_up_window_unless_the_route_allows_them() {
        let now = Utc::now();
        let mut codex = window(100.0, now + TimeDelta::days(3));
        codex.credits = Some(crate::plan_usage::store::Credits {
            has_credits: Some(true),
            balance: Some("100".into()),
        });
        let saved = BTreeMap::from([("codex".to_string(), codex)]);
        for (allow_credits, expected) in [(false, Some(1)), (true, Some(0))] {
            let routing = routes(&[
                Route {
                    allow_credits,
                    ..Route::named(Harness::Codex)
                },
                Route::named(Harness::Claude),
            ]);
            let router = Router::of(
                &config(Settings::default(), routing),
                &routed(Harness::Codex),
                None,
                None,
            );
            assert_eq!(
                picked(&router, false, &[], &saved, now),
                expected,
                "{allow_credits}"
            );
        }
    }

    #[test]
    fn security_sessions_walk_security_routes_else_harness_routes_else_the_default() {
        let settings = Settings {
            default: Some(Harness::Claude),
            ..Settings::default()
        };
        let security = Choice {
            chosen_by: ChosenBy::SecurityConfig,
            ..routed(Harness::Codex)
        };
        let default = Choice {
            chosen_by: ChosenBy::UserConfig,
            ..routed(Harness::Claude)
        };
        let with_security_routes = Routing {
            security_routes: vec![Route::named(Harness::Muse), Route::named(Harness::Agy)],
            ..routes(&[Route::named(Harness::Claude), Route::named(Harness::Grok)])
        };
        let only_routes = routes(&[Route::named(Harness::Claude), Route::named(Harness::Grok)]);
        for (routing, expected) in [
            (
                &with_security_routes,
                vec![Harness::Codex, Harness::Muse, Harness::Agy],
            ),
            (
                &only_routes,
                vec![Harness::Codex, Harness::Claude, Harness::Grok],
            ),
            (&Routing::default(), vec![Harness::Codex, Harness::Claude]),
        ] {
            let mut config = config(settings.clone(), routing.clone());
            config.security_harness = Some(security.harness);
            let router = Router::of(
                &config,
                &routed(Harness::Claude),
                Some(&security),
                Some(&default),
            );
            assert_eq!(harnesses(router.candidates(true)), expected);
            let fix = Choice {
                chosen_by: ChosenBy::SecurityFix,
                ..security.clone()
            };
            let router = Router::of(&config, &fix, None, None);
            assert_eq!(harnesses(router.candidates(false)), expected);
        }
        // A pinned Command's Security sessions don't route; a Security
        // review keeps its own fallback to the default.
        let pinned = Choice {
            chosen_by: ChosenBy::Command,
            ..routed(Harness::Grok)
        };
        let router = Router::of(
            &config(settings, only_routes),
            &pinned,
            None,
            Some(&default),
        );
        assert!(router.candidates(true).is_empty());
        assert!(router.candidates(false).is_empty());
    }

    #[test]
    fn old_or_reset_snapshots_are_stale_for_routing() {
        let now = Utc::now();
        assert!(stale(None, now));
        let fresh = State {
            observed_at: Some(now),
            ..window(10.0, now + TimeDelta::hours(1))
        };
        assert!(!stale(Some(&fresh), now));
        let old = State {
            observed_at: Some(now - TimeDelta::minutes(6)),
            ..fresh.clone()
        };
        assert!(stale(Some(&old), now));
        let reset = window(10.0, now - TimeDelta::seconds(1));
        assert!(stale(Some(&reset), now));
        let lapsed = State {
            cooldown: Some(Cooldown {
                since: now - TimeDelta::hours(2),
                until: now - TimeDelta::hours(1),
                window: None,
                overage: None,
                backoff_minutes: Some(60),
            }),
            ..fresh.clone()
        };
        assert!(stale(Some(&lapsed), now));
    }
}
