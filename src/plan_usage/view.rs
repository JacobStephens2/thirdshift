//! `thirdshift plan-usage`'s rows: every subscription Harness the User
//! config routes to, in route order, then any other with a saved
//! observation or a signed-in CLI.

use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};

use super::observation::{SUBSCRIPTION, Window};
use super::route::{Route, Routing};
use super::store::State;
use crate::config::UserConfig;
use crate::harness::Harness;

/// Where the User config names a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Setting {
    #[serde(rename = "harness.default")]
    Default,
    #[serde(rename = "harness.routes")]
    Routes,
    #[serde(rename = "security.harness")]
    SecurityHarness,
    #[serde(rename = "security.routes")]
    SecurityRoutes,
}

impl fmt::Display for Setting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Default => "harness.default",
            Self::Routes => "harness.routes",
            Self::SecurityHarness => "security.harness",
            Self::SecurityRoutes => "security.routes",
        })
    }
}

/// Whether a route could take a session now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    /// Its cooldown passed with no sign it works again: the next session
    /// may try it once.
    Revalidating,
    /// A Plan window is at or above the route's ceiling.
    AtCeiling,
    Cooldown,
    SignedOut,
    NotInstalled,
}

impl Availability {
    pub(super) fn usable(self) -> bool {
        matches!(self, Self::Available | Self::Revalidating)
    }

    /// Whether the route's subscription is used up or at its ceiling: what
    /// the Console header warns of.
    pub fn limited(self) -> bool {
        matches!(self, Self::Cooldown | Self::AtCeiling)
    }
}

impl fmt::Display for Availability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Available => "available",
            Self::Revalidating => "revalidating",
            Self::AtCeiling => "at its ceiling",
            Self::Cooldown => "in cooldown",
            Self::SignedOut => "signed out",
            Self::NotInstalled => "not installed",
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfiguredRoute {
    pub setting: Setting,
    /// 1-based position in a `routes` list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub max_utilization: u8,
    pub allow_credits: bool,
    pub availability: Availability,
    /// The route a factory session would start on now.
    pub active: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    #[serde(
        serialize_with = "super::route::harness_name",
        deserialize_with = "subscription_harness"
    )]
    pub harness: Harness,
    #[serde(default)]
    pub usage_read_available: bool,
    pub installed: bool,
    pub active: bool,
    pub routes: Vec<ConfiguredRoute>,
    #[serde(flatten)]
    pub state: State,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub version: u8,
    #[serde(deserialize_with = "deserialize_view_rows")]
    pub harnesses: Vec<Row>,
    /// When availability was judged, so the text agrees with it.
    #[serde(skip, default = "Utc::now")]
    pub now: DateTime<Utc>,
}

fn deserialize_view_rows<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Row>, D::Error> {
    Vec::deserialize(deserializer).map(with_safe_read_errors)
}

fn with_safe_read_errors(mut rows: Vec<Row>) -> Vec<Row> {
    for row in &mut rows {
        if row.harness == Harness::Muse
            && let Some(error) = &row.state.read_error
        {
            row.state.read_error = Some(super::read::muse_display_error(error).to_owned());
        }
    }
    rows
}

/// A row's Harness, read from another machine's view: only a subscription
/// Harness Plan usage watches.
fn subscription_harness<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Harness, D::Error> {
    let name = String::deserialize(deserializer)?;
    Harness::named(&name)
        .filter(|harness| SUBSCRIPTION.contains(harness))
        .ok_or_else(|| serde::de::Error::custom(format!("not a subscription Harness: {name:?}")))
}

/// Each place the User config names a route, in route order: the default
/// Harness and `harness.routes`, then `security.harness` and
/// `security.routes`.
fn configured(config: &UserConfig) -> Vec<(Setting, Option<usize>, Route)> {
    let routing = &config.routing;
    let default = config.harness.default.unwrap_or(Harness::Claude);
    let mut all = vec![(Setting::Default, None, Route::named(default))];
    all.extend(
        routing
            .routes
            .iter()
            .enumerate()
            .map(|(index, route)| (Setting::Routes, Some(index + 1), route.clone())),
    );
    if let Some(security) = config.security_harness {
        all.push((Setting::SecurityHarness, None, Route::named(security)));
    }
    all.extend(
        routing
            .security_routes
            .iter()
            .enumerate()
            .map(|(index, route)| (Setting::SecurityRoutes, Some(index + 1), route.clone())),
    );
    all
}

impl State {
    /// Whether `route` could take a session on this Harness now.
    pub(super) fn availability(
        &self,
        route: &Route,
        routing: &Routing,
        installed: bool,
        now: DateTime<Utc>,
    ) -> Availability {
        let state = self;
        if !installed {
            return Availability::NotInstalled;
        }
        if state.account.as_ref().and_then(|account| account.signed_in) == Some(false) {
            return Availability::SignedOut;
        }
        let credits = route.allow_credits
            && state.spend_control_reached != Some(true)
            && state
                .credits
                .as_ref()
                .and_then(|credits| credits.has_credits)
                == Some(true);
        let cooldown = state.cooldown.as_ref().filter(|cooldown| {
            cooldown.window.as_deref().is_none_or(|window| {
                super::model_scope::applies(route.harness, window, None, route.model.as_deref())
            })
        });
        if let Some(cooldown) = cooldown {
            if cooldown.until > now {
                if !credits {
                    return Availability::Cooldown;
                }
            } else {
                // Muse keeps refreshing windows during a session cooldown.
                // A full window can still hold the route past that reset.
                let newer_read = matches!(route.harness, Harness::Claude | Harness::Agy)
                    && state
                        .observed_at
                        .is_some_and(|observed| observed > cooldown.since);
                if !newer_read && !cooldown.is_muse_session_reset(route.harness) {
                    return Availability::Revalidating;
                }
            }
        }
        let ceiling = f64::from(routing.ceiling(route));
        let full = state.ceiling_window(route, ceiling, now).is_some();
        if full && !(credits && ceiling >= 100.0) {
            return Availability::AtCeiling;
        }
        if cooldown.is_some_and(|cooldown| cooldown.until <= now) {
            return Availability::Revalidating;
        }
        Availability::Available
    }

    pub(super) fn ceiling_window(
        &self,
        route: &Route,
        ceiling: f64,
        now: DateTime<Utc>,
    ) -> Option<&Window> {
        self.windows
            .iter()
            .filter_map(|window| Some((window, window.used_percent?)))
            .filter(|(window, used)| {
                *used >= ceiling
                    && !window.reset_by(now)
                    && super::model_scope::applies(
                        route.harness,
                        &window.name,
                        window.model_group.as_deref(),
                        route.model.as_deref(),
                    )
            })
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(window, _)| window)
    }
}

impl View {
    pub fn of(
        config: &UserConfig,
        mut saved: BTreeMap<String, State>,
        installed: impl Fn(Harness) -> bool,
        now: DateTime<Utc>,
    ) -> Self {
        let mut rows: Vec<Row> = Vec::new();
        for (setting, position, route) in configured(config) {
            if !SUBSCRIPTION.contains(&route.harness) {
                continue;
            }
            let index = match rows.iter().position(|row| row.harness == route.harness) {
                Some(index) => index,
                None => {
                    rows.push(Row {
                        harness: route.harness,
                        usage_read_available: super::usage_read_available(route.harness),
                        installed: installed(route.harness),
                        active: false,
                        routes: Vec::new(),
                        state: saved.remove(route.harness.name()).unwrap_or_default(),
                    });
                    rows.len() - 1
                }
            };
            let row = &mut rows[index];
            let set = config.harness.of(route.harness);
            let route = route.with_model(route.model(&config.harness));
            let availability = row
                .state
                .availability(&route, &config.routing, row.installed, now);
            row.routes.push(ConfiguredRoute {
                setting,
                position,
                model: route.model.clone(),
                effort: route.effort.clone().or(set.effort.clone()),
                max_utilization: config.routing.ceiling(&route),
                allow_credits: route.allow_credits,
                availability,
                active: false,
            });
        }
        // The primary route list: harness.routes, else harness.default.
        let primary = if config.routing.routes.is_empty() {
            Setting::Default
        } else {
            Setting::Routes
        };
        // Walk it in order, API-key routes included: the first usable route
        // is active, even when it is one Plan usage does not watch.
        let walk: Vec<(Option<usize>, Harness)> = configured(config)
            .into_iter()
            .filter(|(setting, ..)| *setting == primary)
            .map(|(_, position, route)| (position, route.harness))
            .collect();
        for (position, harness) in walk {
            let Some(index) = rows.iter().position(|row| row.harness == harness) else {
                // Not watched: an installed API-key Harness takes the session.
                if installed(harness) {
                    break;
                }
                continue;
            };
            let Some(at) = rows[index]
                .routes
                .iter()
                .position(|route| route.setting == primary && route.position == position)
            else {
                continue;
            };
            if rows[index].routes[at].availability.usable() {
                rows[index].active = true;
                rows[index].routes[at].active = true;
                break;
            }
        }
        for harness in SUBSCRIPTION {
            if rows.iter().any(|row| row.harness == harness) {
                continue;
            }
            let Some(state) = saved.remove(harness.name()) else {
                continue;
            };
            let signed_in = state.account.as_ref().and_then(|account| account.signed_in);
            let installed = installed(harness);
            if state.observed()
                || (installed && (signed_in == Some(true) || state.read_error.is_some()))
            {
                rows.push(Row {
                    harness,
                    usage_read_available: super::usage_read_available(harness),
                    installed,
                    active: false,
                    routes: Vec::new(),
                    state,
                });
            }
        }
        View {
            version: 1,
            harnesses: with_safe_read_errors(rows),
            now,
        }
    }
}

pub(super) fn local(time: DateTime<Utc>) -> String {
    time.with_timezone(&Local)
        .format("%a %b %-d %H:%M %Z")
        .to_string()
}

impl fmt::Display for ConfiguredRoute {
    /// Where the route is named, its settings and its availability.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.setting)?;
        if let Some(position) = self.position {
            write!(f, " {position}")?;
        }
        if let Some(model) = &self.model {
            write!(f, ", {model}")?;
        }
        if let Some(effort) = &self.effort {
            write!(f, ", {effort}")?;
        }
        if self.max_utilization < super::route::FULL {
            write!(f, ", ceiling {}%", self.max_utilization)?;
        }
        if self.allow_credits {
            f.write_str(", credits allowed")?;
        }
        write!(f, ": {}", self.availability)?;
        if self.active {
            f.write_str(", active")?;
        }
        Ok(())
    }
}

/// A saved state's lines, each indented and ending in a newline but the
/// last: account, windows, credits, limits, cooldown, and when it was
/// observed.
pub(super) fn write_state(
    f: &mut fmt::Formatter<'_>,
    state: &State,
    usage_read_available: bool,
    installed: bool,
    now: DateTime<Utc>,
    read_error_on: Option<&str>,
) -> fmt::Result {
    if let Some(account) = &state.account {
        let mut parts = Vec::new();
        match account.signed_in {
            Some(true) => parts.push("signed in".to_owned()),
            Some(false) => parts.push("signed out".to_owned()),
            None => {}
        }
        parts.extend(account.plan.iter().map(|plan| format!("plan {plan}")));
        parts.extend(account.tier.iter().map(|tier| format!("tier {tier}")));
        parts.extend(account.label.clone());
        if !parts.is_empty() {
            writeln!(f, "  account: {}", parts.join(", "))?;
        }
    }
    for window in &state.windows {
        write!(f, "  {}:", window.label())?;
        match window.used_percent {
            Some(used) if !window.reset_by(now) => write!(f, " {used:.0}% used")?,
            Some(_) => f.write_str(" reset since observed")?,
            None => f.write_str(" utilization not reported")?,
        }
        if let Some(status) = &window.status {
            write!(f, ", {status}")?;
        }
        if let Some(reset) = window.resets_at.filter(|reset| *reset > now) {
            write!(f, ", resets {}", local(reset))?;
        }
        writeln!(f)?;
    }
    if let Some(credits) = &state.credits {
        match (&credits.balance, credits.has_credits) {
            (Some(balance), _) => writeln!(f, "  credits: {balance}")?,
            (None, Some(has)) => writeln!(f, "  credits: {}", if has { "some" } else { "none" })?,
            (None, None) => {}
        }
    }
    if state.ordinary_usage_allowed == Some(false) {
        writeln!(f, "  included usage not allowed")?;
    }
    if state.spend_control_reached == Some(true) {
        writeln!(f, "  spend control reached")?;
    }
    if let Some(cooldown) = &state.cooldown {
        if cooldown.until > now {
            write!(f, "  cooldown until {}", local(cooldown.until))?;
        } else {
            write!(f, "  revalidating since {}", local(cooldown.until))?;
        }
        let mut why = Vec::new();
        why.extend(
            cooldown
                .window
                .iter()
                .map(|window| format!("{window} window")),
        );
        why.extend(
            cooldown
                .overage
                .iter()
                .map(|overage| format!("overage {overage}")),
        );
        if let Some(minutes) = cooldown.backoff_minutes {
            why.push(format!("no reset reported, backoff {minutes} minutes"));
        }
        if !why.is_empty() {
            write!(f, " ({})", why.join(", "))?;
        }
        writeln!(f)?;
    }
    if let Some(error) = &state.read_error {
        let error = super::store::one_line_read_error(error);
        write!(f, "  usage read failed: {error}")?;
        if let Some(machine) = read_error_on {
            write!(f, " (on {machine})")?;
        }
        if state.observed_at.is_none() {
            return Ok(());
        }
        writeln!(f)?;
    }
    if !usage_read_available {
        write!(f, "  no usage read available")?;
        if state.observed_at.is_none() && installed {
            return Ok(());
        }
        writeln!(f)?;
    }
    match (state.observed_at, &state.source) {
        (Some(at), Some(source)) => write!(f, "  observed {} by {source}", local(at)),
        (Some(at), None) => write!(f, "  observed {}", local(at)),
        (None, _) if !installed => f.write_str("  CLI not on PATH"),
        (None, _) => f.write_str("  nothing observed yet"),
    }
}

impl fmt::Display for View {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.harnesses.is_empty() {
            return f.write_str(EMPTY);
        }
        for (index, row) in self.harnesses.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            write!(f, "{}", row.harness.name())?;
            if row.active {
                f.write_str(" (active)")?;
            }
            writeln!(f)?;
            for route in &row.routes {
                writeln!(f, "  route: {route}")?;
            }
            write_state(
                f,
                &row.state,
                row.usage_read_available,
                row.installed,
                self.now,
                None,
            )?;
        }
        Ok(())
    }
}

/// What a view with no rows says.
pub(crate) const EMPTY: &str = "No Plan usage to show: no configured subscription Harness, no saved observation and no signed-in CLI";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan_usage::observation::Window;
    use crate::plan_usage::store::{Account, Cooldown};
    use chrono::TimeDelta;
    use serde_json::json;

    fn separates_a_line(text: &str) -> bool {
        text.chars()
            .any(|character| character.is_control() || matches!(character, '\u{2028}' | '\u{2029}'))
    }

    fn config(text: &str) -> UserConfig {
        let home = std::path::Path::new("/home/me");
        UserConfig::parse(text, &home.join(".thirdshift/config.toml"), home).unwrap()
    }

    fn names(view: &View) -> Vec<&'static str> {
        view.harnesses
            .iter()
            .map(|row| row.harness.name())
            .collect()
    }

    #[test]
    fn configured_routes_come_first_in_order_and_others_only_when_observed_or_signed_in() {
        let config = config(
            "[harness]\ndefault = \"codex\"\nroutes = [\"codex\", \"opencode\", { harness = \"agy\", max_utilization = 80 }]\n\
             [security]\nharness = \"muse\"\n",
        );
        let now = Utc::now();
        let signed_in = State {
            account: Some(Account {
                signed_in: Some(true),
                ..Account::default()
            }),
            ..State::default()
        };
        let observed = State {
            observed_at: Some(now),
            ..State::default()
        };
        let saved = BTreeMap::from([
            ("claude".to_owned(), signed_in.clone()),
            ("grok".to_owned(), observed),
            ("kimi".to_owned(), signed_in),
        ]);
        let view = View::of(&config, saved, |harness| harness != Harness::Muse, now);
        assert_eq!(names(&view), ["codex", "agy", "muse", "claude", "grok"]);
        let muse = &view.harnesses[2];
        assert_eq!(muse.routes[0].availability, Availability::NotInstalled);
        assert!(view.harnesses[0].active);
        assert_eq!(view.harnesses[1].routes[0].max_utilization, 80);
    }

    #[test]
    fn the_active_route_is_the_first_usable_one_and_a_ceiling_skips_a_route() {
        let config = config("[harness]\nroutes = [\"claude\", \"codex\"]\nmax_utilization = 85\n");
        let now = Utc::now();
        let near = State {
            windows: vec![Window {
                used_percent: Some(90.0),
                resets_at: Some(now + TimeDelta::hours(1)),
                ..Window::named("five_hour").unwrap()
            }],
            observed_at: Some(now),
            ..State::default()
        };
        let cooled = State {
            cooldown: Some(Cooldown {
                since: now,
                until: now + TimeDelta::hours(1),
                window: None,
                overage: None,
                backoff_minutes: Some(60),
            }),
            ..State::default()
        };
        let view = View::of(
            &config,
            BTreeMap::from([("claude".to_owned(), near.clone())]),
            |_| true,
            now,
        );
        assert_eq!(
            view.harnesses[0].routes[1].availability,
            Availability::AtCeiling
        );
        assert!(!view.harnesses[0].active);
        assert!(view.harnesses[1].active);
        let view = View::of(
            &config,
            BTreeMap::from([("claude".to_owned(), near), ("codex".to_owned(), cooled)]),
            |_| true,
            now,
        );
        assert!(view.harnesses.iter().all(|row| !row.active));
        assert_eq!(
            view.harnesses[1].routes[0].availability,
            Availability::Cooldown
        );
    }

    #[test]
    fn a_saved_read_error_cannot_forge_another_plan_usage_line() {
        let now = Utc::now();
        let state: State = serde_json::from_value(json!({
            "read_error": "peer\u{2028}forged: available"
        }))
        .unwrap();
        let error = state.read_error.as_deref().expect("the read error is kept");
        assert!(!separates_a_line(error), "{error:?}");
        let view = View::of(
            &config("[harness]\ndefault = \"claude\"\n"),
            BTreeMap::from([("claude".into(), state)]),
            |_| true,
            now,
        );
        let text = view.to_string();
        assert!(
            !text
                .chars()
                .any(|character| matches!(character, '\u{2028}' | '\u{2029}')),
            "{text:?}"
        );
        let error_lines: Vec<_> = text
            .lines()
            .filter(|line| line.contains("usage read failed"))
            .collect();
        assert_eq!(
            error_lines,
            ["  usage read failed: peer\u{240A}forged: available"],
            "{text:?}"
        );
    }

    #[test]
    fn a_reported_muse_read_error_hides_legacy_provider_details() {
        let view: View = serde_json::from_value(json!({
            "version": 1,
            "harnesses": [{
                "harness": "muse", "installed": false, "active": false, "routes": [],
                "read_error": "muse serve returned no usable percentage for windows (fixture-private-account)"
            }]
        }))
        .unwrap();
        assert_eq!(
            view.harnesses[0].state.read_error.as_deref(),
            Some("muse serve diagnostic details unavailable")
        );
    }

    #[test]
    fn an_api_key_route_ahead_leaves_no_subscription_route_active() {
        let config = config("[harness]\nroutes = [\"opencode\", \"claude\"]\n");
        let view = View::of(&config, BTreeMap::new(), |_| true, Utc::now());
        assert!(
            view.harnesses
                .iter()
                .all(|row| !row.active && row.routes.iter().all(|r| !r.active))
        );
    }
}
