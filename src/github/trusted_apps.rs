//! GitHub App identities confirmed for thirdshift's own credentials on this machine.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use super::quota;

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    first_seen: DateTime<Utc>,
    last_seen: DateTime<Utc>,
}

type Apps = BTreeMap<String, Observation>;
type Record = BTreeMap<String, Apps>;

struct Store {
    path: PathBuf,
}

impl Store {
    fn machine() -> Result<Self> {
        Ok(Self {
            path: crate::config::home()?.join(".thirdshift/github-trusted-apps.json"),
        })
    }

    fn read(&self) -> Result<Record> {
        let label = || {
            format!(
                "could not read remembered GitHub Apps from {}",
                self.path.display()
            )
        };
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Record::new()),
            Err(error) => return Err(error).with_context(label),
        };
        let record: Record = serde_json::from_slice(&bytes).with_context(label)?;
        for (login, times) in record.values().flat_map(|apps| apps.iter()) {
            ensure!(
                is_app_login(login)
                    && *login == login.to_ascii_lowercase()
                    && times.first_seen <= times.last_seen,
                "{} contains an invalid App observation",
                self.path.display()
            );
        }
        Ok(record)
    }

    fn update<T>(&self, change: impl FnOnce(&mut Record) -> Result<T>) -> Result<T> {
        let dir = self.path.parent().expect("App record has a parent");
        fs::create_dir_all(dir)?;
        let _lock = quota::lock_exclusive(&self.path.with_extension("lock"))?;
        let mut record = self.read()?;
        let previous = record.clone();
        let result = change(&mut record)?;
        if record != previous {
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(&mut temp, &record)?;
            temp.write_all(b"\n")?;
            temp.persist(&self.path)?;
        }
        Ok(result)
    }
}

pub(super) fn is_app_login(login: &str) -> bool {
    login.strip_suffix("[bot]").is_some_and(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

/// Update a previously confirmed App's use without inserting a missing entry.
pub(super) fn used(host: &str, login: &str) -> Result<bool> {
    Store::machine()?.update(|record| {
        let Some(times) = record.get_mut(host).and_then(|apps| apps.get_mut(login)) else {
            return Ok(false);
        };
        let now = Utc::now();
        if now.timestamp() > times.last_seen.timestamp() {
            times.last_seen = now;
        }
        Ok(true)
    })
}

/// Called only with logins returned by GitHub's authenticated identity APIs.
pub(super) fn observe(host: &str, login: &str) -> Result<()> {
    let login = login.to_ascii_lowercase();
    if !is_app_login(&login) {
        return Ok(());
    }
    let now = Utc::now();
    Store::machine()?.update(|record| {
        let times = record
            .entry(host.to_owned())
            .or_default()
            .entry(login)
            .or_insert(Observation {
                first_seen: now,
                last_seen: now,
            });
        times.first_seen = times.first_seen.min(now);
        times.last_seen = times.last_seen.max(now);
        Ok(())
    })
}

pub(super) fn contains(host: &str, login: &str) -> Result<bool> {
    Ok(Store::machine()?
        .read()?
        .get(host)
        .is_some_and(|apps| apps.contains_key(&login.to_ascii_lowercase())))
}

pub(crate) enum Action {
    List,
    Remove(String),
}

impl Action {
    pub(crate) fn parse(args: &[String]) -> Result<Self> {
        match args {
            [] => Ok(Self::List),
            [action] if action == "list" => Ok(Self::List),
            [action, login] if action == "remove" && is_app_login(&login.to_ascii_lowercase()) => {
                Ok(Self::Remove(login.to_ascii_lowercase()))
            }
            _ => bail!("usage: thirdshift trusted-apps [list | remove '<app>[bot]']"),
        }
    }

    pub(crate) fn run(self) -> Result<String> {
        let host = quota::default_host();
        let store = Store::machine()?;
        match self {
            Self::List => {
                let apps = store.read()?.remove(&host).unwrap_or_default();
                if apps.is_empty() {
                    return Ok(format!("No remembered GitHub Apps on {host}"));
                }
                let mut lines = vec![
                    format!("Remembered GitHub Apps on {host}"),
                    "Login\tFirst seen (UTC)\tLast seen (UTC)".into(),
                ];
                for (login, observation) in apps {
                    lines.push(format!(
                        "{login}\t{}\t{}",
                        observation
                            .first_seen
                            .to_rfc3339_opts(SecondsFormat::Secs, true),
                        observation
                            .last_seen
                            .to_rfc3339_opts(SecondsFormat::Secs, true),
                    ));
                }
                Ok(lines.join("\n"))
            }
            Self::Remove(login) => {
                store.update(|record| {
                    let removed = record.get_mut(&host).and_then(|apps| apps.remove(&login));
                    ensure!(removed.is_some(), "no remembered App {login} on {host}");
                    Ok(())
                })?;
                Ok(format!(
                    "Removed {login} from remembered GitHub Apps on {host}"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::*;

    #[test]
    fn simultaneous_observations_keep_both_apps() {
        if crate::test_support::ran_in_isolated_child(|path, command| {
            command.env("HOME", path).env_remove("GH_HOST");
        }) {
            return;
        }
        let ready = Barrier::new(2);
        std::thread::scope(|scope| {
            for login in ["first[bot]", "second[bot]"] {
                let ready = &ready;
                scope.spawn(move || {
                    ready.wait();
                    observe("github.com", login).unwrap();
                });
            }
        });
        let list = Action::List.run().unwrap();
        assert!(list.contains("first[bot]"), "{list}");
        assert!(list.contains("second[bot]"), "{list}");
    }
}
