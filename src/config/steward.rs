//! `[steward]`: what `thirdshift steward --check` reads about this machine's
//! fleet. Until `owners` names someone the check says what to configure.

use anyhow::{Context, Result};
use toml::Value;

/// The `[steward]` section.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// `steward.owners`: the GitHub users and organizations whose open
    /// `agent-failed` issues the check lists. Empty, the default, leaves
    /// the steward unconfigured.
    pub owners: Vec<String>,
    /// `steward.ignore`: regular expressions for lines this fleet already
    /// knows about. A matching Activity log line, running Command or
    /// `agent-failed` issue is left out of the check.
    pub ignore: Vec<Pattern>,
}

impl Settings {
    pub(super) fn parse(value: &Value) -> Result<Self> {
        let table = value
            .as_table()
            .context("steward must be the section [steward]")?;
        let mut settings = Self::default();
        for (key, value) in table {
            match key.as_str() {
                "owners" => settings.owners = owners_of(value)?,
                "ignore" => settings.ignore = patterns_of(value)?,
                _ => anyhow::bail!("unknown key steward.{key}"),
            }
        }
        Ok(settings)
    }

    /// Whether `owners` names anyone, so the steward has a fleet to read.
    pub fn is_configured(&self) -> bool {
        !self.owners.is_empty()
    }

    /// Whether `line` matches one of the `ignore` patterns.
    pub fn ignores(&self, line: &str) -> bool {
        self.ignore.iter().any(|pattern| pattern.0.is_match(line))
    }
}

impl Settings {
    /// Settings from the lists a fleet-steward `fleet.conf` holds, checked
    /// as the User config checks them.
    pub fn from_lists(owners: &[String], ignore: &[String]) -> Result<Self> {
        let owners = owners.iter().cloned().map(Value::String).collect();
        let ignore = ignore.iter().cloned().map(Value::String).collect();
        Ok(Self {
            owners: owners_of(&Value::Array(owners))?,
            ignore: patterns_of(&Value::Array(ignore))?,
        })
    }
}

/// The `OWNERS` and `IGNORE` arrays of the fleet-steward skill's
/// `fleet.conf`, a bash file, when both are written as literal words. A
/// missing array is empty. `None` when one holds anything a shell would
/// expand, such as a variable, so Setup never guesses at its value.
pub fn fleet_conf_lists(text: &str) -> Option<(Vec<String>, Vec<String>)> {
    Some((
        bash_array(text, "OWNERS")?.unwrap_or_default(),
        bash_array(text, "IGNORE")?.unwrap_or_default(),
    ))
}

/// Whether a `fleet.conf` lists `HOSTS`, which `[steward]` has no
/// counterpart for: the steward covers this machine, and paired Fleet
/// machines take the place of its other hosts.
pub fn fleet_conf_lists_hosts(text: &str) -> bool {
    match bash_array(text, "HOSTS") {
        Some(None) => false,
        Some(Some(hosts)) => !hosts.is_empty(),
        None => true,
    }
}

/// The words of the last `name=( ... )` assignment in `text`: `Some(None)`
/// when there is none, `None` when its words are not all literal.
fn bash_array(text: &str, name: &str) -> Option<Option<Vec<String>>> {
    let opening = format!("{name}=(");
    let mut start = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with(&opening) {
            start = Some(offset + line.find(&opening)? + opening.len());
        }
        offset += line.len();
    }
    let Some(start) = start else {
        return Some(None);
    };
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = text[start..].chars();
    while let Some(character) = chars.next() {
        match character {
            ')' => {
                words.extend(word);
                return Some(Some(words));
            }
            ' ' | '\t' | '\n' => words.extend(word.take()),
            '#' if word.is_none() => {
                chars.by_ref().find(|&character| character == '\n')?;
            }
            '\'' => {
                let quoted: String = chars.by_ref().take_while(|&c| c != '\'').collect();
                word.get_or_insert_default().push_str(&quoted);
            }
            '"' => loop {
                match chars.next()? {
                    '"' => {
                        word.get_or_insert_default();
                        break;
                    }
                    // Bash keeps a backslash in double quotes unless it
                    // escapes `$`, `` ` ``, `"`, `\` or a newline.
                    '\\' => match chars.next()? {
                        '\n' => {}
                        escaped @ ('$' | '`' | '"' | '\\') => {
                            word.get_or_insert_default().push(escaped)
                        }
                        other => word.get_or_insert_default().extend(['\\', other]),
                    },
                    '$' | '`' => return None,
                    other => word.get_or_insert_default().push(other),
                }
            },
            '\\' => {
                let escaped = chars.next()?;
                if escaped != '\n' {
                    word.get_or_insert_default().push(escaped);
                }
            }
            '$' | '`' | '(' | '*' | '?' | '[' | '{' | '~' => return None,
            other => word.get_or_insert_default().push(other),
        }
    }
    None
}

fn owners_of(value: &Value) -> Result<Vec<String>> {
    value
        .as_array()
        .context("steward.owners must be a list of quoted GitHub owners")?
        .iter()
        .map(|owner| {
            owner
                .as_str()
                .filter(|owner| is_owner(owner))
                .map(str::to_owned)
                .with_context(|| format!("steward.owners entry {owner} must be a GitHub owner"))
        })
        .collect()
}

/// A GitHub login: letters, digits and single inner hyphens.
fn is_owner(owner: &str) -> bool {
    !owner.is_empty()
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && !owner.contains("--")
        && owner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn patterns_of(value: &Value) -> Result<Vec<Pattern>> {
    value
        .as_array()
        .context("steward.ignore must be a list of quoted regular expressions")?
        .iter()
        .map(|pattern| {
            let text = pattern
                .as_str()
                .with_context(|| format!("steward.ignore entry {pattern} must be quoted"))?;
            let regex = regex::Regex::new(text).with_context(|| {
                format!("steward.ignore entry {text:?} is not a regular expression")
            })?;
            Ok(Pattern(regex))
        })
        .collect()
}

/// One `steward.ignore` regular expression.
#[derive(Debug)]
pub struct Pattern(regex::Regex);

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

impl Eq for Pattern {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_fleet_conf_line_continuations_keep_their_bash_values() {
        let (owners, ignore) =
            fleet_conf_lists("OWNERS=(ac\\\nme)\nIGNORE=(known\\\nflake)\n").unwrap();
        assert_eq!(owners, ["acme"]);
        assert_eq!(ignore, ["knownflake"]);
    }

    fn parse(text: &str) -> Result<Settings> {
        let table: toml::Table = text.parse().unwrap();
        Settings::parse(&table["steward"])
    }

    #[test]
    fn owners_and_ignore_patterns_are_read() {
        let settings = parse(
            "[steward]\nowners = [\"acme\", \"acme-labs\"]\nignore = ['^acme/sandbox:', 'Pickup run #[0-9]+ started']\n",
        )
        .unwrap();
        assert_eq!(settings.owners, ["acme", "acme-labs"]);
        assert!(settings.ignores("acme/sandbox: 2026-12-15 10:00:00 Ticket run #3 failed"));
        assert!(settings.ignores("acme/widgets: 2026-12-15 10:00:00 Pickup run #12 started"));
        assert!(!settings.ignores("acme/widgets: 2026-12-15 10:00:00 Pickup run #12 failed"));
    }

    #[test]
    fn no_owners_leaves_the_steward_unconfigured() {
        assert!(!parse("[steward]\nignore = []\n").unwrap().is_configured());
        assert!(!parse("[steward]\nowners = []\n").unwrap().is_configured());
        assert!(
            parse("[steward]\nowners = [\"acme\"]\n")
                .unwrap()
                .is_configured()
        );
    }

    #[test]
    fn fleet_conf_owners_and_ignore_patterns_are_read_as_bash_would() {
        let text = r#"# Fleet config
OWNERS=(acme "acme-labs")   # both
HOSTS=(local user@build)
IGNORE=(
  # 'commented out'
  'Failure limit'                 # a stuck repo
  '^acme/sandbox'
  "Pickup run #[0-9]+ started"
  'it''s'
)
"#;
        let (owners, ignore) = fleet_conf_lists(text).unwrap();
        assert_eq!(owners, ["acme", "acme-labs"]);
        assert_eq!(
            ignore,
            [
                "Failure limit",
                "^acme/sandbox",
                "Pickup run #[0-9]+ started",
                "its"
            ]
        );
        let settings = Settings::from_lists(&owners, &ignore).unwrap();
        assert!(settings.ignores("acme/sandbox: 10:00:00 Ticket run #1 failed"));
        assert!(fleet_conf_lists_hosts(text));
        assert!(!fleet_conf_lists_hosts("OWNERS=(acme)\nHOSTS=()\n"));
        assert!(!fleet_conf_lists_hosts("OWNERS=(acme)\n"));
        assert!(fleet_conf_lists_hosts("HOSTS=($BUILD)\n"));
    }

    #[test]
    fn a_backslash_in_double_quotes_is_kept_as_bash_keeps_it() {
        let (_, ignore) = fleet_conf_lists(
            "OWNERS=(acme)\nIGNORE=(\"Ticket run \\.* failed\" \"a\\\"b\" \"c\\\\d\")\n",
        )
        .unwrap();
        assert_eq!(ignore, ["Ticket run \\.* failed", "a\"b", "c\\d"]);
    }

    #[test]
    fn a_fleet_conf_array_a_shell_would_expand_is_not_read() {
        assert_eq!(
            fleet_conf_lists("OWNERS=(acme)\n").unwrap(),
            (vec!["acme".to_owned()], vec![])
        );
        assert_eq!(fleet_conf_lists("").unwrap(), (vec![], vec![]));
        for text in [
            "OWNERS=($USER)\n",
            "OWNERS=(\"$ORG\")\n",
            "OWNERS=(acme\n",
            "IGNORE=(foo*)\n",
        ] {
            assert_eq!(fleet_conf_lists(text), None, "{text}");
        }
    }

    #[test]
    fn invalid_owners_patterns_and_keys_are_errors() {
        for text in [
            "[steward]\nowners = [\"acme/widgets\"]\n",
            "[steward]\nowners = [\"-acme\"]\n",
            "[steward]\nowners = \"acme\"\n",
            "[steward]\nowners = [\"acme\"]\nignore = ['(unclosed']\n",
            "[steward]\nowners = [\"acme\"]\nignore = [3]\n",
            "[steward]\nowners = [\"acme\"]\nhosts = [\"local\"]\n",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}
