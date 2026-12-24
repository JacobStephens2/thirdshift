//! Cache the authenticated login without keeping credentials. A changed
//! environment token or gh account configuration requires a new observation.
use anyhow::{Context, Result, ensure};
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

pub(super) fn cached(store: &Store, host: &str) -> Result<Option<Identity>> {
    store.identity(host, &credential()?)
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
        if identity.confirmed_person {
            return Ok(identity.clone());
        }
        if let Some(app_login) = &identity.app_login {
            // After removal or a failed write, only a new GitHub
            // confirmation can insert the App.
            match trusted_apps::used(host, app_login) {
                Ok(true) => return Ok(identity.clone()),
                Ok(false) => {}
                Err(error) => {
                    crate::progress::step(format_args!("warning: {error:#}"));
                    return Ok(identity.clone());
                }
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
                "query={viewer{__typename login id}}",
            ])
            .ok()
    } else {
        None
    };
    let viewer = viewer.as_ref().map(|json| &json["data"]["viewer"]);
    let viewer_login = viewer.and_then(|viewer| viewer["login"].as_str());
    let confirmed = user.as_deref().or(viewer_login);
    // The viewer's type confirms the account. A Bot's acting login is its
    // bot login even when the alias lookup cannot answer; a missing type
    // stays unconfirmed so a same-named person is not this account.
    // `viewer` is schema-typed `User` for an App too, so a User typename
    // still yields when the node ID is the Bot's.
    let (app_login, confirmed_person) = match (confirmed.map(str::to_ascii_lowercase), viewer) {
        (Some(login), _) if trusted_apps::is_app_login(&login) => (Some(login), false),
        (Some(login), Some(viewer)) => match viewer_kind(viewer) {
            ViewerKind::App => (app_bot_login(&login), false),
            ViewerKind::Person => match confirmed_app_alias(github, host, &login, viewer) {
                Ok(Some(app_login)) => (Some(app_login), false),
                Ok(None) | Err(_) => (None, true),
            },
            ViewerKind::Unresolved => match confirmed_app_alias(github, host, &login, viewer) {
                Ok(Some(app_login)) => (Some(app_login), false),
                Ok(None) => (None, true),
                Err(_) => (None, false),
            },
        },
        (Some(_), None) => (None, true),
        (None, _) => (None, false),
    };
    if let Some(login) = &app_login
        && let Err(error) = trusted_apps::observe(host, login)
    {
        crate::progress::step(format_args!(
            "warning: could not remember GitHub App: {error:#}"
        ));
    }
    if app_login.is_none()
        && !confirmed_person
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
        confirmed_person,
    };
    store.remember(identity.clone())?;
    Ok(identity)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewerKind {
    App,
    Person,
    Unresolved,
}

/// GraphQL spells a GitHub App as a `Bot` and a person as a `User`. Any
/// other or missing type is unresolved.
fn viewer_kind(viewer: &Value) -> ViewerKind {
    match viewer["__typename"].as_str() {
        Some("Bot") => ViewerKind::App,
        Some("User") => ViewerKind::Person,
        _ => ViewerKind::Unresolved,
    }
}

/// REST spells the App `<login>[bot]`. The viewer's type is the confirmation;
/// this does not ask the alias lookup.
fn app_bot_login(login: &str) -> Option<String> {
    let app_login = format!("{login}[bot]");
    trusted_apps::is_app_login(&app_login).then_some(app_login)
}

/// Some GraphQL viewers use the bare name. Verify that the authenticated
/// viewer and the REST Bot have the same global node ID before adding a suffix.
fn confirmed_app_alias(
    github: &GitHub,
    host: &str,
    login: &str,
    viewer: &Value,
) -> Result<Option<String>> {
    let Some(app_login) = app_bot_login(login) else {
        return Ok(None);
    };
    let viewer_id = node_id(viewer, "id")?;
    let bot = github.quota_json(&[
        "api",
        &format!("users/{login}%5Bbot%5D"),
        "--hostname",
        host,
    ])?;
    ensure!(
        bot["type"] == "Bot"
            && bot["login"]
                .as_str()
                .is_some_and(|login| login.eq_ignore_ascii_case(&app_login)),
        "unexpected response from GitHub's Bot lookup"
    );
    Ok((node_id(&bot, "node_id")? == viewer_id).then_some(app_login))
}

fn node_id<'a>(actor: &'a Value, field: &str) -> Result<&'a str> {
    actor[field]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("GitHub identity has no global node ID")
}
