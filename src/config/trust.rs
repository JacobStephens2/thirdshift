//! Repository-scoped exceptions for named issue authors.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use toml::Value;

use crate::issue::Repo;
use crate::labels::{self, Label};
use crate::trust::TriageAuthors;

const DEFAULT_ROLES: &[Label] = &[labels::READY_FOR_HUMAN];
const TRIAGE_ROLES: [Label; 4] = [
    labels::READY_FOR_HUMAN,
    labels::NEEDS_INFO,
    labels::WONTFIX,
    labels::READY_FOR_AGENT,
];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub(super) authors: BTreeMap<String, Vec<String>>,
    pub(super) author_triage_roles: BTreeMap<String, Vec<Label>>,
}

impl Settings {
    pub(super) fn configured_authors(&self, repo: &Repo) -> &[String] {
        self.authors
            .get(&repo.slug().to_ascii_lowercase())
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn for_triage(
        &self,
        repo: &Repo,
        additional: &[String],
        allow_ready_for_agent: bool,
    ) -> TriageAuthors {
        let slug = repo.slug().to_ascii_lowercase();
        let roles = self
            .author_triage_roles
            .get(&slug)
            .map_or(DEFAULT_ROLES, Vec::as_slice);
        let roles: Vec<_> = roles
            .iter()
            .copied()
            .filter(|role| *role != labels::READY_FOR_AGENT || allow_ready_for_agent)
            .collect();
        let mut authors = TriageAuthors::default();
        for login in self.configured_authors(repo) {
            authors.add(login, &roles);
        }
        for login in additional {
            authors.add(login, DEFAULT_ROLES);
        }
        authors
    }
}

pub(super) fn authors(value: &Value, file: &str) -> Result<BTreeMap<String, Vec<String>>> {
    repository_arrays(value, "trust.authors", file, |value| {
        value
            .as_str()
            .filter(|login| !login.trim().is_empty())
            .map(str::to_owned)
            .context("expected a nonblank quoted login")
    })
}

pub(super) fn author_triage_roles(
    value: &Value,
    file: &str,
) -> Result<BTreeMap<String, Vec<Label>>> {
    repository_arrays(value, "trust.author_triage_roles", file, |value| {
        TRIAGE_ROLES
            .into_iter()
            .find(|role| Some(role.name()) == value.as_str())
            .with_context(|| format!("unknown role {value}; expected ready-for-human, needs-info, wontfix or ready-for-agent"))
    })
}

fn repository_arrays<T>(
    value: &Value,
    setting: &str,
    file: &str,
    parse_entry: impl Fn(&Value) -> Result<T>,
) -> Result<BTreeMap<String, Vec<T>>> {
    let table = value
        .as_table()
        .with_context(|| format!("{setting} must be a table of owner/repo lists in {file}"))?;
    let normalized = super::repository_keys(
        table.iter().map(|(repo, value)| (repo.clone(), value)),
        setting,
    )
    .with_context(|| format!("invalid {setting} in {file}"))?;
    normalized
        .into_iter()
        .map(|(repo, value)| {
            let entries = value
                .as_array()
                .with_context(|| format!("{setting}[{repo:?}] must be an array in {file}"))?;
            let entries = entries
                .iter()
                .map(&parse_entry)
                .collect::<Result<_>>()
                .with_context(|| format!("invalid {setting}[{repo:?}] in {file}"))?;
            Ok((repo, entries))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::config::UserConfig;

    use super::*;

    fn parse(text: &str) -> Result<UserConfig> {
        UserConfig::parse(text, Path::new("config.toml"), Path::new("/home/test"))
    }

    #[test]
    fn inline_maps_scope_roles_and_default_to_human_for_each_added_login() {
        let config = parse(
            r#"
[triage]
allow_ready_for_agent = true
[trust]
authors = { "ACME/Widgets" = ["Intake[bot]"], "acme/other" = ["Reporter"] }
author_triage_roles = { "acme/WIDGETS" = ["needs-info", "wontfix", "ready-for-agent"] }
"#,
        )
        .unwrap();
        let widgets = Repo::of_origin("https://github.com/acme/widgets").unwrap();
        let authors = config.triage_authors(&widgets, &["Temporary".into()]);
        assert_eq!(
            authors.roles("intake[BOT]"),
            Some([labels::NEEDS_INFO, labels::WONTFIX, labels::READY_FOR_AGENT].as_slice())
        );
        assert_eq!(authors.roles("temporary"), Some(DEFAULT_ROLES));
        assert_eq!(authors.roles("reporter"), None);

        let other = Repo::of_origin("https://github.com/Acme/Other").unwrap();
        assert_eq!(
            config.triage_authors(&other, &[]).roles("reporter"),
            Some(DEFAULT_ROLES)
        );
    }

    #[test]
    fn invalid_keys_and_values_are_refused_at_config_load() {
        for (entry, expected) in [
            (r#"authors = { "" = ["bot"] }"#, "must be owner/repo"),
            (
                r#"authors = { "acme/widgets" = [" "] }"#,
                "nonblank quoted login",
            ),
            (
                r#"authors = { "acme/widgets" = ["bot"], "Acme/Widgets" = ["other"] }"#,
                "duplicate repository",
            ),
            (
                r#"author_triage_roles = { "acme/widgets" = ["needs-triage"] }"#,
                "unknown role",
            ),
            (
                r#"author_triage_roles = { "acme/widgets" = [""] }"#,
                "unknown role",
            ),
            (
                r#"author_triage_roles = { "acme/widgets" = ["needs-info"], "Acme/Widgets" = ["wontfix"] }"#,
                "duplicate repository",
            ),
        ] {
            let error = parse(&format!("[trust]\n{entry}")).unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{error:#}");
        }
    }
}
