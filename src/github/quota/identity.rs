//! Cache the authenticated login without keeping credentials. A changed
//! environment token or gh account configuration requires a new observation.
use anyhow::{Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::store::{Account, Identity, Store};
use crate::github::{GitHub, trusted_apps};

pub(super) fn host(args: &[&str]) -> String {
    let mut hostname = None;
    let mut repository = None;
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--hostname" | "-h" => hostname = args.next(),
            "--repo" | "-R" => repository = args.next(),
            // Text and API field values are payload, even when they look
            // like URLs or selector flags.
            "--body" | "--title" | "--comment" | "--label" | "--search" | "-b" | "-t" | "-f"
            | "-F" => {
                args.next();
            }
            _ => {
                if let Some(value) = arg.strip_prefix("--hostname=") {
                    hostname = Some(value);
                } else if let Some(value) = arg.strip_prefix("--repo=") {
                    repository = Some(value);
                }
            }
        }
    }
    if let Some(hostname) = hostname {
        return hostname.to_ascii_lowercase();
    }
    if let Some(repository) = repository {
        if let Some(host) = url_host(repository) {
            return host;
        }
        if let [host, _, _] = repository.split('/').collect::<Vec<_>>().as_slice() {
            return host.to_ascii_lowercase();
        }
    }
    std::env::var("GH_HOST")
        .ok()
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "github.com".into())
        .to_ascii_lowercase()
}

fn url_host(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value).ok()?;
    let host = url.host_str()?;
    Some(if host == "api.github.com" {
        "github.com".into()
    } else {
        host.to_ascii_lowercase()
    })
}

fn credential() -> Result<String> {
    let mut digest = Sha256::new();
    for name in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
    ] {
        digest.update(name);
        digest.update([0]);
        if let Ok(value) = std::env::var(name) {
            digest.update(value);
        }
        digest.update([0]);
    }
    let dir = std::env::var_os("GH_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CONFIG_HOME").map(|dir| std::path::PathBuf::from(dir).join("gh"))
        })
        .unwrap_or(crate::config::home()?.join(".config/gh"));
    digest.update(dir.as_os_str().as_encoded_bytes());
    match std::fs::read(dir.join("hosts.yml")) {
        Ok(bytes) => digest.update(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Only this one-way fingerprint is persisted, never the token or config.
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn cached(store: &Store, host: &str) -> Result<Option<Account>> {
    Ok(store
        .identity(host, &credential()?)?
        .map(|identity| identity.account))
}

pub(super) fn resolve(
    github: &GitHub,
    store: &Store,
    host: &str,
    allow_viewer: impl FnOnce() -> bool,
) -> Result<Identity> {
    let credential = credential()?;
    let cached = store.identity(host, &credential)?;
    if let Some(identity) = &cached {
        let Some(app_login) = &identity.app_login else {
            return Ok(identity.clone());
        };
        // A cache hit can update the last-used time. After removal or a
        // failed write, only a new GitHub confirmation can insert the App.
        match trusted_apps::used(host, app_login) {
            Ok(true) => return Ok(identity.clone()),
            Ok(false) => {}
            Err(error) => {
                crate::progress::step(format_args!("warning: {error:#}"));
                return Ok(identity.clone());
            }
        }
    }
    // Try both quota resources: a depleted REST quota can still leave GraphQL
    // available. gh's auth report can also retain a configured active login.
    let user = github
        .quota_json(&["api", "user", "--hostname", host])
        .ok()
        .and_then(|json| json["login"].as_str().map(str::to_owned));
    let viewer = if user.is_none() && allow_viewer() {
        github
            .quota_json(&[
                "api",
                "graphql",
                "--hostname",
                host,
                "-f",
                "query={viewer{login id}}",
            ])
            .ok()
    } else {
        None
    };
    let viewer = viewer.as_ref().map(|json| &json["data"]["viewer"]);
    let viewer_login = viewer.and_then(|viewer| viewer["login"].as_str());
    let confirmed = user.as_deref().or(viewer_login);
    let app_login = confirmed
        .map(str::to_ascii_lowercase)
        .filter(|login| trusted_apps::is_app_login(login))
        .or_else(|| {
            let (viewer, login) = viewer.zip(viewer_login)?;
            confirmed_app_alias(github, host, login, viewer["id"].as_str()?)
        });
    if let Some(login) = &app_login
        && let Err(error) = trusted_apps::observe(host, login)
    {
        crate::progress::step(format_args!(
            "warning: could not remember GitHub App: {error:#}"
        ));
    }
    if confirmed.is_none()
        && let Some(identity) = cached
    {
        return Ok(identity);
    }
    let login = confirmed
        .map(str::to_owned)
        .or_else(|| {
            let json = github
                .quota_json(&[
                    "auth",
                    "status",
                    "--active",
                    "--hostname",
                    host,
                    "--json",
                    "hosts",
                ])
                .ok()?;
            json["hosts"][host].as_array()?.iter().find_map(|account| {
                (account["active"] == Value::Bool(true))
                    .then(|| account["login"].as_str().map(str::to_owned))
                    .flatten()
            })
        })
        .filter(|login| !login.is_empty())
        .context("could not identify the authenticated GitHub user for Quota wait")?;
    let identity = Identity {
        account: Account::new(host, &login),
        credential,
        app_login,
    };
    store.remember(identity.clone())?;
    Ok(identity)
}

/// Some GraphQL viewers use the bare name. Verify that the authenticated
/// viewer and the REST Bot have the same global node ID before adding a suffix.
fn confirmed_app_alias(
    github: &GitHub,
    host: &str,
    login: &str,
    viewer_id: &str,
) -> Option<String> {
    let login = login.to_ascii_lowercase();
    let app_login = format!("{login}[bot]");
    if viewer_id.is_empty() || !trusted_apps::is_app_login(&app_login) {
        return None;
    }
    let bot = github
        .quota_json(&[
            "api",
            &format!("users/{login}%5Bbot%5D"),
            "--hostname",
            host,
        ])
        .ok()?;
    (bot["type"] == "Bot"
        && bot["node_id"] == viewer_id
        && bot["login"]
            .as_str()
            .is_some_and(|login| login.eq_ignore_ascii_case(&app_login)))
    .then_some(app_login)
}
