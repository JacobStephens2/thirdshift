//! Run the repository's last decision before a guarded Self-merge request.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use crate::git::Git;
use crate::github::PrSnapshot;
use crate::process;

const TIMEOUT: Duration = Duration::from_secs(60);
const REASON_LIMIT: usize = 240;
pub(crate) const HOLD_PREFIX: &str = "Self-merge check held: ";

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct Check {
    source: String,
    words: Vec<String>,
}

impl TryFrom<String> for Check {
    type Error = anyhow::Error;

    fn try_from(source: String) -> Result<Self> {
        let words = shlex::split(&source).context("expected a quoted command and arguments")?;
        let program = words
            .first()
            .filter(|word| !word.is_empty())
            .context("expected a nonblank command")?;
        let path = Path::new(program);
        ensure!(
            path.is_absolute()
                || path
                    .components()
                    .all(|part| { matches!(part, Component::Normal(_) | Component::CurDir) }),
            "repository commands must be paths inside the repository"
        );
        ensure!(
            !words.iter().any(|word| word.contains('\0')),
            "command contains a NUL"
        );
        Ok(Self { source, words })
    }
}

impl From<Check> for String {
    fn from(check: Check) -> Self {
        check.source
    }
}

impl Check {
    pub(crate) fn run(
        &self,
        git: &Git,
        repo: &str,
        base: &str,
        pr: &PrSnapshot,
        start_body: &str,
    ) -> Result<Option<String>> {
        let reason = Arc::new(Mutex::new(None));
        let result = self.execute(git, repo, base, pr, start_body, Arc::clone(&reason));
        if crate::interrupt::requested() {
            anyhow::bail!("interrupted");
        }
        let printed = reason.lock().expect("check stdout").take();
        let (status, fallback) = match result {
            Ok(status) if status.success() => {
                crate::progress::step(format!("Self-merge check {:?} exited 0", self.source));
                return Ok(None);
            }
            Ok(status) => {
                let code = status
                    .code()
                    .map_or_else(|| status.to_string(), |code| code.to_string());
                (
                    format!("exited {code}"),
                    format!("Self-merge check exited {code}"),
                )
            }
            Err(error) if error.is::<process::TimedOut>() => {
                ("timed out".into(), "Self-merge check timed out".into())
            }
            Err(error) if error.is::<MissingRepositoryScript>() => {
                ("could not start".into(), error.to_string())
            }
            Err(error) => (
                format!("could not start: {error:#}"),
                "Self-merge check could not start".into(),
            ),
        };
        let reason = printed.unwrap_or(fallback);
        crate::progress::step(format!(
            "Self-merge check {:?} {status}: {reason}",
            self.source
        ));
        Ok(Some(reason))
    }

    fn execute(
        &self,
        git: &Git,
        repo: &str,
        base: &str,
        pr: &PrSnapshot,
        start_body: &str,
        reason: Arc<Mutex<Option<String>>>,
    ) -> Result<ExitStatus> {
        let scratch = crate::scratch::temp_dir().context("Command scratch is unavailable")?;
        let program = Path::new(&self.words[0]);
        let script;
        let executable = if program.is_absolute() {
            let resolved = program.canonicalize()?;
            for path in [program, &resolved] {
                ensure!(
                    !path
                        .ancestors()
                        .skip(1)
                        .any(|dir| dir.join(".git").symlink_metadata().is_ok()),
                    "absolute Self-merge check paths must be outside Git worktrees"
                );
            }
            program
        } else {
            // Read the blob directly, without checking out the ref or applying
            // filters from an Issue branch. The explicit refspec names origin's
            // head even if this clone limits its usual fetch refspec.
            let reference = format!("refs/remotes/origin/{base}");
            git.fetch(&[&format!("+refs/heads/{base}:{reference}")])?;
            let commit = git.run(&["rev-parse", "--verify", &format!("{reference}^{{commit}}")])?;
            let path = program
                .components()
                .filter_map(|component| match component {
                    Component::Normal(word) => word.to_str(),
                    Component::CurDir
                    | Component::ParentDir
                    | Component::RootDir
                    | Component::Prefix(_) => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            let entry = git.run(&[
                "ls-tree",
                "--full-tree",
                &commit,
                "--",
                &format!(":(literal){path}"),
            ])?;
            if entry.is_empty() {
                return Err(MissingRepositoryScript {
                    path,
                    base: base.into(),
                }
                .into());
            }
            let blob = git.run_bytes(&["cat-file", "blob", &format!("{commit}:{path}")])?;
            let mut file = tempfile::Builder::new()
                .prefix("self-merge-check-")
                .tempfile_in(&scratch)?;
            file.write_all(&blob)?;
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o700))?;
            // Close the writable descriptor before exec (ETXTBSY on Linux).
            script = file.into_temp_path();
            script.as_ref()
        };
        process::one_shot_reading(
            Command::new(executable)
                .args(&self.words[1..])
                .current_dir(scratch)
                .env("PR_NUMBER", pr.pr.number.to_string())
                .env(
                    "PR_BODY",
                    pr.body.as_deref().context("PR body is unavailable")?,
                )
                .env("PR_BODY_AT_START", start_body)
                .env("REPOSITORY", repo)
                .env("BASE_BRANCH", base),
            "Self-merge check",
            Instant::now() + TIMEOUT,
            move |stdout| read_reason(stdout, &reason),
        )
    }
}

#[derive(Debug)]
struct MissingRepositoryScript {
    path: String,
    base: String,
}

impl fmt::Display for MissingRepositoryScript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Repository script {:?} is missing from origin/{}",
            self.path, self.base
        )
    }
}

impl std::error::Error for MissingRepositoryScript {}

fn read_reason(stdout: &mut dyn Read, reason: &Mutex<Option<String>>) -> io::Result<()> {
    let mut stdout = BufReader::new(stdout);
    let mut bytes = Vec::new();
    while stdout.read_until(b'\n', &mut bytes)? != 0 {
        let line = String::from_utf8_lossy(&bytes);
        let line = line.trim();
        if !line.is_empty() {
            *reason.lock().expect("check stdout") = Some(line.chars().take(REASON_LIMIT).collect());
            break;
        }
        bytes.clear();
    }
    // Keep draining stdout so a verbose check can finish before its deadline.
    io::copy(&mut stdout, &mut io::sink())?;
    Ok(())
}
