//! File paths for read-only GitHub App installation tokens used in Triage.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use toml::Value;

use crate::issue::Repo;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ReadTokenFiles {
    shared: Option<ReadTokenFile>,
    by_repository: BTreeMap<String, ReadTokenFile>,
}

impl ReadTokenFiles {
    pub(super) fn parse(value: &Value, home: &Path) -> Result<Self> {
        const SETTING: &str = "triage.read_token_file";
        if let Some(table) = value.as_table() {
            let entries = table.iter().map(|(repo, value)| (repo.clone(), value));
            let by_repository = super::repository_keys(entries, SETTING)?
                .into_iter()
                .map(|(repo, value)| {
                    let file = ReadTokenFile::parse(value, home)
                        .with_context(|| format!("invalid {SETTING}[{repo:?}]"))?;
                    Ok((repo, file))
                })
                .collect::<Result<_>>()?;
            return Ok(Self {
                shared: None,
                by_repository,
            });
        }
        Ok(Self {
            shared: Some(ReadTokenFile::parse(value, home)?),
            by_repository: BTreeMap::new(),
        })
    }

    pub(crate) fn for_repo(&self, repo: &Repo) -> Option<&ReadTokenFile> {
        self.shared
            .as_ref()
            .or_else(|| self.by_repository.get(&repo.slug().to_ascii_lowercase()))
    }

    /// All token files are credentials, including those for other repositories.
    pub(crate) fn paths(&self) -> impl Iterator<Item = PathBuf> {
        self.shared
            .iter()
            .chain(self.by_repository.values())
            .flat_map(|file| [file.0.clone(), file.info_path()])
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReadTokenFile(PathBuf);

impl ReadTokenFile {
    fn parse(value: &Value, home: &Path) -> Result<Self> {
        let path = value
            .as_str()
            .and_then(|path| super::expand_home(path, home))
            .context("expected an absolute path or a path starting with ~/")?;
        Ok(Self(path))
    }

    fn info_path(&self) -> PathBuf {
        self.0.with_added_extension("info")
    }

    /// The minting job rotates the file independently of the Command.
    pub(crate) fn read(&self) -> Option<String> {
        match self.token_with_checked_metadata() {
            Ok(token) => Some(token),
            Err(error) => {
                crate::progress::step(format_args!(
                    "warning: triage.read_token_file {}: {error:#}; starting the Triage session without GitHub credentials",
                    self.0.display()
                ));
                None
            }
        }
    }

    // The minting job keeps the token and its sidecar paired. Check the
    // permissions and expiry it records without exposing either file in errors.
    fn token_with_checked_metadata(&self) -> Result<String> {
        let token = fs::read_to_string(&self.0).context("could not read token")?;
        let token = token.trim();
        ensure!(!token.is_empty(), "token file is empty");
        ensure!(
            !token.chars().any(|c| c.is_whitespace() || c.is_control()),
            "token file does not contain a single token"
        );

        let info = fs::read_to_string(self.info_path()).context("could not read token metadata")?;
        // Parsing errors can quote file contents. Diagnostics must never include them.
        let info: TokenInfo = serde_json::from_str(&info)
            .map_err(|_| anyhow::anyhow!("token metadata is invalid"))?;
        ensure!(info.expires_at > Utc::now(), "token has expired");
        ensure!(
            !info.permissions.is_empty() && info.permissions.values().all(|mode| mode == "read"),
            "token permissions are not read-only"
        );
        Ok(token.to_owned())
    }
}

#[derive(Deserialize)]
struct TokenInfo {
    expires_at: DateTime<Utc>,
    permissions: BTreeMap<String, String>,
}
