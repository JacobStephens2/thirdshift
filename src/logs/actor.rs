//! One action's actor and origin, retaining the existing Stop-request format.
use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Actor {
    who: String,
    #[serde(default)]
    from_console: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    console_holder: Option<String>,
    /// The Steward tick that asked, by its Command name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    steward_tick: Option<String>,
    /// The calling machine for a Steward tick acting through the Console API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    steward_origin: Option<String>,
}

impl Actor {
    pub(crate) const START_ENV: &str = "THIRDSHIFT_STARTED_BY";
    /// Who the steward is, wherever it is named as an actor.
    const STEWARD: &str = "the steward";

    pub(super) fn starting() -> Option<Self> {
        std::env::var(Self::START_ENV)
            .ok()
            .and_then(|value| serde_json::from_str(&value).ok())
    }

    pub fn cli(action: &str) -> anyhow::Result<Self> {
        Ok(Self {
            who: super::unix_user(action)?,
            from_console: false,
            console_holder: None,
            steward_tick: None,
            steward_origin: None,
        })
    }

    /// The steward, asking from the Steward tick named `tick`.
    pub fn steward(tick: &str) -> Self {
        Self {
            who: Self::STEWARD.into(),
            from_console: false,
            console_holder: None,
            steward_tick: Some(tick.into()),
            steward_origin: None,
        }
    }

    pub fn fleet_steward(tick: &str, origin: String) -> Self {
        Self {
            steward_origin: Some(origin),
            ..Self::steward(tick)
        }
    }

    pub fn console(who: String, holder: Option<String>) -> Self {
        Self {
            who,
            from_console: true,
            console_holder: holder,
            steward_tick: None,
            steward_origin: None,
        }
    }

    pub fn who(&self) -> &str {
        &self.who
    }

    pub fn is_console(&self) -> bool {
        self.from_console
    }

    pub fn is_steward(&self) -> bool {
        self.steward_tick.is_some()
    }

    /// The steward with its tick, as `the steward in <tick>`, when the
    /// steward asked.
    pub fn steward_name(&self) -> Option<String> {
        self.steward_tick
            .as_ref()
            .map(|tick| match &self.steward_origin {
                Some(origin) => format!("{} in {tick} from {origin}", self.who),
                None => format!("{} in {tick}", self.who),
            })
    }
}

impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(steward) = self.steward_name() {
            return write!(f, "by {steward}");
        }
        match (self.from_console, &self.console_holder) {
            (true, Some(holder)) => write!(f, "by {} from the Console on {holder}", self.who),
            (true, None) => write!(f, "from the Console by {}", self.who),
            (false, _) => write!(f, "from the CLI by {}", self.who),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_steward_is_named_with_its_tick() {
        let actor = Actor::steward("steward-20261215T100000-0500");
        assert_eq!(
            actor.to_string(),
            "by the steward in steward-20261215T100000-0500"
        );
        let carried: Actor = serde_json::from_str(&serde_json::to_string(&actor).unwrap()).unwrap();
        assert!(carried.is_steward() && !carried.is_console());
        assert_eq!(carried.to_string(), actor.to_string());
    }
}
