//! Durable Console accounts, shared by the server and CLI under one file lock.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod codes;
use codes::Codes;

pub(super) const LIFETIME: i64 = 30 * 24 * 60 * 60;

#[derive(Default, Deserialize, Serialize)]
struct Account {
    password_hash: String,
    #[serde(default)]
    verified: bool,
    #[serde(default)]
    codes: Codes,
    #[serde(default)]
    sessions: BTreeMap<String, i64>,
    #[serde(default)]
    failed_passwords: u32,
    #[serde(default)]
    next_attempt: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum EventKind {
    SignIn,
    FailedSignIn,
    PasswordSet,
    CodeSent,
    SignOut,
    BlockedAddress,
    ThemeChanged,
    ThemeSaved,
    ThemeFallback,
    SectionsChanged,
    ApiCall,
    ConfigChanged,
    Updated,
    EvalsImported,
    StewardAction,
}

impl std::fmt::Display for EventKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::SignIn => "sign-in",
            Self::FailedSignIn => "failed-sign-in",
            Self::PasswordSet => "password-set",
            Self::CodeSent => "code-sent",
            Self::SignOut => "sign-out",
            Self::BlockedAddress => "blocked-address",
            Self::ThemeChanged => "theme-changed",
            Self::ThemeSaved => "theme-saved",
            Self::ThemeFallback => "theme-fallback",
            Self::SectionsChanged => "sections-changed",
            Self::ApiCall => "api-call",
            Self::ConfigChanged => "config-changed",
            Self::Updated => "updated",
            Self::EvalsImported => "evals-imported",
            Self::StewardAction => "steward-action",
        })
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Event {
    pub time: i64,
    pub email: String,
    pub event: EventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<ConfigChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ConfigChange {
    key: String,
    old: serde_json::Value,
    new: serde_json::Value,
}

impl Event {
    fn new(time: i64, email: &str, event: EventKind) -> Self {
        Self {
            time,
            email: email.into(),
            event,
            endpoint: None,
            outcome: None,
            change: None,
            message: None,
        }
    }

    pub fn summary(&self) -> String {
        if let Some(message) = &self.message {
            return format!("{} {message}", self.event);
        }
        if let Some(change) = &self.change {
            return format!(
                "{} {}: {} → {}",
                self.event, change.key, change.old, change.new
            );
        }
        match (&self.endpoint, self.outcome) {
            (Some(endpoint), Some(outcome)) => format!("{} {endpoint} {outcome}", self.event),
            _ => self.event.to_string(),
        }
    }
}

/// Return false when another writer or a log reader has the file locked.
pub(super) fn record_theme_fallback(root: &Path, message: &str) -> Result<bool> {
    let mut file = private_file(&root.join("console.log"))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(false),
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    let mut event = Event::new(
        chrono::Utc::now().timestamp(),
        "Console",
        EventKind::ThemeFallback,
    );
    event.message = Some(message.into());
    write_event(&mut file, &event)?;
    Ok(true)
}

/// Record what a Steward tick did on this machine, naming the steward and
/// its tick as the one who asked. `root` is the machine's `~/.thirdshift`.
pub(super) fn record_steward_action(root: &Path, actor: &str, message: &str) -> Result<()> {
    let mut event = Event::new(
        chrono::Utc::now().timestamp(),
        actor,
        EventKind::StewardAction,
    );
    event.message = Some(message.into());
    append_event(root, &event)
}

fn append_event(root: &Path, event: &Event) -> Result<()> {
    // Config loads can report a fallback while an action holds the account
    // lock. Serialize all log appends independently of that lock.
    let mut file = private_file(&root.join("console.log"))?;
    file.lock()?;
    write_event(&mut file, event)
}

fn write_event(file: &mut File, event: &Event) -> Result<()> {
    serde_json::to_writer(&mut *file, event)?;
    file.write_all(b"\n")?;
    Ok(())
}

pub(super) enum SignIn {
    SignedIn(String),
    Refused,
    Slowdown,
}

pub(super) struct Accounts {
    root: PathBuf,
    // Keep a separate, stable inode locked across account-file replacements.
    _lock: File,
    allowed: Vec<String>,
    now: i64,
    accounts: BTreeMap<String, Account>,
}

impl Accounts {
    pub fn load() -> Result<Self> {
        let config = crate::config::UserConfig::load()?;
        Self::open(
            &crate::config::home()?.join(".thirdshift"),
            &config.console.allowed_emails,
            chrono::Utc::now().timestamp(),
        )
    }

    pub fn open(root: &Path, allowed: &[String], now: i64) -> Result<Self> {
        fs::create_dir_all(root)?;
        let lock = private_file(&root.join("console-accounts.lock"))?;
        lock.lock()?;
        let path = root.join("console-accounts.json");
        let accounts = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("invalid Console accounts")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        let mut store = Self {
            root: root.into(),
            _lock: lock,
            allowed: allowed.to_vec(),
            now,
            accounts,
        };
        let mut changed = false;
        let mut blocked = Vec::new();
        for (email, account) in &mut store.accounts {
            let before = account.sessions.len();
            if !allowed.contains(email) {
                changed |= account.codes.clear();
                account.sessions.clear();
                if before != 0 {
                    blocked.push(email.clone());
                }
            } else {
                account
                    .sessions
                    .retain(|_, last_use| now.saturating_sub(*last_use) < LIFETIME);
            }
            changed |= before != account.sessions.len();
        }
        if changed {
            store.save()?;
        }
        for email in blocked {
            store.record(&email, EventKind::BlockedAddress)?;
        }
        Ok(store)
    }

    pub fn set_password(&mut self, email: &str, password: &str) -> Result<()> {
        ensure!(
            self.allowed.iter().any(|allowed| allowed == email),
            "address is not allowed in console.allowed_emails"
        );
        ensure!(!password.is_empty(), "password must not be empty");
        let password_hash = hash_secret(password)?;
        let account = self.accounts.entry(email.into()).or_default();
        account.password_hash = password_hash;
        account.sessions.clear();
        account.codes.clear();
        account.failed_passwords = 0;
        account.next_attempt = 0;
        self.save()?;
        self.record(email, EventKind::PasswordSet)
    }

    pub fn sign_in(&mut self, email: &str, password: &str) -> Result<SignIn> {
        if !self.allowed.iter().any(|allowed| allowed == email) {
            self.record(email, EventKind::BlockedAddress)?;
            return Ok(SignIn::Refused);
        }
        if self
            .accounts
            .get(email)
            .is_some_and(|account| self.now < account.next_attempt)
        {
            self.record(email, EventKind::FailedSignIn)?;
            return Ok(SignIn::Slowdown);
        }
        let valid = self
            .accounts
            .get(email)
            .is_some_and(|account| matches_secret(password, &account.password_hash));
        if !valid {
            if let Some(account) = self.accounts.get_mut(email) {
                account.failed_passwords = account.failed_passwords.saturating_add(1);
                if account.failed_passwords >= 5 {
                    account.next_attempt = self.now + 60;
                }
                self.save()?;
            }
            self.record(email, EventKind::FailedSignIn)?;
            return Ok(SignIn::Refused);
        }
        self.start_session(email)
    }

    fn start_session(&mut self, email: &str) -> Result<SignIn> {
        let token = random_token();
        let account = self.accounts.get_mut(email).expect("verified account");
        account.failed_passwords = 0;
        account.next_attempt = 0;
        account.sessions.insert(digest(&token), self.now);
        self.save()?;
        self.record(email, EventKind::SignIn)?;
        Ok(SignIn::SignedIn(token))
    }

    pub fn session(&mut self, token: &str, touch: bool) -> Result<Option<String>> {
        let hash = digest(token);
        let email = self.accounts.iter().find_map(|(email, account)| {
            account.sessions.contains_key(&hash).then(|| email.clone())
        });
        if let Some(email) = &email
            && touch
            && self.accounts[email]
                .sessions
                .get(&hash)
                .is_some_and(|last_use| self.now.saturating_sub(*last_use) >= 60)
        {
            self.accounts
                .get_mut(email)
                .expect("session account")
                .sessions
                .insert(hash, self.now);
            self.save()?;
        }
        Ok(email)
    }

    // None ends every session for the account (CLI); Some ends this browser only.
    pub fn sign_out(&mut self, email: &str, token: Option<&str>) -> Result<()> {
        if let Some(account) = self.accounts.get_mut(email) {
            match token {
                Some(token) => {
                    account.sessions.remove(&digest(token));
                }
                None => account.sessions.clear(),
            }
            self.save()?;
        }
        self.record(email, EventKind::SignOut)
    }

    pub fn events(&self) -> Result<Vec<Event>> {
        let mut file = match File::open(self.root.join("console.log")) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        file.lock_shared()?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        text.lines()
            .map(|line| serde_json::from_str(line).context("invalid Console log event"))
            .collect()
    }

    fn save(&self) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        file.write_all(&serde_json::to_vec(&self.accounts)?)?;
        file.as_file().sync_all()?;
        file.persist(self.root.join("console-accounts.json"))?;
        Ok(())
    }

    pub(super) fn record(&self, email: &str, event: EventKind) -> Result<()> {
        append_event(&self.root, &Event::new(self.now, email, event))
    }

    pub(super) fn record_api(&self, actor: &str, endpoint: String, outcome: u16) -> Result<()> {
        let mut event = Event::new(self.now, actor, EventKind::ApiCall);
        event.endpoint = Some(endpoint);
        event.outcome = Some(outcome);
        append_event(&self.root, &event)
    }

    pub(super) fn record_config(
        &self,
        actor: &str,
        key: &str,
        old: serde_json::Value,
        new: serde_json::Value,
    ) -> Result<()> {
        let mut event = Event::new(self.now, actor, EventKind::ConfigChanged);
        event.change = Some(ConfigChange {
            key: key.into(),
            old,
            new,
        });
        append_event(&self.root, &event)
    }
}

fn hash_secret(secret: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(secret.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| anyhow::anyhow!("can't hash secret: {error}"))
}

fn matches_secret(secret: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|hash| {
        Argon2::default()
            .verify_password(secret.as_bytes(), &hash)
            .is_ok()
    })
}

fn private_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

pub(super) fn random_token() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn digest(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

#[cfg(test)]
mod tests;
